package com.w2w.app.controller

import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Rect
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
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.ui.DisplayMode
import com.w2w.app.ui.ViewportTransform
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/**
 * 120 Hz zero-copy hardware H.264 decoder & fallback JPEG renderer.
 *
 * - Runs async [MediaCodec.Callback] on a dedicated `HandlerThread("w2w-video-decoder", THREAD_PRIORITY_URGENT_DISPLAY)`
 *   calling `releaseOutputBuffer(index, true)` immediately on every output buffer (eliminating both
 *   the synchronous `dequeueOutputBuffer(0L)` stuck-last-frame bug and multi-frame decode lag).
 * - Configures low-latency decode (`KEY_LOW_LATENCY`, `KEY_PRIORITY = 0`, `KEY_OPERATING_RATE`, safe
 *   vendor low-latency hints) + `FEATURE_AdaptivePlayback` for flicker-free rotation.
 * - Reads true visible crop rectangle in `onOutputFormatChanged` and reports `(width, height)`.
 * - Decouples incoming network frames with a bounded capacity-3 queue (drops stale non-IDR frames &
 *   requests IDR on overflow).
 */
class VideoDecoderRenderer {

    @Volatile
    var onVideoSizeChanged: ((width: Int, height: Int) -> Unit)? = null

    @Volatile
    var onKeyframeNeeded: (() -> Unit)? = null

    private val threadLock = Any()
    private var decoderThread: HandlerThread? = null
    private var decoderHandler: Handler? = null

    // Shared bounded frame queue (written on P2pSession IO thread, drained on decoderHandler)
    private val queueLock = Any()
    private val pendingH264Queue = ArrayDeque<W2wProtocol.MediaFrame>(MAX_PENDING_FRAMES + 1)
    private var pendingJpegFrame: W2wProtocol.MediaFrame? = null
    private val lastKeyframeRequestMs = AtomicLong(0L)

    // State accessed exclusively on `decoderHandler`
    @Volatile
    private var outputSurface: Surface? = null

    @Volatile
    private var displayMode: DisplayMode = DisplayMode.FIT

    private var activeDecoder: MediaCodec? = null
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private var adaptivePlaybackEnabled: Boolean = false
    private var adaptiveMaxWidth: Int = 0
    private var adaptiveMaxHeight: Int = 0
    private var hasReceivedKeyframe: Boolean = false
    private var lastReportedWidth: Int = 0
    private var lastReportedHeight: Int = 0
    private val availableInputIndices = ArrayDeque<Int>()

