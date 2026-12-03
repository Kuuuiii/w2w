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
import com.w2w.app.media.ViewportTransform
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wProtocol
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * DPB-safe bounded pending video frame queue.
 *
 * When overflow occurs on a non-keyframe (P-frame), evicts stale queued P-frames, sets
 * [awaitingRecoveryKeyframe] = `true`, drops incoming P-frames, and requests an IDR keyframe
 * rather than feeding orphaned P-frames with broken DPB references (which causes artifacts,
 * decoder resets, and IDR storms on HiSilicon/MediaTek/Qualcomm decoders).
 */
internal class VideoFrameDropQueue(
    private val maxPendingFrames: Int = DEFAULT_MAX_PENDING_FRAMES
) {
    data class EnqueueDecision(
        val shouldDrain: Boolean,
        val requestKeyframe: Boolean
    )

    private val queue = ArrayDeque<MediaFrame>(maxPendingFrames + 1)

    @Volatile
    var awaitingRecoveryKeyframe: Boolean = false
        private set

    val size: Int get() = queue.size

    fun enqueue(frame: MediaFrame): EnqueueDecision {
        return if (frame.header.isKeyframe) {
            if (queue.size >= maxPendingFrames || awaitingRecoveryKeyframe) {
                queue.clear()
            }
            awaitingRecoveryKeyframe = false
            queue.addLast(frame)
            EnqueueDecision(shouldDrain = true, requestKeyframe = false)
        } else if (awaitingRecoveryKeyframe) {
            EnqueueDecision(shouldDrain = false, requestKeyframe = true)
        } else if (queue.size >= maxPendingFrames) {
            val iter = queue.iterator()
            while (iter.hasNext()) {
                if (!iter.next().header.isKeyframe) {
                    iter.remove()
                }
            }
            awaitingRecoveryKeyframe = true
            EnqueueDecision(shouldDrain = false, requestKeyframe = true)
        } else {
            queue.addLast(frame)
            EnqueueDecision(shouldDrain = true, requestKeyframe = false)
        }
    }

    fun peekFirst(): MediaFrame? = queue.firstOrNull()

    fun removeFirstOrNull(): MediaFrame? = if (queue.isNotEmpty()) queue.removeFirst() else null

    fun removeIfFirst(frame: MediaFrame) {
        if (queue.firstOrNull() === frame) {
            queue.removeFirst()
        }
    }

    fun enterRecoveryMode() {
        val iter = queue.iterator()
        while (iter.hasNext()) {
            if (!iter.next().header.isKeyframe) {
                iter.remove()
            }
        }
        awaitingRecoveryKeyframe = true
    }

    fun clear() {
        queue.clear()
        awaitingRecoveryKeyframe = false
    }

    companion object {
        const val DEFAULT_MAX_PENDING_FRAMES = 6
    }
}

/**
 * High-refresh (up to 165/240 Hz) zero-copy hardware H.264 & HEVC decoder + GLES 2.0
 * `SurfaceTexture -> EGLSurface` viewport renderer (with automatic direct-SurfaceView
 * fallback & Canvas JPEG fallback).
 *
 * - Runs async [MediaCodec.Callback] and GLES rendering on a single dedicated
 *   `HandlerThread("w2w-video-decoder", THREAD_PRIORITY_URGENT_DISPLAY)`.
 * - Includes Kirin/HiSilicon low-latency vendor keys, safe operating rate, 3-tier codec
 *   configure fallback, and DPB-safe keyframe recovery queueing.
 */
class VideoDecoderRenderer {

    @Volatile
    var onVideoSizeChanged: ((width: Int, height: Int) -> Unit)? = null

    @Volatile
    var onKeyframeNeeded: (() -> Unit)? = null

    @Volatile
    var onActiveCodecChanged: ((VideoCodec) -> Unit)? = null

    @Volatile
    var onGlRenderingActiveChanged: ((Boolean) -> Unit)? = null

    private val threadLock = Any()
    private var decoderThread: HandlerThread? = null
    private var decoderHandler: Handler? = null

    @Volatile
    private var isShutDown: Boolean = false

