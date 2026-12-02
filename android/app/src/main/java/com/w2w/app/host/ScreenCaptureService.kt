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
import android.os.IBinder
import android.util.DisplayMetrics
import android.view.Surface
import android.view.WindowManager
import androidx.core.app.NotificationCompat
import com.w2w.app.MainActivity
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.W2wProtocol
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * 被控端屏幕采集与 H.264 硬编前台服务。
 *
 * 实现要点：
 * 1. AndroidManifest 绑定 foregroundServiceType="mediaProjection"，并在 startForeground 显式传入类型；
 * 2. 常驻通知栏内置一键「停止共享」Action 按钮；
 * 3. 使用 MediaProjection + VirtualDisplay + MediaCodec("video/avc") 硬编，自动提取并随 IDR 拼接 SPS/PPS。
 */
class ScreenCaptureService : Service() {

    private var mediaProjection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var mediaCodec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var drainThread: Thread? = null

    private val running = AtomicBoolean(false)
    private val frameSeq = AtomicLong(1L)

    @Volatile
    private var cachedSpsPps: ByteArray? = null

    private var captureWidth: Int = 720
    private var captureHeight: Int = 1280

    override fun onBind(intent: Intent?): IBinder? = null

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
        val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = pm.getMediaProjection(resultCode, projectionData) ?: run {
            AppLogger.e("ScreenCapture", "getMediaProjection returned null (resultCode=$resultCode)")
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
        }, null)

        val (w, h, dpi) = computeCaptureDimensions()
        captureWidth = w
        captureHeight = h
        AppLogger.i("ScreenCapture", "Configuring H.264 hardware encoder ${w}x${h} @ ${dpi}dpi")

        val baseFormat = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, 2_500_000)
            setInteger(MediaFormat.KEY_FRAME_RATE, 30)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
        }
        val baselineFormat = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, 2_500_000)
            setInteger(MediaFormat.KEY_FRAME_RATE, 30)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            // Prefer H.264 Baseline profile for universal interoperability with desktop OpenH264 & hardware decoders
            setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
            setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel4)
        }

        val codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        val configuredBaseline = runCatching {
            codec.configure(baselineFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            true
        }.getOrDefault(false)
        if (!configuredBaseline) {
            AppLogger.w("ScreenCapture", "AVC Baseline profile rejected; falling back to default H.264 profile")
            codec.configure(baseFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        } else {
            AppLogger.i("ScreenCapture", "H.264 encoder configured with Baseline L4 profile (${codec.name})")
        }
        val surface = codec.createInputSurface()
        codec.start()

        mediaCodec = codec
        inputSurface = surface
        virtualDisplay = projection.createVirtualDisplay(
            "w2w-screen-capture",
            w,
            h,
            dpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            surface,
            null,
            null
        )

        running.set(true)
        drainThread = Thread({ drainEncoderLoop(codec) }, "w2w-h264-encoder").apply {
            start()
        }
    }

    private fun drainEncoderLoop(codec: MediaCodec) {
        val bufferInfo = MediaCodec.BufferInfo()
        while (running.get()) {
            val outIndex = runCatching { codec.dequeueOutputBuffer(bufferInfo, 20_000L) }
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
                                flags = if (isKeyFrame) W2wProtocol.FLAG_KEYFRAME else 0,
                                width = captureWidth,
                                height = captureHeight,
                                seq = frameSeq.getAndIncrement(),
                                timestampMs = System.currentTimeMillis(),
                                payloadLen = payload.size
                            )
                            HostSessionController.publishEncodedFrame(
                                W2wProtocol.MediaFrame(header, payload)
                            )
                        }
                    }
                } finally {
                    runCatching { codec.releaseOutputBuffer(outIndex, false) }
                }
            }
        }
    }

    private fun requestKeyFrame() {
        val codec = mediaCodec ?: return
        runCatching {
            val params = Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            }
            codec.setParameters(params)
        }
    }

    private fun computeCaptureDimensions(): Triple<Int, Int, Int> {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        wm.defaultDisplay?.getRealMetrics(metrics)
        val rawW = metrics.widthPixels.takeIf { it > 0 } ?: 1080
        val rawH = metrics.heightPixels.takeIf { it > 0 } ?: 1920
        val dpi = metrics.densityDpi.takeIf { it > 0 } ?: 320

        // 限制最大边为 1280，且宽高强制 16 像素对齐，兼顾清晰度与硬件编码器兼容性
        val maxSide = 1280f
        val scale = (maxSide / maxOf(rawW, rawH)).coerceAtMost(1f)
        val alignedW = (((rawW * scale).toInt() / 16) * 16).coerceAtLeast(320)
        val alignedH = (((rawH * scale).toInt() / 16) * 16).coerceAtLeast(320)
        return Triple(alignedW, alignedH, dpi)
    }

    private fun stopCaptureInternal() {
        val wasRunning = running.getAndSet(false)
        if (wasRunning) {
            AppLogger.i("ScreenCapture", "Stopping capture pipeline")
        }
        drainThread?.interrupt()
        drainThread = null
        runCatching { virtualDisplay?.release() }
        virtualDisplay = null
        runCatching { mediaCodec?.stop() }
        runCatching { mediaCodec?.release() }
        mediaCodec = null
        runCatching { inputSurface?.release() }
        inputSurface = null
        runCatching { mediaProjection?.stop() }
        mediaProjection = null
        cachedSpsPps = null
    }

    override fun onDestroy() {
        stopCaptureInternal()
        super.onDestroy()
    }

    companion object {
        const val CHANNEL_ID = "w2w_screen_sharing_channel"
        private const val NOTIFICATION_ID = 47821

        private const val ACTION_START = "com.w2w.app.action.START_CAPTURE"
        private const val ACTION_STOP = "com.w2w.app.action.STOP_CAPTURE"
        private const val ACTION_REQUEST_KEYFRAME = "com.w2w.app.action.REQUEST_KEYFRAME"

        private const val EXTRA_RESULT_CODE = "extra_result_code"
        private const val EXTRA_PROJECTION_DATA = "extra_projection_data"
        private const val EXTRA_PEER_NAME = "extra_peer_name"
        private const val EXTRA_SAS_CODE = "extra_sas_code"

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
