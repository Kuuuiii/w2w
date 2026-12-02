package com.w2w.app.controller

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.os.SystemClock
import android.view.Surface
import com.w2w.app.log.AppLogger
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.HardwareCodecCatalog
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wProtocol
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * High-refresh (up to 165/240 Hz) zero-copy hardware H.264 & HEVC decoder + fallback JPEG renderer.
 *
 * - Runs async [MediaCodec.Callback] on a dedicated `HandlerThread("w2w-video-decoder", THREAD_PRIORITY_URGENT_DISPLAY)`.
 * - Zero per-P-frame NAL scans once configured.
 * - Supports clean [shutdown] terminating the `HandlerThread` when the ViewModel clears.
 */
class VideoDecoderRenderer {

    @Volatile
    var onVideoSizeChanged: ((width: Int, height: Int) -> Unit)? = null

    @Volatile
    var onKeyframeNeeded: (() -> Unit)? = null

    @Volatile
    var onActiveCodecChanged: ((VideoCodec) -> Unit)? = null

    private val threadLock = Any()
    private var decoderThread: HandlerThread? = null
    private var decoderHandler: Handler? = null

    @Volatile
    private var isShutDown: Boolean = false

    private val queueLock = Any()
    private val pendingVideoQueue = ArrayDeque<MediaFrame>(MAX_PENDING_FRAMES + 1)
    private var pendingJpegFrame: MediaFrame? = null
    private val lastKeyframeRequestMs = AtomicLong(0L)

    @Volatile
    private var outputSurface: Surface? = null

    @Volatile
    private var displayMode: DisplayMode = DisplayMode.FIT

    private var activeDecoder: MediaCodec? = null
    private var activeCodecType: Int = 0
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private var adaptivePlaybackEnabled: Boolean = false
    private var adaptiveMaxWidth: Int = 0
    private var adaptiveMaxHeight: Int = 0
    private var hasReceivedKeyframe: Boolean = false
    private var lastReportedWidth: Int = 0
    private var lastReportedHeight: Int = 0
    private var lastReportedCodec: Int = 0
    private val availableInputIndices = ArrayDeque<Int>()

    private fun ensureDecoderHandler(): Handler? {
        if (isShutDown) return null
        synchronized(threadLock) {
            if (isShutDown) return null
            val existing = decoderHandler
            if (existing != null && decoderThread?.isAlive == true) {
                return existing
            }
            val thread = HandlerThread("w2w-video-decoder", Process.THREAD_PRIORITY_URGENT_DISPLAY).apply {
                start()
            }
            val handler = Handler(thread.looper)
            decoderThread = thread
            decoderHandler = handler
            return handler
        }
    }

    fun setDisplayMode(mode: DisplayMode) {
        if (displayMode == mode) return
        displayMode = mode
        val handler = synchronized(threadLock) { decoderHandler } ?: return
        handler.post {
            activeDecoder?.let { applyScalingMode(it, mode) }
        }
    }

    fun attachSurface(surface: Surface?) {
        val handler = ensureDecoderHandler() ?: return
        if (surface == null) {
            val latch = CountDownLatch(1)
            val posted = handler.post {
                try {
                    clearQueues()
                    releaseDecoderOnHandler()
                    outputSurface = null
                } finally {
                    latch.countDown()
                }
            }
            if (posted) {
                runCatching { latch.await(350L, TimeUnit.MILLISECONDS) }
            }
            return
        }

        handler.post {
            if (outputSurface === surface) return@post
            clearQueues()
            releaseDecoderOnHandler()
            outputSurface = surface
            hasReceivedKeyframe = false
        }
    }

    fun renderFrame(frame: MediaFrame) {
        val surface = outputSurface ?: return
        if (!surface.isValid || isShutDown) return
        val handler = ensureDecoderHandler() ?: return

        when (frame.header.codec) {
            W2wProtocol.CODEC_H264, W2wProtocol.CODEC_HEVC -> {
                var droppedStale = false
                synchronized(queueLock) {
                    if (pendingVideoQueue.size >= MAX_PENDING_FRAMES) {
                        if (frame.header.isKeyframe) {
                            pendingVideoQueue.clear()
                            pendingVideoQueue.addLast(frame)
                        } else {
                            val iter = pendingVideoQueue.iterator()
                            var removedAny = false
                            while (iter.hasNext()) {
                                val candidate = iter.next()
                                if (!candidate.header.isKeyframe) {
                                    iter.remove()
                                    removedAny = true
                                    break
                                }
                            }
                            if (!removedAny && pendingVideoQueue.isNotEmpty()) {
                                pendingVideoQueue.removeFirst()
                            }
                            pendingVideoQueue.addLast(frame)
                            droppedStale = true
                        }
                    } else {
                        pendingVideoQueue.addLast(frame)
                    }
                }
                if (droppedStale) {
                    notifyKeyframeNeededRateLimited()
                }
                handler.post { drainPendingVideoOnHandler() }
            }

            W2wProtocol.CODEC_JPEG -> {
                synchronized(queueLock) {
                    pendingJpegFrame = frame
                }
                handler.post { renderPendingJpegOnHandler() }
            }

            else -> Unit
        }
    }

