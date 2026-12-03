package com.w2w.app.host

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.view.Surface
import androidx.core.app.NotificationCompat
import com.w2w.app.MainActivity
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.media.HardwareCodecCatalog
import com.w2w.app.protocol.VideoCodec
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor

internal data class DisplaySpec(
    val rawWidth: Int,
    val rawHeight: Int,
    val dpi: Int,
    val rotationDeg: Int,
    val localMaxFps: Int,
    val targetFps: Int
)

internal data class CreatedEncoder(
    val codec: MediaCodec,
    val surface: Surface,
    val width: Int,
    val height: Int,
    val videoCodec: VideoCodec,
    val bitrateBps: Int
)

/**
 * Lock-free reusable frame payload buffer pool avoiding steady-state GC churn in the encoder loop.
 */
internal class PayloadBufferPool(
    private val maxBufferBytes: Int = 1024 * 1024,
    private val maxEntries: Int = 6
) {
    private val pool = ConcurrentLinkedQueue<ByteArray>()
    private val count = AtomicInteger(0)

    fun acquire(minSize: Int): ByteArray {
        var candidate = pool.poll()
        while (candidate != null) {
            count.decrementAndGet()
            if (candidate.size >= minSize) return candidate
            candidate = pool.poll()
        }
        return ByteArray(maxOf(minSize, 64 * 1024))
    }

    fun recycle(buffer: ByteArray) {
        if (buffer.size > maxBufferBytes) return
        if (count.get() >= maxEntries) return
        count.incrementAndGet()
        pool.offer(buffer)
    }

    fun clear() {
        pool.clear()
        count.set(0)
    }
}

/**
 * Hardware H.264 / HEVC encoder factory & aligned resolution / bitrate selector.
 */
internal object HostEncoderFactory {
    const val MIN_BITRATE_BPS = 1_500_000
    const val MAX_BITRATE_BPS = 35_000_000

    fun resolveEffectiveCodec(preferred: VideoCodec): VideoCodec {
        if (preferred == VideoCodec.HEVC && HardwareCodecCatalog.isHardwareHevcEncodeSupported()) {
            return VideoCodec.HEVC
        }
        return VideoCodec.H264
    }

    fun createConfiguredEncoder(
        rawW: Int,
        rawH: Int,
        targetFps: Int,
        preferredCodec: VideoCodec,
        requestedBitrateBps: Int,
        gamingModeEnabled: Boolean,
        peerMaxLongEdge: Int = 0
    ): CreatedEncoder? {
        val effectivePreferred = resolveEffectiveCodec(preferredCodec)
        if (effectivePreferred == VideoCodec.HEVC) {
            createSingleCodecEncoder(
                rawW = rawW,
                rawH = rawH,
                targetFps = targetFps,
                videoCodec = VideoCodec.HEVC,
                requestedBitrateBps = requestedBitrateBps,
                gamingModeEnabled = gamingModeEnabled,
                peerMaxLongEdge = peerMaxLongEdge
            )?.let { return it }
            AppLogger.w("ScreenCapture", "HEVC HW encoder init failed; falling back to H.264")
        }
        return createSingleCodecEncoder(
            rawW = rawW,
            rawH = rawH,
            targetFps = targetFps,
            videoCodec = VideoCodec.H264,
            requestedBitrateBps = requestedBitrateBps,
            gamingModeEnabled = gamingModeEnabled,
            peerMaxLongEdge = peerMaxLongEdge
        )
    }

