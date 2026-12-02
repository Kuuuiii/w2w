package com.w2w.app.host

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Process
import android.os.SystemClock
import android.util.DisplayMetrics
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import androidx.core.app.NotificationCompat
import com.w2w.app.MainActivity
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.roundToInt

/**
 * 120 FPS low-latency Android host screen capture & H.264 hardware encoding foreground service.
 *
 * - Bound to `foregroundServiceType="mediaProjection"` with persistent notification + one-tap Stop.
 * - Live display bounds (API 30+ `maximumWindowMetrics.bounds` / API 26-29 `getRealMetrics`) +
 *   dynamic rotation/resize via `DisplayListener` (120ms debounce) and API 34+ `onCapturedContentResize`
 *   using `virtualDisplay.resize` + `setSurface` (zero re-consent!).
 * - Bounded capacity-2 outbound `Channel` decouples `MediaCodec` draining from TCP writes so
 *   `releaseOutputBuffer` never blocks on network backpressure.
 */
class ScreenCaptureService : Service() {

    private data class DisplaySpec(
        val rawWidth: Int,
        val rawHeight: Int,
        val dpi: Int,
        val rotationDeg: Int,
        val targetFps: Int
    )

    private val pipelineLock = Any()
    private val senderScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private var mediaProjection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var mediaCodec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var drainThread: Thread? = null

    private var controlThread: HandlerThread? = null
    private var controlHandler: Handler? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var pendingReconfigureRunnable: Runnable? = null

    private var outboundChannel: Channel<W2wProtocol.MediaFrame>? = null
    private var senderJob: Job? = null

    private val running = AtomicBoolean(false)
    private val drainActive = AtomicBoolean(false)
    private val frameSeq = AtomicLong(1L)
    private val lastCongestionIdrMs = AtomicLong(0L)