    private fun drainPendingVideoOnHandler() {
        val surface = outputSurface ?: run {
            clearQueues()
            return
        }
        if (!surface.isValid) {
            releaseDecoderOnHandler()
            clearQueues()
            return
        }

        while (true) {
            val nextFrame = synchronized(queueLock) { pendingVideoQueue.firstOrNull() } ?: return
            val w = nextFrame.header.width.coerceAtLeast(16)
            val h = nextFrame.header.height.coerceAtLeast(16)
            val codecType = nextFrame.header.codec

            val codecSwitched = activeCodecType != 0 && activeCodecType != codecType
            val needCreate = when {
                activeDecoder == null || codecSwitched -> true
                configuredWidth == w && configuredHeight == h -> false
                adaptivePlaybackEnabled && w <= adaptiveMaxWidth && h <= adaptiveMaxHeight -> {
                    configuredWidth = w
                    configuredHeight = h
                    false
                }
                else -> true
            }

            val hasConfiguredCodec = !needCreate && hasReceivedKeyframe
            val isKeyOrConfig = if (nextFrame.header.isKeyframe) {
                true
            } else if (!hasConfiguredCodec) {
                AnnexBNalAndJpegHelper.containsSyncOrConfigNal(nextFrame.payload, codecType)
            } else {
                false
            }

            if (needCreate) {
                if (!isKeyOrConfig) {
                    synchronized(queueLock) {
                        if (pendingVideoQueue.firstOrNull() === nextFrame) {
                            pendingVideoQueue.removeFirst()
                        }
                    }
                    notifyKeyframeNeededRateLimited()
                    continue
                }
                releaseDecoderOnHandler()
                if (!configureAsyncDecoderOnHandler(surface, codecType, w, h)) {
                    synchronized(queueLock) { pendingVideoQueue.clear() }
                    return
                }
                hasReceivedKeyframe = true
                return
            }

            if (!hasReceivedKeyframe) {
                if (!isKeyOrConfig) {
                    synchronized(queueLock) {
                        if (pendingVideoQueue.firstOrNull() === nextFrame) {
                            pendingVideoQueue.removeFirst()
                        }
                    }
                    notifyKeyframeNeededRateLimited()
                    continue
                }
                hasReceivedKeyframe = true
            }

            val inIndex = availableInputIndices.removeFirstOrNull() ?: return
            val frameToQueue = synchronized(queueLock) {
                if (pendingVideoQueue.isNotEmpty()) pendingVideoQueue.removeFirst() else null
            }
            if (frameToQueue == null) {
                availableInputIndices.addFirst(inIndex)
                return
            }

            val codec = activeDecoder ?: return
            runCatching {
                val inBuf = codec.getInputBuffer(inIndex)
                if (inBuf == null) {
                    codec.queueInputBuffer(inIndex, 0, 0, 0L, 0)
                    return@runCatching
                }
                inBuf.clear()
                if (frameToQueue.payload.size > inBuf.capacity()) {
                    AppLogger.w(
                        "VideoDecoder",
                        "Frame payload (${frameToQueue.payload.size}B) exceeds decoder input buffer (${inBuf.capacity()}B); dropping"
                    )
                    codec.queueInputBuffer(inIndex, 0, 0, 0L, 0)
                    notifyKeyframeNeededRateLimited()
                    return@runCatching
                }
                inBuf.put(frameToQueue.payload)
                val flags = if (frameToQueue.header.isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                codec.queueInputBuffer(
                    inIndex,
                    0,
                    frameToQueue.payload.size,
                    frameToQueue.header.timestampMs * 1000L,
                    flags
                )
            }.onFailure { err ->
                AppLogger.w("VideoDecoder", "queueInputBuffer failed (${err.message}); resetting decoder")
                releaseDecoderOnHandler()
                notifyKeyframeNeededRateLimited()
                return
            }
        }
    }

    private fun configureAsyncDecoderOnHandler(
        surface: Surface,
        codecType: Int,
        width: Int,
        height: Int
    ): Boolean {
        val handler = decoderHandler ?: return false
        val mimeType = AnnexBNalAndJpegHelper.mimeTypeForCodec(codecType) ?: return false

        val preferredHwName = HardwareCodecCatalog.findHardwareDecoderName(mimeType)
        val codec = runCatching {
            if (preferredHwName != null) {
                MediaCodec.createByCodecName(preferredHwName)
            } else {
                MediaCodec.createDecoderByType(mimeType)
            }
        }.recoverCatching {
            MediaCodec.createDecoderByType(mimeType)
        }.onFailure { err ->
            AppLogger.e("VideoDecoder", "createDecoder($mimeType) failed", err)
        }.getOrNull() ?: return false

        val codecCaps = runCatching {
            codec.codecInfo.getCapabilitiesForType(mimeType)
        }.getOrNull()
        val videoCaps = codecCaps?.videoCapabilities

        var adaptiveMaxW = 0
        var adaptiveMaxH = 0
        val supportsAdaptive = codecCaps?.isFeatureSupported(
            MediaCodecInfo.CodecCapabilities.FEATURE_AdaptivePlayback
        ) == true
        if (supportsAdaptive && videoCaps != null) {
            AnnexBNalAndJpegHelper.selectAdaptiveMaxDimensions(videoCaps, width, height)?.let { (mw, mh) ->
                adaptiveMaxW = mw
                adaptiveMaxH = mh
            }
        }

        val lowLatencyFormat = MediaFormat.createVideoFormat(mimeType, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
            setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
            setInteger("vendor.low-latency.enable", 1)
            if (adaptiveMaxW > 0 && adaptiveMaxH > 0) {
                setInteger(MediaFormat.KEY_MAX_WIDTH, adaptiveMaxW)
                setInteger(MediaFormat.KEY_MAX_HEIGHT, adaptiveMaxH)
            }
        }

        val fallbackFormat = MediaFormat.createVideoFormat(mimeType, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0)
        }

        val callback = object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
                if (mc !== activeDecoder) return
                availableInputIndices.addLast(index)
                drainPendingVideoOnHandler()
            }