    private val queueLock = Any()
    private val pendingVideoQueue = VideoFrameDropQueue(MAX_PENDING_FRAMES)
    private var pendingJpegFrame: MediaFrame? = null
    private val lastKeyframeRequestMs = AtomicLong(0L)

    @Volatile
    private var outputSurface: Surface? = null

    @Volatile
    private var surfaceWidth: Int = 0

    @Volatile
    private var surfaceHeight: Int = 0

    @Volatile
    private var displayMode: DisplayMode = DisplayMode.FIT

    @Volatile
    private var viewportZoom: Float = 1f

    @Volatile
    private var viewportPanX: Float = 0f

    @Volatile
    private var viewportPanY: Float = 0f

    // Owned exclusively by decoderHandler thread
    private var glRenderer: GlVideoSurfaceRenderer? = null
    private var decoderTargetSurface: Surface? = null
    private var glFallbackForCurrentSurface: Boolean = false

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
        setViewportTransform(mode, viewportZoom, viewportPanX, viewportPanY)
    }

    fun setViewportTransform(mode: DisplayMode, zoom: Float, panX: Float, panY: Float) {
        val clampedZoom = zoom.coerceIn(ViewportTransform.MIN_ZOOM, ViewportTransform.MAX_ZOOM)
        val changed = displayMode != mode ||
            viewportZoom != clampedZoom ||
            viewportPanX != panX ||
            viewportPanY != panY
        if (!changed) return

        displayMode = mode
        viewportZoom = clampedZoom
        viewportPanX = panX
        viewportPanY = panY

        val handler = synchronized(threadLock) { decoderHandler } ?: return
        handler.post {
            val gl = glRenderer
            if (gl != null && gl.isReady) {
                gl.updateTransform(mode, clampedZoom, panX, panY)
            } else {
                activeDecoder?.let { applyScalingMode(it, mode) }
            }
        }
    }

    fun attachSurface(surface: Surface?, width: Int = 0, height: Int = 0) {
        val handler = ensureDecoderHandler() ?: return
        if (surface == null) {
            val latch = CountDownLatch(1)
            val posted = handler.post {
                try {
                    clearQueues()
                    releaseDecoderOnHandler()
                    releaseGlRendererOnHandler()
                    outputSurface = null
                    surfaceWidth = 0
                    surfaceHeight = 0
                    glFallbackForCurrentSurface = false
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
            if (outputSurface === surface) {
                if (width > 0 && height > 0) {
                    surfaceWidth = width
                    surfaceHeight = height
                    glRenderer?.updateSurfaceSize(width, height)
                }
                return@post
            }
            clearQueues()
            releaseDecoderOnHandler()
            releaseGlRendererOnHandler()
            outputSurface = surface
            surfaceWidth = width
            surfaceHeight = height
            glFallbackForCurrentSurface = false
            hasReceivedKeyframe = false
            ensureGlRendererOnHandler(surface)
        }
    }

    private fun ensureGlRendererOnHandler(displaySurface: Surface): Surface {
        val existingGl = glRenderer
        if (existingGl != null && existingGl.isReady) {
            decoderTargetSurface?.takeIf { it.isValid }?.let { return it }
        }
        if (glFallbackForCurrentSurface) {
            return displaySurface
        }
        val handler = decoderHandler ?: return displaySurface
        val gl = GlVideoSurfaceRenderer()
        val inputSurface = gl.initialize(
            displaySurface = displaySurface,
            width = surfaceWidth,
            height = surfaceHeight,
            callbackHandler = handler
        )
        return if (inputSurface != null && inputSurface.isValid) {
            glRenderer = gl
            decoderTargetSurface = inputSurface
            gl.updateTransform(displayMode, viewportZoom, viewportPanX, viewportPanY)
            if (lastReportedWidth > 0 && lastReportedHeight > 0) {
                gl.updateVideoSize(lastReportedWidth, lastReportedHeight)
            }
            onGlRenderingActiveChanged?.invoke(true)
            inputSurface
        } else {
            gl.release()
            glRenderer = null
            decoderTargetSurface = null
            glFallbackForCurrentSurface = true
            onGlRenderingActiveChanged?.invoke(false)
            displaySurface
        }
    }

    private fun releaseGlRendererOnHandler() {
        decoderTargetSurface = null
        glRenderer?.release()
        glRenderer = null
    }

    fun renderFrame(frame: MediaFrame) {
        val surface = outputSurface ?: return
        if (!surface.isValid || isShutDown) return
        val handler = ensureDecoderHandler() ?: return

        when (frame.header.codec) {
            W2wProtocol.CODEC_H264, W2wProtocol.CODEC_HEVC -> {
                val decision = synchronized(queueLock) {
                    pendingVideoQueue.enqueue(frame)
                }
                if (decision.requestKeyframe) {
                    notifyKeyframeNeededRateLimited()
                }
                if (decision.shouldDrain) {
                    handler.post { drainPendingVideoOnHandler() }
                }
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
        val displaySurface = outputSurface ?: run {
            clearQueues()
            return
        }
        if (!displaySurface.isValid) {
            releaseDecoderOnHandler()
            releaseGlRendererOnHandler()
            clearQueues()
            return
        }

        while (true) {
            val nextFrame = synchronized(queueLock) { pendingVideoQueue.peekFirst() } ?: return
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
                        pendingVideoQueue.removeIfFirst(nextFrame)
                    }
                    notifyKeyframeNeededRateLimited()
                    continue
                }
                releaseDecoderOnHandler()
                val targetSurface = ensureGlRendererOnHandler(displaySurface)
                if (!configureAsyncDecoderOnHandler(targetSurface, codecType, w, h)) {
                    synchronized(queueLock) { pendingVideoQueue.clear() }
                    return
                }
                hasReceivedKeyframe = true
                return
            }

            if (!hasReceivedKeyframe) {
                if (!isKeyOrConfig) {
                    synchronized(queueLock) {
                        pendingVideoQueue.removeIfFirst(nextFrame)
                    }
                    notifyKeyframeNeededRateLimited()
                    continue
                }
                hasReceivedKeyframe = true
            }

            val inIndex = availableInputIndices.removeFirstOrNull() ?: return
            val frameToQueue = synchronized(queueLock) {
                pendingVideoQueue.removeFirstOrNull()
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
                        "Frame payload (${frameToQueue.payload.size}B) exceeds decoder input buffer (${inBuf.capacity()}B); dropping and awaiting IDR"
                    )
                    codec.queueInputBuffer(inIndex, 0, 0, 0L, 0)
                    synchronized(queueLock) { pendingVideoQueue.enterRecoveryMode() }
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
                synchronized(queueLock) { pendingVideoQueue.enterRecoveryMode() }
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

        val codecNameLower = codec.name.lowercase()
        val isHisi = codecNameLower.contains("hisi")

        val codecCaps = runCatching {
            codec.codecInfo.getCapabilitiesForType(mimeType)
        }.getOrNull()
        val videoCaps = codecCaps?.videoCapabilities

        // Safe operating rate clamped to [60..240] (avoids Short.MAX_VALUE rejecting OMX.hisi configure())
        val safeOperatingRate = computeSafeOperatingRate(videoCaps, width, height)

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

        fun buildLowLatencyFormat(includeAdaptive: Boolean): MediaFormat =
            MediaFormat.createVideoFormat(mimeType, width, height).apply {
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, safeOperatingRate)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
                if (isHisi) {
                    setInteger("vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-req", 1)
                    setInteger("vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-rdy", -1)
                } else {
                    setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    setInteger("vendor.low-latency.enable", 1)
                }
                if (includeAdaptive && adaptiveMaxW > 0 && adaptiveMaxH > 0) {
                    setInteger(MediaFormat.KEY_MAX_WIDTH, adaptiveMaxW)
                    setInteger(MediaFormat.KEY_MAX_HEIGHT, adaptiveMaxH)
                }
            }

        val minimalFallbackFormat = MediaFormat.createVideoFormat(mimeType, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0)
        }

        val configTiers = buildList {
            if (adaptiveMaxW > 0 && adaptiveMaxH > 0) {
                add(Triple("tier0(low-latency+adaptive)", buildLowLatencyFormat(includeAdaptive = true), true))
            }
            add(Triple("tier1(low-latency)", buildLowLatencyFormat(includeAdaptive = false), false))
            add(Triple("tier2(minimal-fallback)", minimalFallbackFormat, false))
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
                synchronized(queueLock) { pendingVideoQueue.enterRecoveryMode() }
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
        var configuredTierLabel: String? = null
        for ((label, fmt, wantsAdaptive) in configTiers) {
            val ok = runCatching {
                codec.setCallback(callback, handler)
                codec.configure(fmt, surface, null, 0)
                true
            }.onFailure { err ->
                AppLogger.w("VideoDecoder", "$mimeType (${codec.name}) $label rejected: ${err.message}")
                runCatching { codec.reset() }
            }.getOrDefault(false)
            if (ok) {
                usedAdaptive = wantsAdaptive
                configuredTierLabel = label
                break
            }
        }

        if (configuredTierLabel == null) {
            AppLogger.e("VideoDecoder", "All configure tiers failed for $mimeType (${codec.name})")
            runCatching { codec.release() }
            return false
        }

        if (glRenderer == null) {
            applyScalingMode(codec, displayMode)
        }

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
            "Started async $mimeType decoder (${codec.name}) ${width}x${height} via $configuredTierLabel, " +
                "opRate=$safeOperatingRate, hisi=$isHisi, gl=${glRenderer?.isReady == true}, " +
                "adaptive=$usedAdaptive (${adaptiveMaxWidth}x${adaptiveMaxHeight})"
        )
        notifyVideoSizeIfChanged(width, height)
        notifyCodecIfChanged(codecType)
        return true
    }

    private fun computeSafeOperatingRate(
        videoCaps: MediaCodecInfo.VideoCapabilities?,
        width: Int,
        height: Int
    ): Int {
        val forSize = runCatching {
            videoCaps?.getSupportedFrameRatesFor(width, height)?.upper?.toInt()
        }.getOrNull()
        val overall = runCatching {
            videoCaps?.supportedFrameRates?.upper?.toInt()
        }.getOrNull()
        val candidate = forSize ?: overall ?: DEFAULT_SAFE_OPERATING_RATE
        return candidate.coerceIn(60, 240)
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
        // Detach EGL window surface before Canvas lockCanvas() draws JPEG fallback frames
        if (glRenderer != null) {
            releaseGlRendererOnHandler()
            onGlRenderingActiveChanged?.invoke(false)
        }
        notifyCodecIfChanged(W2wProtocol.CODEC_JPEG)
        AnnexBNalAndJpegHelper.renderJpegToSurface(frame, surface, displayMode)?.let { (w, h) ->
            notifyVideoSizeIfChanged(w, h)
        }
    }

    private fun notifyVideoSizeIfChanged(width: Int, height: Int) {
        if (width <= 0 || height <= 0) return
        glRenderer?.updateVideoSize(width, height)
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
     * Permanently tears down the decoder, GLES renderer, and quits the background `HandlerThread`.
     */
    fun shutdown() {
        isShutDown = true
        clearQueues()
        val handler = synchronized(threadLock) { decoderHandler }
        if (handler != null) {
            val latch = CountDownLatch(1)
            val posted = handler.post {
                try {
                    releaseDecoderOnHandler()
                    releaseGlRendererOnHandler()
                    lastReportedWidth = 0
                    lastReportedHeight = 0
                    lastReportedCodec = 0
                } finally {
                    latch.countDown()
                }
            }
            if (posted) {
                runCatching { latch.await(350L, TimeUnit.MILLISECONDS) }
            }
        }
        synchronized(threadLock) {
            outputSurface = null
            decoderHandler?.removeCallbacksAndMessages(null)
            decoderThread?.quitSafely()
            decoderThread = null
            decoderHandler = null
        }
    }

    companion object {
        private const val MAX_PENDING_FRAMES = VideoFrameDropQueue.DEFAULT_MAX_PENDING_FRAMES
        private const val DEFAULT_SAFE_OPERATING_RATE = 120
        private const val KEYFRAME_REQUEST_COOLDOWN_MS = 500L
    }
}