    @Volatile
    private var cachedSpsPps: ByteArray? = null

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

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        activeInstance = this
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                AppLogger.i("ScreenCapture", "Stop requested from notification action")
                stopCaptureInternal()
                HostSessionController.stopAllSharingAndListening(
                    LocaleHelper.getString(this, R.string.host_status_stopped_notif)
                )
                stopSelf()
                return START_NOT_STICKY
            }

            ACTION_REQUEST_KEYFRAME -> {
                requestKeyFrame()
                return START_STICKY
            }

            ACTION_START -> {
                val peerName = intent.getStringExtra(EXTRA_PEER_NAME)
                    ?: LocaleHelper.getString(this, R.string.host_remote_controller_fallback)
                val sasCode = intent.getStringExtra(EXTRA_SAS_CODE) ?: "----"
                val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, -1)
                val projectionData: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(EXTRA_PROJECTION_DATA, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(EXTRA_PROJECTION_DATA)
                }

                startForegroundWithCompliance(peerName, sasCode)

                if (projectionData == null) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                startCapturePipeline(resultCode, projectionData)
                return START_STICKY
            }
        }
        return START_NOT_STICKY
    }

    private fun startForegroundWithCompliance(peerName: String, sasCode: String) {
        val locCtx = LocaleHelper.localizedContext(this)
        ensureNotificationChannel(locCtx)
        val openAppIntent = PendingIntent.getActivity(
            this,
            100,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val stopIntent = PendingIntent.getService(
            this,
            101,
            Intent(this, ScreenCaptureService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val notification: Notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_menu_view)
            .setContentTitle(locCtx.getString(R.string.notif_sharing_title, sasCode))
            .setContentText(locCtx.getString(R.string.notif_sharing_text, peerName))
            .setOngoing(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setColor(0xFFDC2626.toInt())
            .setContentIntent(openAppIntent)
            .addAction(
                android.R.drawable.ic_menu_close_clear_cancel,
                locCtx.getString(R.string.notif_sharing_stop),
                stopIntent
            )
            .build()

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun startCapturePipeline(resultCode: Int, projectionData: Intent) {
        stopCaptureInternal()

        val ctrlThread = HandlerThread("w2w-capture-ctrl", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
        val ctrlHandler = Handler(ctrlThread.looper)
        controlThread = ctrlThread
        controlHandler = ctrlHandler

        val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = pm.getMediaProjection(resultCode, projectionData) ?: run {
            AppLogger.e("ScreenCapture", "getMediaProjection returned null (resultCode=$resultCode)")
            stopCaptureInternal()
            stopSelf()
            return
        }
        mediaProjection = projection

        projection.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                AppLogger.w("ScreenCapture", "MediaProjection stopped by system")
                stopCaptureInternal()
                HostSessionController.stopAllSharingAndListening(
                    LocaleHelper.getString(this@ScreenCaptureService, R.string.host_status_stopped_system)
                )
                stopSelf()
            }

            override fun onCapturedContentResize(width: Int, height: Int) {
                if (!running.get()) return
                if (width > 0 && height > 0) {
                    scheduleDebouncedReconfigure(overrideRawW = width, overrideRawH = height)
                }
            }
        }, ctrlHandler)

        val channel = Channel<W2wProtocol.MediaFrame>(capacity = OUTBOUND_QUEUE_CAPACITY)
        outboundChannel = channel
        senderJob = senderScope.launch {
            for (frame in channel) {
                if (!isActive || !running.get()) break
                HostSessionController.publishEncodedFrame(frame)
            }
        }

        val spec = queryLiveDisplaySpec()
        running.set(true)

        synchronized(pipelineLock) {
            val (codec, surface, encW, encH) = createConfiguredEncoder(spec.rawWidth, spec.rawHeight, spec.targetFps)
                ?: run {
                    AppLogger.e("ScreenCapture", "Failed to initialize H.264 hardware encoder")
                    stopCaptureInternal()
                    stopSelf()
                    return
                }

            mediaCodec = codec
            inputSurface = surface
            captureWidth = encW
            captureHeight = encH
            captureRotationDeg = spec.rotationDeg
            lastRawWidth = spec.rawWidth
            lastRawHeight = spec.rawHeight
            lastTargetFps = spec.targetFps

            virtualDisplay = projection.createVirtualDisplay(
                "w2w-screen-capture",
                encW,
                encH,
                spec.dpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                surface,
                null,
                ctrlHandler
            )

            startDrainThreadLocked(codec)
        }

        HostSessionController.sendDisplayInfo(captureWidth, captureHeight, captureRotationDeg)
        registerDisplayListener(ctrlHandler)
    }

    private fun registerDisplayListener(handler: Handler) {
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) = Unit
            override fun onDisplayRemoved(displayId: Int) = Unit
            override fun onDisplayChanged(displayId: Int) {
                if (displayId != Display.DEFAULT_DISPLAY || !running.get()) return
                scheduleDebouncedReconfigure(overrideRawW = null, overrideRawH = null)
            }
        }
        displayListener = listener
        dm.registerDisplayListener(listener, handler)
    }

    private fun scheduleDebouncedReconfigure(overrideRawW: Int?, overrideRawH: Int?) {
        val handler = controlHandler ?: return
        pendingReconfigureRunnable?.let { handler.removeCallbacks(it) }
        val task = Runnable {
            if (!running.get()) return@Runnable
            reconfigureIfChanged(overrideRawW, overrideRawH)
        }
        pendingReconfigureRunnable = task
        handler.postDelayed(task, RESIZE_DEBOUNCE_MS)
    }

    private fun reconfigureIfChanged(overrideRawW: Int?, overrideRawH: Int?) {
        val spec = queryLiveDisplaySpec()
        val effectiveRawW = overrideRawW?.takeIf { it > 0 } ?: spec.rawWidth
        val effectiveRawH = overrideRawH?.takeIf { it > 0 } ?: spec.rawHeight

        if (effectiveRawW == lastRawWidth &&
            effectiveRawH == lastRawHeight &&
            spec.rotationDeg == captureRotationDeg
        ) {
            return
        }

        AppLogger.i(
            "ScreenCapture",
            "Display changed: ${lastRawWidth}x${lastRawHeight}@${captureRotationDeg}° -> " +
                "${effectiveRawW}x${effectiveRawH}@${spec.rotationDeg}° (${spec.targetFps}fps); reconfiguring encoder"
        )

        synchronized(pipelineLock) {
            if (!running.get()) return
            val vd = virtualDisplay ?: return

            // Flush stale frames queued for the old resolution
            outboundChannel?.let { ch ->
                while (ch.tryReceive().isSuccess) {
                    // discard stale frame
                }
            }

            // Stop previous encoder & drain loop cleanly
            stopDrainAndEncoderLocked()
            cachedSpsPps = null

            val created = createConfiguredEncoder(effectiveRawW, effectiveRawH, spec.targetFps)
            if (created == null) {
                AppLogger.e("ScreenCapture", "Reconfigure failed: unable to create H.264 encoder")
                return
            }
            val (newCodec, newSurface, encW, encH) = created
            mediaCodec = newCodec
            inputSurface = newSurface
            captureWidth = encW
            captureHeight = encH
            captureRotationDeg = spec.rotationDeg
            lastRawWidth = effectiveRawW
            lastRawHeight = effectiveRawH
            lastTargetFps = spec.targetFps

            // Resize existing VirtualDisplay + swap Surface with zero consent re-prompt
            runCatching {
                vd.setSurface(newSurface)
                vd.resize(encW, encH, spec.dpi)
            }.onFailure { err ->
                AppLogger.e("ScreenCapture", "VirtualDisplay resize/setSurface failed", err)
            }

            startDrainThreadLocked(newCodec)
        }

        HostSessionController.sendDisplayInfo(captureWidth, captureHeight, captureRotationDeg)
    }

    private data class CreatedEncoder(
        val codec: MediaCodec,
        val surface: Surface,
        val width: Int,
        val height: Int
    )

    private fun createConfiguredEncoder(
        rawW: Int,
        rawH: Int,
        targetFps: Int
    ): CreatedEncoder? {
        val codec = runCatching {
            MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        }.onFailure { err ->
            AppLogger.e("ScreenCapture", "createEncoderByType(video/avc) failed", err)
        }.getOrNull() ?: return null

        val videoCaps = runCatching {
            codec.codecInfo
                .getCapabilitiesForType(MediaFormat.MIMETYPE_VIDEO_AVC)
                .videoCapabilities
        }.getOrNull()

        val (encW, encH) = computeAlignedEncodeSize(rawW, rawH, videoCaps)
        val bitrate = computeTargetBitrate(targetFps)

        AppLogger.i(
            "ScreenCapture",
            "Configuring H.264 encoder (${codec.name}): raw=${rawW}x${rawH} -> enc=${encW}x${encH} @ ${targetFps}fps, " +
                "bitrate=${bitrate / 1_000_000}Mbps (align=${videoCaps?.widthAlignment ?: 2}x${videoCaps?.heightAlignment ?: 2})"
        )

        val candidateFormats = buildEncoderFormatCandidates(encW, encH, targetFps, bitrate)
        var configuredIndex = -1
        for ((idx, fmt) in candidateFormats.withIndex()) {
            val ok = runCatching {
                codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                true
            }.getOrDefault(false)
            if (ok) {
                configuredIndex = idx
                break
            } else {
                runCatching { codec.reset() }
            }
        }

        if (configuredIndex < 0) {
            runCatching { codec.release() }
            return null
        }

        AppLogger.i("ScreenCapture", "H.264 encoder configured using profile tier #$configuredIndex")

        return runCatching {
            val surface = codec.createInputSurface()
            codec.start()
            CreatedEncoder(codec, surface, encW, encH)
        }.onFailure { err ->
            AppLogger.e("ScreenCapture", "Failed to start encoder input surface", err)
            runCatching { codec.release() }
        }.getOrNull()
    }

    private fun buildEncoderFormatCandidates(
        w: Int,
        h: Int,
        targetFps: Int,
        bitrate: Int
    ): List<MediaFormat> {
        fun baseLowLatency(
            useCbr: Boolean,
            useBaseline: Boolean,
            includeLevel: Boolean,
            includeLowLatencyHints: Boolean
        ): MediaFormat = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, targetFps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 5)
            if (includeLowLatencyHints) {
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, targetFps)
                setInteger(MediaFormat.KEY_LATENCY, 1)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
            }
            if (useCbr) {
                setInteger(
                    MediaFormat.KEY_BITRATE_MODE,
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                )
            }
            if (useBaseline) {
                setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
                if (includeLevel) {
                    // Level 4.2 covers 1280x720@120fps cleanly
                    setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel42)
                }
            }
        }

        return listOf(
            baseLowLatency(useCbr = true, useBaseline = true, includeLevel = true, includeLowLatencyHints = true),
            baseLowLatency(useCbr = true, useBaseline = true, includeLevel = false, includeLowLatencyHints = true),
            baseLowLatency(useCbr = false, useBaseline = true, includeLevel = false, includeLowLatencyHints = true),
            baseLowLatency(useCbr = true, useBaseline = false, includeLevel = false, includeLowLatencyHints = true),
            baseLowLatency(useCbr = false, useBaseline = false, includeLevel = false, includeLowLatencyHints = true),
            baseLowLatency(useCbr = false, useBaseline = false, includeLevel = false, includeLowLatencyHints = false)
        )
    }

    private fun startDrainThreadLocked(codec: MediaCodec) {
        drainActive.set(true)
        drainThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            drainEncoderLoop(codec)
        }, "w2w-h264-encoder").apply {
            start()
        }
    }

    private fun drainEncoderLoop(codec: MediaCodec) {
        val bufferInfo = MediaCodec.BufferInfo()
        while (running.get() && drainActive.get()) {
            val outIndex = runCatching { codec.dequeueOutputBuffer(bufferInfo, 10_000L) }
                .getOrElse { break }
            if (outIndex >= 0) {
                try {
                    val outBuf: ByteBuffer = codec.getOutputBuffer(outIndex) ?: continue
                    if (bufferInfo.size > 0) {
                        outBuf.position(bufferInfo.offset)
                        outBuf.limit(bufferInfo.offset + bufferInfo.size)
                        val raw = ByteArray(bufferInfo.size)
                        outBuf.get(raw)

                        val isCodecConfig = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                        val isKeyFrame = (bufferInfo.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                        if (isCodecConfig) {
                            cachedSpsPps = raw
                            AppLogger.i("ScreenCapture", "Cached H.264 SPS/PPS codec config (${raw.size} bytes)")
                        } else {
                            val payload = if (isKeyFrame && cachedSpsPps != null) {
                                val csd = cachedSpsPps!!
                                ByteArray(csd.size + raw.size).also { merged ->
                                    System.arraycopy(csd, 0, merged, 0, csd.size)
                                    System.arraycopy(raw, 0, merged, csd.size, raw.size)
                                }
                            } else {
                                raw
                            }

                            val header = W2wProtocol.MediaFrameHeader(
                                codec = W2wProtocol.CODEC_H264,
                                flags = W2wProtocol.flagsWithRotation(isKeyFrame, captureRotationDeg),
                                width = captureWidth,
                                height = captureHeight,
                                seq = frameSeq.getAndIncrement(),
                                timestampMs = System.currentTimeMillis(),
                                payloadLen = payload.size
                            )
                            enqueueEncodedFrameNonBlocking(W2wProtocol.MediaFrame(header, payload))
                        }
                    }
                } finally {
                    runCatching { codec.releaseOutputBuffer(outIndex, false) }
                }
            }
        }
    }

    private fun enqueueEncodedFrameNonBlocking(frame: W2wProtocol.MediaFrame) {
        val ch = outboundChannel ?: return
        if (ch.trySend(frame).isSuccess) return

        // Channel is saturated by TCP backpressure: never stall MediaCodec!
        if (frame.header.isKeyframe) {
            // Evict one stale frame to prioritize the fresh keyframe
            ch.tryReceive()
            ch.trySend(frame)
        } else {
            // Drop stale non-IDR frame and request a fresh IDR (rate-limited to avoid storms)
            val now = SystemClock.uptimeMillis()
            val prev = lastCongestionIdrMs.get()
            if (now - prev >= CONGESTION_IDR_COOLDOWN_MS && lastCongestionIdrMs.compareAndSet(prev, now)) {
                requestKeyFrame()
            }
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

    private fun queryLiveDisplaySpec(): DisplaySpec {
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager

        var rawW: Int
        var rawH: Int
        var dpi: Int
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = wm.maximumWindowMetrics.bounds
            rawW = bounds.width()
            rawH = bounds.height()
            dpi = resources.configuration.densityDpi
        } else {
            val metrics = DisplayMetrics()
            if (display != null) {
                @Suppress("DEPRECATION")
                display.getRealMetrics(metrics)
            } else {
                @Suppress("DEPRECATION")
                wm.defaultDisplay?.getRealMetrics(metrics)
            }
            rawW = metrics.widthPixels
            rawH = metrics.heightPixels
            dpi = metrics.densityDpi
        }

        if (rawW <= 0) rawW = 1080
        if (rawH <= 0) rawH = 1920
        if (dpi <= 0) dpi = 320

        val rotDeg = when (display?.rotation ?: Surface.ROTATION_0) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }

        val targetFps = selectTargetFps(display)
        return DisplaySpec(
            rawWidth = rawW,
            rawHeight = rawH,
            dpi = dpi,
            rotationDeg = rotDeg,
            targetFps = targetFps
        )
    }

    private fun selectTargetFps(display: Display?): Int {
        if (display == null) return 60
        val currentMode = display.mode
        val supported = runCatching { display.supportedModes }.getOrNull().orEmpty()
        val sameResModes = supported.filter {
            it.physicalWidth == currentMode.physicalWidth && it.physicalHeight == currentMode.physicalHeight
        }
        val bestHz = sameResModes.firstOrNull { it.refreshRate in 115f..125f }?.refreshRate
            ?: sameResModes.filter { it.refreshRate <= 125f }.maxOfOrNull { it.refreshRate }
            ?: currentMode.refreshRate
        return bestHz.roundToInt().coerceIn(60, 120)
    }

    private fun computeAlignedEncodeSize(
        rawW: Int,
        rawH: Int,
        videoCaps: MediaCodecInfo.VideoCapabilities?
    ): Pair<Int, Int> {
        val wAlign = videoCaps?.widthAlignment?.coerceAtLeast(2) ?: 2
        val hAlign = videoCaps?.heightAlignment?.coerceAtLeast(2) ?: 2

        val maxSide = 1280.0
        val scale = (maxSide / maxOf(rawW, rawH).toDouble()).coerceAtMost(1.0)
        val scaledW = rawW * scale
        val scaledH = rawH * scale
        val targetAspect = rawW.toDouble() / rawH.toDouble()

        val minW = maxOf(320, videoCaps?.supportedWidths?.lower ?: 320)
        val maxW = videoCaps?.supportedWidths?.upper ?: 4096
        val minH = maxOf(320, videoCaps?.supportedHeights?.lower ?: 320)
        val maxH = videoCaps?.supportedHeights?.upper ?: 4096

        fun clampAlign(v: Int, align: Int, lo: Int, hi: Int): Int {
            val clamped = v.coerceIn(lo, hi)
            return ((clamped / align) * align).coerceAtLeast(lo)
        }

        val floorW = clampAlign((floor(scaledW / wAlign).toInt()) * wAlign, wAlign, minW, maxW)
        val ceilW = clampAlign((ceil(scaledW / wAlign).toInt()) * wAlign, wAlign, minW, maxW)
        val floorH = clampAlign((floor(scaledH / hAlign).toInt()) * hAlign, hAlign, minH, maxH)
        val ceilH = clampAlign((ceil(scaledH / hAlign).toInt()) * hAlign, hAlign, minH, maxH)

        val candidates = listOf(
            floorW to floorH,
            ceilW to floorH,
            floorW to ceilH,
            ceilW to ceilH
        ).distinct()

        val bestSupported = candidates
            .filter { (w, h) -> videoCaps == null || runCatching { videoCaps.isSizeSupported(w, h) }.getOrDefault(true) }
            .minByOrNull { (w, h) -> abs((w.toDouble() / h.toDouble()) - targetAspect) }

        if (bestSupported != null) return bestSupported

        // Safe fallback (16-aligned)
        val fallbackW = ((scaledW.toInt() / 16) * 16).coerceAtLeast(320)
        val fallbackH = ((scaledH.toInt() / 16) * 16).coerceAtLeast(320)
        return fallbackW to fallbackH
    }

    private fun computeTargetBitrate(targetFps: Int): Int {
        // Scale 5 Mbps @ 60fps up to 10 Mbps @ 120fps
        val extraFps = (targetFps - 60).coerceIn(0, 60)
        return (5_000_000L + (extraFps * 5_000_000L) / 60L).toInt().coerceIn(5_000_000, 10_000_000)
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

    private fun stopCaptureInternal() {
        val wasRunning = running.getAndSet(false)
        if (wasRunning) {
            AppLogger.i("ScreenCapture", "Stopping capture pipeline")
        }

        displayListener?.let { listener ->
            runCatching {
                val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
                dm?.unregisterDisplayListener(listener)
            }
        }
        displayListener = null

        pendingReconfigureRunnable?.let { controlHandler?.removeCallbacks(it) }
        pendingReconfigureRunnable = null

        outboundChannel?.close()
        outboundChannel = null
        senderJob?.cancel()
        senderJob = null

        synchronized(pipelineLock) {
            stopDrainAndEncoderLocked()
            runCatching { virtualDisplay?.release() }
            virtualDisplay = null
        }

        runCatching { mediaProjection?.stop() }
        mediaProjection = null
        cachedSpsPps = null

        controlThread?.quitSafely()
        controlThread = null
        controlHandler = null
    }

    override fun onDestroy() {
        stopCaptureInternal()
        if (activeInstance === this) {
            activeInstance = null
        }
        super.onDestroy()
    }

    companion object {
        const val CHANNEL_ID = "w2w_screen_sharing_channel"
        private const val NOTIFICATION_ID = 47821
        private const val OUTBOUND_QUEUE_CAPACITY = 2
        private const val RESIZE_DEBOUNCE_MS = 120L
        private const val CONGESTION_IDR_COOLDOWN_MS = 500L

        private const val ACTION_START = "com.w2w.app.action.START_CAPTURE"
        private const val ACTION_STOP = "com.w2w.app.action.STOP_CAPTURE"
        private const val ACTION_REQUEST_KEYFRAME = "com.w2w.app.action.REQUEST_KEYFRAME"

        private const val EXTRA_RESULT_CODE = "extra_result_code"
        private const val EXTRA_PROJECTION_DATA = "extra_projection_data"
        private const val EXTRA_PEER_NAME = "extra_peer_name"
        private const val EXTRA_SAS_CODE = "extra_sas_code"

        @Volatile
        private var activeInstance: ScreenCaptureService? = null

        fun requestKeyFrameNow(context: Context?) {
            val inst = activeInstance
            if (inst != null) {
                inst.requestKeyFrame()
                return
            }
            if (context != null) {
                runCatching {
                    val intent = Intent(context, ScreenCaptureService::class.java).apply {
                        action = ACTION_REQUEST_KEYFRAME
                    }
                    context.startService(intent)
                }
            }
        }

        fun ensureNotificationChannel(context: Context) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                    val channel = NotificationChannel(
                        CHANNEL_ID,
                        context.getString(R.string.notification_channel_sharing_name),
                        NotificationManager.IMPORTANCE_HIGH
                    ).apply {
                        description = context.getString(R.string.notification_channel_sharing_desc)
                        setShowBadge(true)
                    }
                    nm.createNotificationChannel(channel)
                }
            }
        }

        fun startSharing(
            context: Context,
            resultCode: Int,
            projectionData: Intent,
            peerName: String,
            sasCode: String
        ) {
            val intent = Intent(context, ScreenCaptureService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_RESULT_CODE, resultCode)
                putExtra(EXTRA_PROJECTION_DATA, projectionData)
                putExtra(EXTRA_PEER_NAME, peerName)
                putExtra(EXTRA_SAS_CODE, sasCode)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stopSharing(context: Context) {
            runCatching {
                context.stopService(Intent(context, ScreenCaptureService::class.java))
            }
        }
    }
}