    private fun ensureDecoderHandler(): Handler {
        synchronized(threadLock) {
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
        val handler = ensureDecoderHandler()
        if (surface == null) {
            // Synchronously detach & release MediaCodec before surfaceDestroyed returns so HWC never
            // renders into a destroyed ANativeWindow.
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

    fun renderFrame(frame: W2wProtocol.MediaFrame) {
        val surface = outputSurface ?: return
        if (!surface.isValid) return
        val handler = ensureDecoderHandler()

        when (frame.header.codec) {
            W2wProtocol.CODEC_H264 -> {
                var droppedStale = false
                synchronized(queueLock) {
                    if (pendingH264Queue.size >= MAX_PENDING_FRAMES) {
                        if (frame.header.isKeyframe || containsSpsNal(frame.payload)) {
                            pendingH264Queue.clear()
                            pendingH264Queue.addLast(frame)
                        } else {
                            // Drop stale non-IDR frames to keep decode latency minimal
                            val iter = pendingH264Queue.iterator()
                            var removedAny = false
                            while (iter.hasNext()) {
                                val candidate = iter.next()
                                if (!candidate.header.isKeyframe) {
                                    iter.remove()
                                    removedAny = true
                                    break
                                }
                            }
                            if (!removedAny && pendingH264Queue.isNotEmpty()) {
                                pendingH264Queue.removeFirst()
                            }
                            pendingH264Queue.addLast(frame)
                            droppedStale = true
                        }
                    } else {
                        pendingH264Queue.addLast(frame)
                    }
                }
                if (droppedStale) {
                    notifyKeyframeNeededRateLimited()
                }
                handler.post { drainPendingH264OnHandler() }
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

    private fun drainPendingH264OnHandler() {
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
            val nextFrame = synchronized(queueLock) { pendingH264Queue.firstOrNull() } ?: return
            val w = nextFrame.header.width.coerceAtLeast(16)
            val h = nextFrame.header.height.coerceAtLeast(16)
            val isKeyOrSps = nextFrame.header.isKeyframe || containsSpsNal(nextFrame.payload)

            val needCreate = when {
                activeDecoder == null -> true
                configuredWidth == w && configuredHeight == h -> false
                adaptivePlaybackEnabled && w <= adaptiveMaxWidth && h <= adaptiveMaxHeight -> {
                    // Seamless AdaptivePlayback resolution switch without tearing down MediaCodec
                    configuredWidth = w
                    configuredHeight = h
                    false
                }
                else -> true
            }

            if (needCreate) {
                if (!isKeyOrSps) {
                    // Discard inter-frames until a keyframe / SPS arrives
                    synchronized(queueLock) {
                        if (pendingH264Queue.firstOrNull() === nextFrame) {
                            pendingH264Queue.removeFirst()
                        }
                    }
                    notifyKeyframeNeededRateLimited()
                    continue
                }
                releaseDecoderOnHandler()
                val created = configureAsyncDecoderOnHandler(surface, w, h)
                if (!created) {
                    synchronized(queueLock) { pendingH264Queue.clear() }
                    return
                }
                hasReceivedKeyframe = true
                // Wait for async onInputBufferAvailable callback to feed this frame
                return
            }

            if (!hasReceivedKeyframe) {
                if (!isKeyOrSps) {
                    synchronized(queueLock) {
                        if (pendingH264Queue.firstOrNull() === nextFrame) {
                            pendingH264Queue.removeFirst()
                        }
                    }
                    notifyKeyframeNeededRateLimited()
                    continue
                }
                hasReceivedKeyframe = true
            }

            val inIndex = availableInputIndices.removeFirstOrNull() ?: return
            val frameToQueue = synchronized(queueLock) {
                if (pendingH264Queue.isNotEmpty()) pendingH264Queue.removeFirst() else null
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

    private fun configureAsyncDecoderOnHandler(surface: Surface, width: Int, height: Int): Boolean {
        val handler = decoderHandler ?: return false
        val codec = runCatching {
            MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        }.onFailure { err ->
            AppLogger.e("VideoDecoder", "createDecoderByType(video/avc) failed", err)
        }.getOrNull() ?: return false

        val codecCaps = runCatching {
            codec.codecInfo.getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
        }.getOrNull()
        val videoCaps = codecCaps?.videoCapabilities

        // Determine safe AdaptivePlayback ceiling via VideoCapabilities.isSizeSupported
        var adaptiveMaxW = 0
        var adaptiveMaxH = 0
        val supportsAdaptive = codecCaps?.isFeatureSupported(
            MediaCodecInfo.CodecCapabilities.FEATURE_AdaptivePlayback
        ) == true
        if (supportsAdaptive && videoCaps != null) {
            val chosen = selectAdaptiveMaxDimensions(videoCaps, width, height)
            if (chosen != null) {
                adaptiveMaxW = chosen.first
                adaptiveMaxH = chosen.second
            }
        }

        val lowLatencyFormat = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt())
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            // Safe vendor low-latency hints (ignored by non-matching chipsets)
            setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
            setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
            setInteger("vendor.low-latency.enable", 1)
            if (adaptiveMaxW > 0 && adaptiveMaxH > 0) {
                setInteger(MediaFormat.KEY_MAX_WIDTH, adaptiveMaxW)
                setInteger(MediaFormat.KEY_MAX_HEIGHT, adaptiveMaxH)
            }
        }

        val fallbackFormat = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(MediaFormat.KEY_PRIORITY, 0)
        }

        val callback = object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
                if (mc !== activeDecoder) return
                availableInputIndices.addLast(index)
                drainPendingH264OnHandler()
            }

            override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                if (mc !== activeDecoder) return
                // Immediately render to SurfaceView with zero timestamp hold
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
            AppLogger.w("VideoDecoder", "Low-latency/adaptive decoder config rejected (${firstErr.message}); retrying fallback format")
            runCatching { codec.reset() }
            runCatching {
                codec.setCallback(callback, handler)
                codec.configure(fallbackFormat, surface, null, 0)
                usedAdaptive = false
                true
            }.onFailure { fallbackErr ->
                AppLogger.e("VideoDecoder", "Fallback H.264 decoder configure failed", fallbackErr)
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
            AppLogger.e("VideoDecoder", "MediaCodec.start() failed", err)
            runCatching { codec.release() }
        }.getOrDefault(false)

        if (!started) return false

        activeDecoder = codec
        configuredWidth = width
        configuredHeight = height
        adaptivePlaybackEnabled = usedAdaptive
        adaptiveMaxWidth = if (usedAdaptive) adaptiveMaxW else 0
        adaptiveMaxHeight = if (usedAdaptive) adaptiveMaxH else 0
        availableInputIndices.clear()
        AppLogger.i(
            "VideoDecoder",
            "Started async H.264 decoder (${codec.name}) ${width}x${height}, adaptive=$usedAdaptive (${adaptiveMaxWidth}x${adaptiveMaxHeight})"
        )
        notifyVideoSizeIfChanged(width, height)
        return true
    }

    private fun selectAdaptiveMaxDimensions(
        videoCaps: MediaCodecInfo.VideoCapabilities,
        initialW: Int,
        initialH: Int
    ): Pair<Int, Int>? {
        val candidates = listOf(
            maxOf(1920, initialW) to maxOf(1920, initialH),
            maxOf(1280, initialW) to maxOf(1280, initialH)
        )
        for ((mw, mh) in candidates) {
            val supported = runCatching { videoCaps.isSizeSupported(mw, mh) }.getOrDefault(false)
            if (supported) return mw to mh
        }
        return null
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
        val bmp = BitmapFactory.decodeByteArray(frame.payload, 0, frame.payload.size) ?: return
        try {
            notifyVideoSizeIfChanged(bmp.width, bmp.height)
            runCatching {
                val canvas = surface.lockCanvas(null)
                try {
                    val rects = ViewportTransform.computeJpegRects(
                        canvasWidth = canvas.width,
                        canvasHeight = canvas.height,
                        bitmapWidth = bmp.width,
                        bitmapHeight = bmp.height,
                        mode = displayMode
                    )
                    if (displayMode == DisplayMode.FIT) {
                        canvas.drawColor(Color.BLACK)
                    }
                    val src = Rect(rects.srcLeft, rects.srcTop, rects.srcRight, rects.srcBottom)
                    val dst = Rect(rects.dstLeft, rects.dstTop, rects.dstRight, rects.dstBottom)
                    canvas.drawBitmap(bmp, src, dst, null)
                } finally {
                    surface.unlockCanvasAndPost(canvas)
                }
            }
        } finally {
            if (!bmp.isRecycled) bmp.recycle()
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

    private fun notifyKeyframeNeededRateLimited() {
        val now = SystemClock.uptimeMillis()
        val prev = lastKeyframeRequestMs.get()
        if (now - prev >= KEYFRAME_REQUEST_COOLDOWN_MS && lastKeyframeRequestMs.compareAndSet(prev, now)) {
            onKeyframeNeeded?.invoke()
        }
    }

    private fun containsSpsNal(data: ByteArray): Boolean {
        var i = 0
        while (i + 4 < data.size) {
            if (data[i] == 0.toByte() && data[i + 1] == 0.toByte()) {
                val nalIndex = when {
                    data[i + 2] == 1.toByte() -> i + 3
                    data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte() -> i + 4
                    else -> -1
                }
                if (nalIndex in data.indices) {
                    val nalType = data[nalIndex].toInt() and 0x1F
                    if (nalType == 7 || nalType == 5) return true
                }
            }
            i++
        }
        return false
    }

    private fun clearQueues() {
        synchronized(queueLock) {
            pendingH264Queue.clear()
            pendingJpegFrame = null
        }
    }

    private fun releaseDecoderOnHandler() {
        val codec = activeDecoder
        activeDecoder = null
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
                } finally {
                    latch.countDown()
                }
            }
            if (posted) {
                runCatching { latch.await(300L, TimeUnit.MILLISECONDS) }
            }
        }
    }

    companion object {
        private const val MAX_PENDING_FRAMES = 3
        private const val KEYFRAME_REQUEST_COOLDOWN_MS = 500L
    }
}
