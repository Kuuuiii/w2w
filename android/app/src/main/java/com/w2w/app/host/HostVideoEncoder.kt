package com.w2w.app.host

import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Process
import android.os.SystemClock
import android.view.Surface
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.MediaFrameHeader
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs

/**
 * Manages the Android Host hardware video encoding pipeline (`VirtualDisplay` -> `MediaCodec` ->
 * lock-free pooled `Channel` -> transport publisher) with seamless live rotation/FPS/codec
 * reconfiguration and in-place dynamic bitrate updates.
 */
internal class HostVideoEncoder(
    private val senderScope: CoroutineScope,
    private val onPublishFrame: (MediaFrame) -> Boolean,
    private val onDisplayInfoChanged: (width: Int, height: Int, rotationDeg: Int) -> Unit
) {
    private val pipelineLock = Any()
    private val bufferPool = PayloadBufferPool()

    private var virtualDisplay: VirtualDisplay? = null
    private var mediaCodec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var drainThread: Thread? = null

    private var outboundChannel: Channel<MediaFrame>? = null
    private var senderJob: Job? = null

    private val running = AtomicBoolean(false)
    private val drainActive = AtomicBoolean(false)
    private val frameSeq = AtomicLong(1L)
    private val lastCongestionIdrMs = AtomicLong(0L)

    @Volatile
    private var cachedCsd: ByteArray? = null

    @Volatile
    private var captureWidth: Int = 720

    @Volatile
    private var captureHeight: Int = 1280

    @Volatile
    private var captureRotationDeg: Int = 0

    @Volatile
    private var lastRawWidth: Int = 0

    @Volatile
    private var lastRawHeight: Int = 0

    @Volatile
    private var lastTargetFps: Int = 60

    @Volatile
    private var activeVideoCodec: VideoCodec = VideoCodec.H264

    @Volatile
    private var activeBitrateBps: Int = 8_000_000

    @Volatile
    private var gamingModeEnabled: Boolean = false

    @Volatile
    private var lastMaxEncodeLongEdge: Int = 1280

    val isRunning: Boolean
        get() = running.get()

    fun start(
        projection: MediaProjection,
        spec: DisplaySpec,
        preferredCodec: VideoCodec,
        requestedBitrateBps: Int,
        gamingMode: Boolean,
        peerMaxLongEdge: Int = 0,
        callbackHandler: Handler
    ): Boolean {
        stop()
        gamingModeEnabled = gamingMode

        val channel = Channel<MediaFrame>(capacity = OUTBOUND_QUEUE_CAPACITY)
        outboundChannel = channel
        senderJob = senderScope.launch {
            for (frame in channel) {
                if (!isActive || !running.get()) {
                    bufferPool.recycle(frame.payload)
                    break
                }
                try {
                    val sent = onPublishFrame(frame)
                    if (!sent && !frame.header.isKeyframe) {
                        requestCongestionIdrRateLimited()
                    }
                } finally {
                    bufferPool.recycle(frame.payload)
                }
            }
        }

        running.set(true)
        synchronized(pipelineLock) {
            val created = HostEncoderFactory.createConfiguredEncoder(
                rawW = spec.rawWidth,
                rawH = spec.rawHeight,
                targetFps = spec.targetFps,
                preferredCodec = preferredCodec,
                requestedBitrateBps = requestedBitrateBps,
                gamingModeEnabled = gamingMode,
                peerMaxLongEdge = peerMaxLongEdge
            ) ?: run {
                AppLogger.e("ScreenCapture", "Failed to initialize hardware video encoder")
                running.set(false)
                return false
            }

            applyInputSurfaceFrameRate(created.surface, spec.targetFps)

            mediaCodec = created.codec
            inputSurface = created.surface
            captureWidth = created.width
            captureHeight = created.height
            activeVideoCodec = created.videoCodec
            activeBitrateBps = created.bitrateBps
            captureRotationDeg = spec.rotationDeg
            lastRawWidth = spec.rawWidth
            lastRawHeight = spec.rawHeight
            lastTargetFps = spec.targetFps
            lastMaxEncodeLongEdge = HostEncoderFactory.computeMaxEncodeLongEdge(
                gamingModeEnabled = gamingMode,
                peerMaxLongEdge = peerMaxLongEdge,
                targetFps = spec.targetFps
            )

            virtualDisplay = projection.createVirtualDisplay(
                "w2w-screen-capture",
                created.width,
                created.height,
                spec.dpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                created.surface,
                null,
                callbackHandler
            )

            startDrainThreadLocked(created.codec, created.videoCodec)
        }

        // VirtualDisplay with AUTO_MIRROR already renders upright pixels in the current orientation's
        // dimensions (captureWidth x captureHeight); emit rotationDeg = 0 so receivers do not double-rotate.
        onDisplayInfoChanged(captureWidth, captureHeight, 0)
        return true
    }

    fun reconfigureIfChanged(
        spec: DisplaySpec,
        overrideRawW: Int?,
        overrideRawH: Int?,
        preferredCodec: VideoCodec,
        requestedBitrateBps: Int,
        gamingMode: Boolean,
        peerMaxLongEdge: Int = 0,
        force: Boolean
    ) {
        if (!running.get()) return
        val effectiveRawW = overrideRawW?.takeIf { it > 0 } ?: spec.rawWidth
        val effectiveRawH = overrideRawH?.takeIf { it > 0 } ?: spec.rawHeight
        val targetCodec = HostEncoderFactory.resolveEffectiveCodec(preferredCodec)
        val desiredMaxEdge = HostEncoderFactory.computeMaxEncodeLongEdge(
            gamingModeEnabled = gamingMode,
            peerMaxLongEdge = peerMaxLongEdge,
            targetFps = spec.targetFps
        )
        gamingModeEnabled = gamingMode

        if (!force &&
            effectiveRawW == lastRawWidth &&
            effectiveRawH == lastRawHeight &&
            spec.rotationDeg == captureRotationDeg &&
            spec.targetFps == lastTargetFps &&
            targetCodec == activeVideoCodec &&
            desiredMaxEdge == lastMaxEncodeLongEdge
        ) {
            return
        }

        AppLogger.i(
            "ScreenCapture",
            "Reconfiguring encoder: ${lastRawWidth}x${lastRawHeight}@${lastTargetFps}fps(${activeVideoCodec.wireName}, maxEdge=$lastMaxEncodeLongEdge) -> " +
                "${effectiveRawW}x${effectiveRawH}@${spec.targetFps}fps(${targetCodec.wireName}, maxEdge=$desiredMaxEdge) rot=${spec.rotationDeg}°"
        )

        synchronized(pipelineLock) {
            if (!running.get()) return
            val vd = virtualDisplay ?: return

            outboundChannel?.let { ch ->
                while (true) {
                    val stale = ch.tryReceive().getOrNull() ?: break
                    bufferPool.recycle(stale.payload)
                }
            }

            stopDrainAndEncoderLocked()
            cachedCsd = null

            val created = HostEncoderFactory.createConfiguredEncoder(
                rawW = effectiveRawW,
                rawH = effectiveRawH,
                targetFps = spec.targetFps,
                preferredCodec = targetCodec,
                requestedBitrateBps = requestedBitrateBps,
                gamingModeEnabled = gamingMode,
                peerMaxLongEdge = peerMaxLongEdge
            ) ?: run {
                AppLogger.e("ScreenCapture", "Reconfigure failed: unable to create video encoder")
                return
            }

            applyInputSurfaceFrameRate(created.surface, spec.targetFps)

            mediaCodec = created.codec
            inputSurface = created.surface
            captureWidth = created.width
            captureHeight = created.height
            activeVideoCodec = created.videoCodec
            activeBitrateBps = created.bitrateBps
            captureRotationDeg = spec.rotationDeg
            lastRawWidth = effectiveRawW
            lastRawHeight = effectiveRawH
            lastTargetFps = spec.targetFps
            lastMaxEncodeLongEdge = desiredMaxEdge

            runCatching {
                vd.setSurface(created.surface)
                vd.resize(created.width, created.height, spec.dpi)
            }.onFailure { err ->
                AppLogger.e("ScreenCapture", "VirtualDisplay resize/setSurface failed", err)
            }

            startDrainThreadLocked(created.codec, created.videoCodec)
        }

        // VirtualDisplay already outputs upright rotated frames; keep wire rotationDeg = 0.
        onDisplayInfoChanged(captureWidth, captureHeight, 0)
    }

    fun needsReconfigure(
        targetCodec: VideoCodec,
        targetFps: Int,
        gamingMode: Boolean = gamingModeEnabled,
        peerMaxLongEdge: Int = 0
    ): Boolean {
        val desiredMaxEdge = HostEncoderFactory.computeMaxEncodeLongEdge(
            gamingModeEnabled = gamingMode,
            peerMaxLongEdge = peerMaxLongEdge,
            targetFps = targetFps
        )
        return targetCodec != activeVideoCodec ||
            targetFps != lastTargetFps ||
            desiredMaxEdge != lastMaxEncodeLongEdge
    }

    private fun applyInputSurfaceFrameRate(surface: Surface, targetFps: Int) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && surface.isValid) {
            runCatching {
                surface.setFrameRate(
                    targetFps.toFloat(),
                    Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
                )
            }.onFailure { err ->
                AppLogger.w("ScreenCapture", "inputSurface.setFrameRate(${targetFps}fps) failed: ${err.message}")
            }
        }
    }

    private fun requestCongestionIdrRateLimited() {
        val now = SystemClock.uptimeMillis()
        val prev = lastCongestionIdrMs.get()
        if (now - prev >= CONGESTION_IDR_COOLDOWN_MS && lastCongestionIdrMs.compareAndSet(prev, now)) {
            requestKeyFrame()
        }
    }

    fun requestKeyFrame() {
        val codec = mediaCodec ?: return
        runCatching {
            val params = Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            }
            codec.setParameters(params)
        }
    }

    fun setDynamicBitrateBps(bitrateBps: Int) {
        val clamped = bitrateBps.coerceIn(HostEncoderFactory.MIN_BITRATE_BPS, HostEncoderFactory.MAX_BITRATE_BPS)
        if (abs(clamped - activeBitrateBps) < 250_000) return
        val codec = mediaCodec ?: return
        runCatching {
            val params = Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, clamped)
            }
            codec.setParameters(params)
            activeBitrateBps = clamped
        }
    }

    private fun startDrainThreadLocked(codec: MediaCodec, videoCodec: VideoCodec) {
        drainActive.set(true)
        drainThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            drainEncoderLoop(codec, videoCodec)
        }, "w2w-${videoCodec.wireName.lowercase()}-encoder").apply {
            start()
        }
    }

    private fun drainEncoderLoop(codec: MediaCodec, videoCodec: VideoCodec) {
        val bufferInfo = MediaCodec.BufferInfo()
        while (running.get() && drainActive.get()) {
            val outIndex = runCatching { codec.dequeueOutputBuffer(bufferInfo, 10_000L) }
                .getOrElse { break }
            if (outIndex >= 0) {
                try {
                    val outBuf: ByteBuffer = codec.getOutputBuffer(outIndex) ?: continue
                    val frameSize = bufferInfo.size
                    if (frameSize > 0) {
                        outBuf.position(bufferInfo.offset)
                        outBuf.limit(bufferInfo.offset + frameSize)

                        val isCodecConfig = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                        val isKeyFrame = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                        if (isCodecConfig) {
                            val csd = ByteArray(frameSize)
                            outBuf.get(csd)
                            cachedCsd = csd
                            AppLogger.i(
                                "ScreenCapture",
                                "Cached ${videoCodec.wireName} codec config (${csd.size} bytes)"
                            )
                        } else {
                            val csd = if (isKeyFrame) cachedCsd else null
                            val totalLen = frameSize + (csd?.size ?: 0)
                            val payloadBuf = bufferPool.acquire(totalLen)
                            if (csd != null) {
                                System.arraycopy(csd, 0, payloadBuf, 0, csd.size)
                                outBuf.get(payloadBuf, csd.size, frameSize)
                            } else {
                                outBuf.get(payloadBuf, 0, frameSize)
                            }

                            val header = MediaFrameHeader(
                                codec = videoCodec.code,
                                flags = W2wProtocol.flagsWithRotation(
                                    keyframe = isKeyFrame,
                                    rotationDeg = 0,
                                    gamingMode = gamingModeEnabled
                                ),
                                width = captureWidth,
                                height = captureHeight,
                                seq = frameSeq.getAndIncrement(),
                                timestampMs = System.currentTimeMillis(),
                                payloadLen = totalLen
                            )
                            enqueueEncodedFrameNonBlocking(MediaFrame(header, payloadBuf))
                        }
                    }
                } finally {
                    runCatching { codec.releaseOutputBuffer(outIndex, false) }
                }
            }
        }
    }

    private fun enqueueEncodedFrameNonBlocking(frame: MediaFrame) {
        val ch = outboundChannel ?: run {
            bufferPool.recycle(frame.payload)
            return
        }
        if (ch.trySend(frame).isSuccess) return

        if (frame.header.isKeyframe) {
            val evicted = ch.tryReceive().getOrNull()
            if (evicted != null) {
                bufferPool.recycle(evicted.payload)
            }
            if (!ch.trySend(frame).isSuccess) {
                bufferPool.recycle(frame.payload)
            }
        } else {
            bufferPool.recycle(frame.payload)
            requestCongestionIdrRateLimited()
        }
    }

    private fun stopDrainAndEncoderLocked() {
        drainActive.set(false)
        val thread = drainThread
        drainThread = null
        thread?.interrupt()
        if (thread != null && thread !== Thread.currentThread()) {
            runCatching { thread.join(300L) }
        }
        runCatching { mediaCodec?.stop() }
        runCatching { mediaCodec?.release() }
        mediaCodec = null
        runCatching { inputSurface?.release() }
        inputSurface = null
    }

    fun stop() {
        running.set(false)
        outboundChannel?.close()
        outboundChannel = null
        senderJob?.cancel()
        senderJob = null
        bufferPool.clear()
        synchronized(pipelineLock) {
            stopDrainAndEncoderLocked()
            runCatching { virtualDisplay?.release() }
            virtualDisplay = null
        }
        cachedCsd = null
    }

    companion object {
        private const val OUTBOUND_QUEUE_CAPACITY = 2
        private const val CONGESTION_IDR_COOLDOWN_MS = 500L
    }
}