    private fun createSingleCodecEncoder(
        rawW: Int,
        rawH: Int,
        targetFps: Int,
        videoCodec: VideoCodec,
        requestedBitrateBps: Int,
        gamingModeEnabled: Boolean,
        peerMaxLongEdge: Int
    ): CreatedEncoder? {
        val mimeType = if (videoCodec == VideoCodec.HEVC) {
            MediaFormat.MIMETYPE_VIDEO_HEVC
        } else {
            MediaFormat.MIMETYPE_VIDEO_AVC
        }
        val preferredHwName = HardwareCodecCatalog.findHardwareEncoderName(mimeType)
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

        val (encW, encH) = computeAlignedEncodeSize(
            rawW = rawW,
            rawH = rawH,
            videoCaps = videoCaps,
            gamingModeEnabled = gamingModeEnabled,
            peerMaxLongEdge = peerMaxLongEdge,
            targetFps = targetFps
        )
        val bitrate = if (requestedBitrateBps > 0) {
            requestedBitrateBps.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
        } else {
            computeTargetBitrate(targetFps, videoCodec, encW, encH)
        }

        AppLogger.i(
            "ScreenCapture",
            "Configuring ${videoCodec.wireName} encoder (${codec.name}): raw=${rawW}x${rawH} -> enc=${encW}x${encH} @ ${targetFps}fps, " +
                "bitrate=${bitrate / 1000}kbps (gaming=$gamingModeEnabled, peerMaxEdge=$peerMaxLongEdge)"
        )

        val candidateFormats = buildEncoderFormatCandidates(
            mimeType = mimeType,
            videoCodec = videoCodec,
            w = encW,
            h = encH,
            targetFps = targetFps,
            bitrate = bitrate,
            gamingModeEnabled = gamingModeEnabled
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
        videoCodec: VideoCodec,
        w: Int,
        h: Int,
        targetFps: Int,
        bitrate: Int,
        gamingModeEnabled: Boolean
    ): List<MediaFormat> {
        fun buildFormat(
            useCbr: Boolean,
            useExplicitProfile: Boolean,
            includeLevel: Boolean,
            includeLowLatencyHints: Boolean,
            includeFrameRateCap: Boolean
        ): MediaFormat = MediaFormat.createVideoFormat(mimeType, w, h).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, targetFps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, if (gamingModeEnabled) 3 else 5)
            if (includeFrameRateCap) {
                // Hard-cap GraphicBufferSource frame delivery to prevent 144Hz->60Hz bitrate explosion
                setFloat("max-fps-to-encoder", targetFps.toFloat())
                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000L)
            }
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
                if (videoCodec == VideoCodec.HEVC) {
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
                    if (includeLevel) {
                        val hevcLevel = if (targetFps > 60) {
                            MediaCodecInfo.CodecProfileLevel.HEVCMainTierLevel51
                        } else {
                            MediaCodecInfo.CodecProfileLevel.HEVCMainTierLevel41
                        }
                        setInteger(MediaFormat.KEY_LEVEL, hevcLevel)
                    }
                } else {
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileBaseline)
                    if (includeLevel) {
                        val avcLevel = if (targetFps > 60) {
                            MediaCodecInfo.CodecProfileLevel.AVCLevel51
                        } else {
                            MediaCodecInfo.CodecProfileLevel.AVCLevel42
                        }
                        setInteger(MediaFormat.KEY_LEVEL, avcLevel)
                    }
                }
            }
        }

        return listOf(
            buildFormat(useCbr = true, useExplicitProfile = true, includeLevel = true, includeLowLatencyHints = true, includeFrameRateCap = true),
            buildFormat(useCbr = true, useExplicitProfile = true, includeLevel = false, includeLowLatencyHints = true, includeFrameRateCap = true),
            buildFormat(useCbr = false, useExplicitProfile = true, includeLevel = false, includeLowLatencyHints = true, includeFrameRateCap = true),
            buildFormat(useCbr = true, useExplicitProfile = false, includeLevel = false, includeLowLatencyHints = true, includeFrameRateCap = true),
            buildFormat(useCbr = false, useExplicitProfile = false, includeLevel = false, includeLowLatencyHints = true, includeFrameRateCap = true),
            buildFormat(useCbr = false, useExplicitProfile = false, includeLevel = false, includeLowLatencyHints = false, includeFrameRateCap = false)
        )
    }

    internal fun computeMaxEncodeLongEdge(
        gamingModeEnabled: Boolean,
        peerMaxLongEdge: Int,
        targetFps: Int
    ): Int {
        return if (gamingModeEnabled) {
            if (peerMaxLongEdge > 1920 && targetFps <= 90) {
                minOf(2160, peerMaxLongEdge)
            } else {
                1920
            }
        } else {
            if (peerMaxLongEdge > 1280) {
                minOf(1920, peerMaxLongEdge)
            } else {
                1280
            }
        }
    }

    private fun computeAlignedEncodeSize(
        rawW: Int,
        rawH: Int,
        videoCaps: MediaCodecInfo.VideoCapabilities?,
        gamingModeEnabled: Boolean,
        peerMaxLongEdge: Int,
        targetFps: Int
    ): Pair<Int, Int> {
        val wAlign = videoCaps?.widthAlignment?.coerceAtLeast(2) ?: 16
        val hAlign = videoCaps?.heightAlignment?.coerceAtLeast(2) ?: 16

        val maxSide = computeMaxEncodeLongEdge(gamingModeEnabled, peerMaxLongEdge, targetFps).toDouble()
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

    private fun computeTargetBitrate(targetFps: Int, codec: VideoCodec, encW: Int, encH: Int): Int {
        val highRes = maxOf(encW, encH) >= 1600
        val baseBps = when {
            targetFps >= 140 -> 18_000_000
            targetFps >= 115 -> 14_000_000
            targetFps >= 85 -> if (highRes) 11_000_000 else 10_000_000
            else -> if (highRes) 9_000_000 else 6_000_000
        }
        val adjusted = if (codec == VideoCodec.HEVC) (baseBps * 3) / 4 else baseBps
        return adjusted.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
    }
}

/**
 * Foreground service notification builder enforcing visible screen-sharing disclosure & one-tap Stop.
 */
internal object HostNotificationHelper {
    const val CHANNEL_ID = "w2w_screen_sharing_channel"
    const val NOTIFICATION_ID = 47821

    fun ensureChannel(context: Context) {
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

    fun buildSharingNotification(
        context: Context,
        peerName: String,
        sasCode: String,
        stopAction: String
    ): Notification {
        val locCtx = LocaleHelper.localizedContext(context)
        ensureChannel(locCtx)
        val openAppIntent = PendingIntent.getActivity(
            context,
            100,
            Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val stopIntent = PendingIntent.getService(
            context,
            101,
            Intent(context, ScreenCaptureService::class.java).apply { action = stopAction },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        return NotificationCompat.Builder(context, CHANNEL_ID)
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
    }
}
