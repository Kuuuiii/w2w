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
import com.w2w.app.controller.VideoDecoderRenderer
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
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.roundToInt

/**
 * High-refresh (up to 144/165/240 FPS) low-latency Android host screen capture & H.264/HEVC
 * hardware encoding foreground service.
 *
 * - Bound to `foregroundServiceType="mediaProjection"` with persistent notification + one-tap Stop.
 * - Uncapped native display refresh rate, clamped to `min(localMaxHz, peerMaxHz)` when peer
 *   [W2wProtocol.ControlMessage.DisplayCapabilities] is exchanged.
 * - Supports hardware HEVC (`video/hevc`) when negotiated via Gaming Mode, with automatic fallback
 *   to hardware H.264 (`video/avc`).
 * - Supports zero-restart in-place dynamic bitrate tuning via `MediaCodec.PARAMETER_KEY_VIDEO_BITRATE`.
 * - Pooled output byte buffers eliminate steady-state per-frame heap allocations in the drain loop.
 */
class ScreenCaptureService : Service() {

    private data class DisplaySpec(
        val rawWidth: Int,
        val rawHeight: Int,
        val dpi: Int,
        val rotationDeg: Int,
        val localMaxFps: Int,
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

    // Small lock-free pool of reusable frame payload buffers (recycled once sender completes)
    private val payloadBufferPool = ConcurrentLinkedQueue<ByteArray>()
    private val pooledBufferCount = AtomicInteger(0)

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
    private var activeVideoCodec: W2wProtocol.VideoCodec = W2wProtocol.VideoCodec.H264

    @Volatile
    private var activeBitrateBps: Int = 8_000_000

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
                    scheduleDebouncedReconfigure(overrideRawW = width, overrideRawH = height, force = false)
                }
            }
        }, ctrlHandler)

        val channel = Channel<W2wProtocol.MediaFrame>(capacity = OUTBOUND_QUEUE_CAPACITY)
        outboundChannel = channel
        senderJob = senderScope.launch {
            for (frame in channel) {
                if (!isActive || !running.get()) {
                    recyclePayloadBuffer(frame.payload)
                    break
                }
                try {
                    HostSessionController.publishEncodedFrame(frame)
                } finally {
                    recyclePayloadBuffer(frame.payload)
                }
            }
        }

        val spec = queryLiveDisplaySpec()
        running.set(true)

        synchronized(pipelineLock) {
            val created = createConfiguredEncoder(
                rawW = spec.rawWidth,
                rawH = spec.rawHeight,
                targetFps = spec.targetFps,
                preferredCodec = desiredCodec,
                requestedBitrateBps = desiredBitrateBps
            ) ?: run {
                AppLogger.e("ScreenCapture", "Failed to initialize hardware video encoder")
                stopCaptureInternal()
                stopSelf()
                return
            }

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

            virtualDisplay = projection.createVirtualDisplay(
                "w2w-screen-capture",
                created.width,
                created.height,
                spec.dpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                created.surface,
                null,
                ctrlHandler
            )

            startDrainThreadLocked(created.codec, created.videoCodec)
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
                scheduleDebouncedReconfigure(overrideRawW = null, overrideRawH = null, force = false)
            }
        }
        displayListener = listener
        dm.registerDisplayListener(listener, handler)
    }

    private fun scheduleDebouncedReconfigure(
        overrideRawW: Int?,
        overrideRawH: Int?,
        force: Boolean
    ) {
        val handler = controlHandler ?: return
        pendingReconfigureRunnable?.let { handler.removeCallbacks(it) }
        val task = Runnable {
            if (!running.get()) return@Runnable
            reconfigureIfChanged(overrideRawW, overrideRawH, force)
        }
        pendingReconfigureRunnable = task
        handler.postDelayed(task, if (force) 20L else RESIZE_DEBOUNCE_MS)
    }

    private fun reconfigureIfChanged(
        overrideRawW: Int?,
        overrideRawH: Int?,
        force: Boolean
    ) {
        val spec = queryLiveDisplaySpec()
        val effectiveRawW = overrideRawW?.takeIf { it > 0 } ?: spec.rawWidth
        val effectiveRawH = overrideRawH?.takeIf { it > 0 } ?: spec.rawHeight
        val targetCodec = resolveEffectiveCodec(desiredCodec)

        if (!force &&
            effectiveRawW == lastRawWidth &&
            effectiveRawH == lastRawHeight &&
            spec.rotationDeg == captureRotationDeg &&
            spec.targetFps == lastTargetFps &&
            targetCodec == activeVideoCodec
        ) {
            return
        }

        AppLogger.i(
            "ScreenCapture",
            "Reconfiguring encoder: ${lastRawWidth}x${lastRawHeight}@${lastTargetFps}fps(${activeVideoCodec.wireName}) -> " +
                "${effectiveRawW}x${effectiveRawH}@${spec.targetFps}fps(${targetCodec.wireName}) rot=${spec.rotationDeg}°"
        )

        synchronized(pipelineLock) {
            if (!running.get()) return
            val vd = virtualDisplay ?: return

            // Flush stale frames queued for the old resolution/codec
            outboundChannel?.let { ch ->
                while (true) {
                    val stale = ch.tryReceive().getOrNull() ?: break
                    recyclePayloadBuffer(stale.payload)
                }
            }

            stopDrainAndEncoderLocked()
            cachedCsd = null

            val created = createConfiguredEncoder(
                rawW = effectiveRawW,
                rawH = effectiveRawH,
                targetFps = spec.targetFps,
                preferredCodec = targetCodec,
                requestedBitrateBps = desiredBitrateBps
            )
            if (created == null) {
                AppLogger.e("ScreenCapture", "Reconfigure failed: unable to create video encoder")
                return
            }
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

            // Resize existing VirtualDisplay + swap Surface with zero consent re-prompt
            runCatching {
                vd.setSurface(created.surface)
                vd.resize(created.width, created.height, spec.dpi)
            }.onFailure { err ->
                AppLogger.e("ScreenCapture", "VirtualDisplay resize/setSurface failed", err)
            }

            startDrainThreadLocked(created.codec, created.videoCodec)
        }

        HostSessionController.sendDisplayInfo(captureWidth, captureHeight, captureRotationDeg)
    }

    private data class CreatedEncoder(
        val codec: MediaCodec,
        val surface: Surface,
        val width: Int,
        val height: Int,
        val videoCodec: W2wProtocol.VideoCodec,
        val bitrateBps: Int
    )

    private fun resolveEffectiveCodec(preferred: W2wProtocol.VideoCodec): W2wProtocol.VideoCodec {
        if (preferred == W2wProtocol.VideoCodec.HEVC && VideoDecoderRenderer.isHardwareHevcEncodeSupported()) {
            return W2wProtocol.VideoCodec.HEVC
        }
        return W2wProtocol.VideoCodec.H264
    }

    private fun createConfiguredEncoder(
        rawW: Int,
        rawH: Int,
        targetFps: Int,
        preferredCodec: W2wProtocol.VideoCodec,
        requestedBitrateBps: Int
    ): CreatedEncoder? {
        val effectivePreferred = resolveEffectiveCodec(preferredCodec)
        if (effectivePreferred == W2wProtocol.VideoCodec.HEVC) {
            createSingleCodecEncoder(
                rawW = rawW,
                rawH = rawH,
                targetFps = targetFps,
                videoCodec = W2wProtocol.VideoCodec.HEVC,
                requestedBitrateBps = requestedBitrateBps
            )?.let { return it }
            AppLogger.w("ScreenCapture", "HEVC HW encoder init failed; falling back to H.264")
        }
        return createSingleCodecEncoder(
            rawW = rawW,
            rawH = rawH,
            targetFps = targetFps,
            videoCodec = W2wProtocol.VideoCodec.H264,
            requestedBitrateBps = requestedBitrateBps
        )
    }

    private fun createSingleCodecEncoder(
        rawW: Int,
        rawH: Int,
        targetFps: Int,
        videoCodec: W2wProtocol.VideoCodec,
        requestedBitrateBps: Int
    ): CreatedEncoder? {
        val mimeType = if (videoCodec == W2wProtocol.VideoCodec.HEVC) {
            MediaFormat.MIMETYPE_VIDEO_HEVC
        } else {
            MediaFormat.MIMETYPE_VIDEO_AVC
        }
        val preferredHwName = VideoDecoderRenderer.findHardwareEncoderName(mimeType)
        val codec = runCatching {
            if (preferredHwName != null) {
                MediaCodec.createByCodecName(preferredHwName)
            } else {
                MediaCodec.createEncoderByType(mimeType)
            }
        }.recoverCatching {
            MediaCodec.createEncoderByType(mimeType)
        }.onFailure { err ->
            AppLogger.e("ScreenCapture", "createEncoder($mimeType) failed", err)
        }.getOrNull() ?: return null

        val videoCaps = runCatching {
            codec.codecInfo.getCapabilitiesForType(mimeType).videoCapabilities
        }.getOrNull()

        val (encW, encH) = computeAlignedEncodeSize(rawW, rawH, videoCaps)
        val bitrate = if (requestedBitrateBps > 0) {
            requestedBitrateBps.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
        } else {
            computeTargetBitrate(targetFps, videoCodec)
        }

        AppLogger.i(
            "ScreenCapture",
            "Configuring ${videoCodec.wireName} encoder (${codec.name}): raw=${rawW}x${rawH} -> enc=${encW}x${encH} @ ${targetFps}fps, " +
                "bitrate=${bitrate / 1000}kbps (gaming=$gamingModeEnabled)"
        )

        val candidateFormats = buildEncoderFormatCandidates(
            mimeType = mimeType,
            videoCodec = videoCodec,
            w = encW,
            h = encH,
            targetFps = targetFps,
            bitrate = bitrate
        )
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

        AppLogger.i("ScreenCapture", "${videoCodec.wireName} encoder configured using tier #$configuredIndex")

        return runCatching {
            val surface = codec.createInputSurface()
            codec.start()
            CreatedEncoder(codec, surface, encW, encH, videoCodec, bitrate)
        }.onFailure { err ->
            AppLogger.e("ScreenCapture", "Failed to start $mimeType encoder input surface", err)
            runCatching { codec.release() }
        }.getOrNull()
    }

    private fun buildEncoderFormatCandidates(
        mimeType: String,
        videoCodec: W2wProtocol.VideoCodec,
        w: Int,
        h: Int,
        targetFps: Int,
        bitrate: Int
    ): List<MediaFormat> {
        fun buildFormat(
            useCbr: Boolean,
            useExplicitProfile: Boolean,
            includeLevel: Boolean,
            includeLowLatencyHints: Boolean
        ): MediaFormat = MediaFormat.createVideoFormat(mimeType, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, targetFps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, if (gamingModeEnabled) 3 else 5)
            if (includeLowLatencyHints) {
                setInteger(MediaFormat.KEY_PRIORITY, 0)
                setInteger(MediaFormat.KEY_OPERATING_RATE, targetFps)
                setInteger(MediaFormat.KEY_LATENCY, 1)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
            }
            if (useCbr) {
                setInteger(
                    MediaFormat.KEY_BITRATE_MODE,
                    MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                )
            }
            if (useExplicitProfile) {
                if (videoCodec == W2wProtocol.VideoCodec.HEVC) {
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
                    if (includeLevel) {
                        setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.HEVCMainTierLevel41)
                    }
                } else {
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
                    if (includeLevel) {
                        setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel42)
                    }
                }
            }
        }

        return listOf(
            buildFormat(useCbr = true, useExplicitProfile = true, includeLevel = true, includeLowLatencyHints = true),
            buildFormat(useCbr = true, useExplicitProfile = true, includeLevel = false, includeLowLatencyHints = true),
            buildFormat(useCbr = false, useExplicitProfile = true, includeLevel = false, includeLowLatencyHints = true),
            buildFormat(useCbr = true, useExplicitProfile = false, includeLevel = false, includeLowLatencyHints = true),
            buildFormat(useCbr = false, useExplicitProfile = false, includeLevel = false, includeLowLatencyHints = true),
            buildFormat(useCbr = false, useExplicitProfile = false, includeLevel = false, includeLowLatencyHints = false)
        )
    }

    private fun acquirePayloadBuffer(minSize: Int): ByteArray {
        var candidate = payloadBufferPool.poll()
        while (candidate != null) {
            pooledBufferCount.decrementAndGet()
            if (candidate.size >= minSize) {
                return candidate
            }
            candidate = payloadBufferPool.poll()
        }
        val allocSize = maxOf(minSize, 64 * 1024)
        return ByteArray(allocSize)
    }

    private fun recyclePayloadBuffer(buffer: ByteArray) {
        if (buffer.size > MAX_POOLED_BUFFER_BYTES) return
        if (pooledBufferCount.get() >= MAX_POOL_ENTRIES) return
        pooledBufferCount.incrementAndGet()
        payloadBufferPool.offer(buffer)
    }

    private fun startDrainThreadLocked(codec: MediaCodec, videoCodec: W2wProtocol.VideoCodec) {
        drainActive.set(true)
        drainThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            drainEncoderLoop(codec, videoCodec)
        }, "w2w-${videoCodec.wireName.lowercase()}-encoder").apply {
            start()
        }
    }

    private fun drainEncoderLoop(codec: MediaCodec, videoCodec: W2wProtocol.VideoCodec) {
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
                            val payloadBuf = acquirePayloadBuffer(totalLen)
                            if (csd != null) {
                                System.arraycopy(csd, 0, payloadBuf, 0, csd.size)
                                outBuf.get(payloadBuf, csd.size, frameSize)
                            } else {
                                outBuf.get(payloadBuf, 0, frameSize)
                            }

                            val header = W2wProtocol.MediaFrameHeader(
                                codec = videoCodec.code,
                                flags = W2wProtocol.flagsWithRotation(
                                    keyframe = isKeyFrame,
                                    rotationDeg = captureRotationDeg,
                                    gamingMode = gamingModeEnabled
                                ),
                                width = captureWidth,
                                height = captureHeight,
                                seq = frameSeq.getAndIncrement(),
                                timestampMs = System.currentTimeMillis(),
                                payloadLen = totalLen
                            )
                            enqueueEncodedFrameNonBlocking(W2wProtocol.MediaFrame(header, payloadBuf))
                        }
                    }
                } finally {
                    runCatching { codec.releaseOutputBuffer(outIndex, false) }
                }
            }
        }
    }

    private fun enqueueEncodedFrameNonBlocking(frame: W2wProtocol.MediaFrame) {
        val ch = outboundChannel ?: run {
            recyclePayloadBuffer(frame.payload)
            return
        }
        if (ch.trySend(frame).isSuccess) return

        // Channel is saturated by transport backpressure: never stall MediaCodec!
        if (frame.header.isKeyframe) {
            val evicted = ch.tryReceive().getOrNull()
            if (evicted != null) {
                recyclePayloadBuffer(evicted.payload)
            }
            if (!ch.trySend(frame).isSuccess) {
                recyclePayloadBuffer(frame.payload)
            }
        } else {
            recyclePayloadBuffer(frame.payload)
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

    fun setDynamicBitrateBps(bitrateBps: Int) {
        val clamped = bitrateBps.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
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

    fun applyConfigUpdate() {
        if (!running.get()) return
        val spec = queryLiveDisplaySpec()
        val targetCodec = resolveEffectiveCodec(desiredCodec)
        if (targetCodec != activeVideoCodec || spec.targetFps != lastTargetFps) {
            scheduleDebouncedReconfigure(overrideRawW = null, overrideRawH = null, force = true)
        } else if (desiredBitrateBps > 0) {
            setDynamicBitrateBps(desiredBitrateBps)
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

        val localMaxFps = queryDisplayMaxRefreshHz(display)
        var targetFps = localMaxFps
        val peerCap = peerMaxRefreshHz
        if (peerCap > 0) {
            targetFps = minOf(targetFps, peerCap)
        }
        val explicitFps = desiredTargetFps
        if (explicitFps > 0) {
            targetFps = minOf(targetFps, explicitFps)
        }
        targetFps = targetFps.coerceIn(30, 240)

        return DisplaySpec(
            rawWidth = rawW,
            rawHeight = rawH,
            dpi = dpi,
            rotationDeg = rotDeg,
            localMaxFps = localMaxFps,
            targetFps = targetFps
        )
    }

    private fun computeAlignedEncodeSize(
        rawW: Int,
        rawH: Int,
        videoCaps: MediaCodecInfo.VideoCapabilities?
    ): Pair<Int, Int> {
        val wAlign = videoCaps?.widthAlignment?.coerceAtLeast(2) ?: 2
        val hAlign = videoCaps?.heightAlignment?.coerceAtLeast(2) ?: 2

        val maxSide = if (gamingModeEnabled) 1920.0 else 1280.0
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

        val fallbackW = ((scaledW.toInt() / 16) * 16).coerceAtLeast(320)
        val fallbackH = ((scaledH.toInt() / 16) * 16).coerceAtLeast(320)
        return fallbackW to fallbackH
    }

    private fun computeTargetBitrate(targetFps: Int, codec: W2wProtocol.VideoCodec): Int {
        // Scale 6 Mbps @ 60fps up to 20 Mbps @ 165-240fps; HEVC needs ~25% less bitrate for equal quality
        val baseBps = when {
            targetFps >= 140 -> 18_000_000
            targetFps >= 115 -> 14_000_000
            targetFps >= 85 -> 10_000_000
            else -> 6_000_000
        }
        val adjusted = if (codec == W2wProtocol.VideoCodec.HEVC) (baseBps * 3) / 4 else baseBps
        return adjusted.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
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
        payloadBufferPool.clear()
        pooledBufferCount.set(0)

        synchronized(pipelineLock) {
            stopDrainAndEncoderLocked()
            runCatching { virtualDisplay?.release() }
            virtualDisplay = null
        }

        runCatching { mediaProjection?.stop() }
        mediaProjection = null
        cachedCsd = null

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
        private const val MIN_BITRATE_BPS = 1_500_000
        private const val MAX_BITRATE_BPS = 35_000_000
        private const val MAX_POOLED_BUFFER_BYTES = 1024 * 1024
        private const val MAX_POOL_ENTRIES = 6

        private const val ACTION_START = "com.w2w.app.action.START_CAPTURE"
        private const val ACTION_STOP = "com.w2w.app.action.STOP_CAPTURE"
        private const val ACTION_REQUEST_KEYFRAME = "com.w2w.app.action.REQUEST_KEYFRAME"

        private const val EXTRA_RESULT_CODE = "extra_result_code"
        private const val EXTRA_PROJECTION_DATA = "extra_projection_data"
        private const val EXTRA_PEER_NAME = "extra_peer_name"
        private const val EXTRA_SAS_CODE = "extra_sas_code"

        @Volatile
        private var activeInstance: ScreenCaptureService? = null

        @Volatile
        private var gamingModeEnabled: Boolean = false

        @Volatile
        private var desiredCodec: W2wProtocol.VideoCodec = W2wProtocol.VideoCodec.H264

        @Volatile
        private var desiredTargetFps: Int = 0

        @Volatile
        private var desiredBitrateBps: Int = 0

        @Volatile
        private var peerMaxRefreshHz: Int = 0

        fun resetSessionTuning() {
            gamingModeEnabled = false
            desiredCodec = W2wProtocol.VideoCodec.H264
            desiredTargetFps = 0
            desiredBitrateBps = 0
            peerMaxRefreshHz = 0
        }

        fun updatePeerMaxRefreshHz(maxHz: Int) {
            if (maxHz in 30..360) {
                peerMaxRefreshHz = maxHz
                activeInstance?.applyConfigUpdate()
            }
        }

        fun updateGamingConfig(
            enabled: Boolean,
            targetFps: Int,
            targetBitrateKbps: Int,
            preferredCodec: W2wProtocol.VideoCodec
        ) {
            gamingModeEnabled = enabled
            desiredTargetFps = targetFps.coerceIn(0, 240)
            desiredBitrateBps = if (targetBitrateKbps > 0) {
                (targetBitrateKbps.toLong() * 1000L).coerceIn(
                    MIN_BITRATE_BPS.toLong(),
                    MAX_BITRATE_BPS.toLong()
                ).toInt()
            } else {
                0
            }
            desiredCodec = preferredCodec
            activeInstance?.applyConfigUpdate()
        }

        fun updateLiveBitrateBps(bitrateBps: Int) {
            desiredBitrateBps = bitrateBps.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
            activeInstance?.setDynamicBitrateBps(desiredBitrateBps)
        }

        fun queryDisplayMaxRefreshHz(display: Display?): Int {
            if (display == null) return 60
            val currentMode = display.mode
            val supported = runCatching { display.supportedModes }.getOrNull().orEmpty()
            val sameResModes = supported.filter {
                it.physicalWidth == currentMode.physicalWidth && it.physicalHeight == currentMode.physicalHeight
            }
            val bestHz = sameResModes.maxOfOrNull { it.refreshRate }
                ?: supported.maxOfOrNull { it.refreshRate }
                ?: currentMode.refreshRate
            return bestHz.roundToInt().coerceIn(60, 240)
        }

        fun queryLocalDisplayCapabilities(context: Context): W2wProtocol.ControlMessage.DisplayCapabilities {
            val dm = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
            val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
            val mode = display?.mode
            val maxW = mode?.physicalWidth?.takeIf { it > 0 } ?: 1080
            val maxH = mode?.physicalHeight?.takeIf { it > 0 } ?: 1920
            val maxHz = queryDisplayMaxRefreshHz(display)
            val supportsHevc = VideoDecoderRenderer.isHardwareHevcDecodeSupported() ||
                VideoDecoderRenderer.isHardwareHevcEncodeSupported()
            val supportsHdr10 = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE && display != null) {
                runCatching {
                    val hdrTypes = display.mode.supportedHdrTypes
                    hdrTypes.contains(Display.HdrCapabilities.HDR_TYPE_HDR10)
                }.getOrDefault(false)
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && display != null) {
                runCatching {
                    @Suppress("DEPRECATION")
                    val hdrTypes = display.hdrCapabilities?.supportedHdrTypes
                    hdrTypes != null && hdrTypes.contains(Display.HdrCapabilities.HDR_TYPE_HDR10)
                }.getOrDefault(false)
            } else {
                false
            }
            return W2wProtocol.ControlMessage.DisplayCapabilities(
                maxWidth = maxW,
                maxHeight = maxH,
                maxRefreshHz = maxHz,
                supportsHevc = supportsHevc,
                supportsHdr10 = supportsHdr10
            )
        }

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
            resetSessionTuning()
            runCatching {
                context.stopService(Intent(context, ScreenCaptureService::class.java))
            }
        }
    }
}