            override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                if (mc !== activeDecoder) return
                runCatching { mc.releaseOutputBuffer(index, true) }
            }

            override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
                if (mc !== activeDecoder) return
                AppLogger.w("VideoDecoder", "Async MediaCodec error (recoverable=${e.isRecoverable}): ${e.diagnosticInfo}")
                releaseDecoderOnHandler()
                notifyKeyframeNeededRateLimited()
            }

            override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
                if (mc !== activeDecoder) return
                val visibleW = if (format.containsKey("crop-right") && format.containsKey("crop-left")) {
                    format.getInteger("crop-right") - format.getInteger("crop-left") + 1
                } else if (format.containsKey(MediaFormat.KEY_WIDTH)) {
                    format.getInteger(MediaFormat.KEY_WIDTH)
                } else {
                    configuredWidth
                }
                val visibleH = if (format.containsKey("crop-bottom") && format.containsKey("crop-top")) {
                    format.getInteger("crop-bottom") - format.getInteger("crop-top") + 1
                } else if (format.containsKey(MediaFormat.KEY_HEIGHT)) {
                    format.getInteger(MediaFormat.KEY_HEIGHT)
                } else {
                    configuredHeight
                }
                if (visibleW > 0 && visibleH > 0) {
                    configuredWidth = visibleW
                    configuredHeight = visibleH
                    notifyVideoSizeIfChanged(visibleW, visibleH)
                }
            }
        }

        var usedAdaptive = false
        val configured = runCatching {
            codec.setCallback(callback, handler)
            codec.configure(lowLatencyFormat, surface, null, 0)
            usedAdaptive = adaptiveMaxW > 0 && adaptiveMaxH > 0
            true
        }.getOrElse { firstErr ->
            AppLogger.w("VideoDecoder", "Low-latency/adaptive $mimeType config rejected (${firstErr.message}); retrying fallback format")
            runCatching { codec.reset() }
            runCatching {
                codec.setCallback(callback, handler)
                codec.configure(fallbackFormat, surface, null, 0)
                usedAdaptive = false
                true
            }.onFailure { fallbackErr ->
                AppLogger.e("VideoDecoder", "Fallback $mimeType decoder configure failed", fallbackErr)
            }.getOrDefault(false)
        }

        if (!configured) {
            runCatching { codec.release() }
            return false
        }

        applyScalingMode(codec, displayMode)

        val started = runCatching {
            codec.start()
            true
        }.onFailure { err ->
            AppLogger.e("VideoDecoder", "MediaCodec.start() failed for $mimeType", err)
            runCatching { codec.release() }
        }.getOrDefault(false)

        if (!started) return false

        activeDecoder = codec
        activeCodecType = codecType
        configuredWidth = width
        configuredHeight = height
        adaptivePlaybackEnabled = usedAdaptive
        adaptiveMaxWidth = if (usedAdaptive) adaptiveMaxW else 0
        adaptiveMaxHeight = if (usedAdaptive) adaptiveMaxH else 0
        availableInputIndices.clear()
        AppLogger.i(
            "VideoDecoder",
            "Started async $mimeType decoder (${codec.name}) ${width}x${height}, adaptive=$usedAdaptive (${adaptiveMaxWidth}x${adaptiveMaxHeight})"
        )
        notifyVideoSizeIfChanged(width, height)
        notifyCodecIfChanged(codecType)
        return true
    }

    private fun applyScalingMode(codec: MediaCodec, mode: DisplayMode) {
        val scalingMode = when (mode) {
            DisplayMode.FIT -> MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT
            DisplayMode.FILL -> MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT_WITH_CROPPING
        }
        runCatching { codec.setVideoScalingMode(scalingMode) }
    }

    private fun renderPendingJpegOnHandler() {
        val frame = synchronized(queueLock) {
            val f = pendingJpegFrame
            pendingJpegFrame = null
            f
        } ?: return
        val surface = outputSurface ?: return
        if (!surface.isValid) return

        releaseDecoderOnHandler()
        notifyCodecIfChanged(W2wProtocol.CODEC_JPEG)
        AnnexBNalAndJpegHelper.renderJpegToSurface(frame, surface, displayMode)?.let { (w, h) ->
            notifyVideoSizeIfChanged(w, h)
        }
    }

    private fun notifyVideoSizeIfChanged(width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        if (width != lastReportedWidth || height != lastReportedHeight) {
            lastReportedWidth = width
            lastReportedHeight = height
            onVideoSizeChanged?.invoke(width, height)
        }
    }

    private fun notifyCodecIfChanged(codecType: Int) {
        if (codecType != lastReportedCodec) {
            lastReportedCodec = codecType
            VideoCodec.fromCode(codecType)?.let { vc ->
                onActiveCodecChanged?.invoke(vc)
            }
        }
    }

    private fun notifyKeyframeNeededRateLimited() {
        val now = SystemClock.uptimeMillis()
        val prev = lastKeyframeRequestMs.get()
        if (now - prev >= KEYFRAME_REQUEST_COOLDOWN_MS && lastKeyframeRequestMs.compareAndSet(prev, now)) {
            onKeyframeNeeded?.invoke()
        }
    }

    private fun clearQueues() {
        synchronized(queueLock) {
            pendingVideoQueue.clear()
            pendingJpegFrame = null
        }
    }

    private fun releaseDecoderOnHandler() {
        val codec = activeDecoder
        activeDecoder = null
        activeCodecType = 0
        availableInputIndices.clear()
        configuredWidth = 0
        configuredHeight = 0
        adaptivePlaybackEnabled = false
        adaptiveMaxWidth = 0
        adaptiveMaxHeight = 0
        hasReceivedKeyframe = false
        if (codec != null) {
            runCatching { codec.stop() }
            runCatching { codec.release() }
        }
    }

    /**
     * Releases the active decoder & queued frames (safe to reuse for future sessions).
     */
    fun release() {
        clearQueues()
        val handler = synchronized(threadLock) { decoderHandler }
        if (handler != null) {
            val latch = CountDownLatch(1)
            val posted = handler.post {
                try {
                    releaseDecoderOnHandler()
                    lastReportedWidth = 0
                    lastReportedHeight = 0
                    lastReportedCodec = 0
                } finally {
                    latch.countDown()
                }
            }
            if (posted) {
                runCatching { latch.await(300L, TimeUnit.MILLISECONDS) }
            }
        }
    }

    /**
     * Permanently tears down the decoder and quits the background `HandlerThread`.
     */
    fun shutdown() {
        isShutDown = true
        release()
        synchronized(threadLock) {
            outputSurface = null
            decoderHandler?.removeCallbacksAndMessages(null)
            decoderThread?.quitSafely()
            decoderThread = null
            decoderHandler = null
        }
    }

    companion object {
        private const val MAX_PENDING_FRAMES = 3
        private const val KEYFRAME_REQUEST_COOLDOWN_MS = 500L
    }
}
