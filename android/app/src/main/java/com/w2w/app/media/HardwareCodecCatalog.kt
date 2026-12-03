package com.w2w.app.media

import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build

/**
 * Shared hardware H.264 / HEVC encoder and decoder discovery catalog.
 * Lives in `com.w2w.app.media` so `host` and `controller` remain acyclic.
 */
object HardwareCodecCatalog {

    fun isHardwareHevcDecodeSupported(): Boolean =
        findHardwareDecoderName(MediaFormat.MIMETYPE_VIDEO_HEVC) != null

    fun isHardwareHevcEncodeSupported(): Boolean =
        findHardwareEncoderName(MediaFormat.MIMETYPE_VIDEO_HEVC) != null

    /**
     * On Android 10 (API 29) and below with HiSilicon (`OMX.hisi.video.decoder.hevc`) hardware HEVC
     * decoders, prefer H.264 in non-Gaming mode to avoid internal DPB reorder buffering latency.
     */
    fun shouldPreferH264OnLegacyHisilicon(): Boolean =
        shouldPreferH264ForDecoder(
            sdkInt = Build.VERSION.SDK_INT,
            hevcDecoderName = findHardwareDecoderName(MediaFormat.MIMETYPE_VIDEO_HEVC)
        )

    internal fun shouldPreferH264ForDecoder(sdkInt: Int, hevcDecoderName: String?): Boolean =
        sdkInt < Build.VERSION_CODES.R && (hevcDecoderName?.lowercase()?.contains("hisi") == true)

    fun findHardwareDecoderName(mimeType: String): String? = runCatching {
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        list.codecInfos.firstOrNull { info ->
            !info.isEncoder &&
                info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) } &&
                isHardwareCodecInfo(info)
        }?.name
    }.getOrNull()

    fun findHardwareEncoderName(mimeType: String): String? = runCatching {
        val list = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        list.codecInfos.firstOrNull { info ->
            info.isEncoder &&
                info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) } &&
                isHardwareCodecInfo(info)
        }?.name
    }.getOrNull()

    private fun isHardwareCodecInfo(info: MediaCodecInfo): Boolean {
        val name = info.name.lowercase()
        if (name.startsWith("c2.android.") ||
            name.startsWith("omx.google.") ||
            name.startsWith("c2.google.") ||
            name.contains(".sw.") ||
            name.contains("ffmpeg")
        ) {
            return false
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            if (info.isSoftwareOnly) return false
            return info.isHardwareAccelerated
        }
        return true
    }
}
