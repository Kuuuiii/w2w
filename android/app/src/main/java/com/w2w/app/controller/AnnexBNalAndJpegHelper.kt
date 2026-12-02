package com.w2w.app.controller

import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Rect
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.view.Surface
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.ViewportTransform
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.W2wProtocol

/**
 * Pure helper functions for Annex-B H.264/HEVC sync/config NAL inspection,
 * AdaptivePlayback ceiling selection, and Canvas JPEG fallback rendering.
 */
internal object AnnexBNalAndJpegHelper {

    fun mimeTypeForCodec(codecType: Int): String? = when (codecType) {
        W2wProtocol.CODEC_H264 -> MediaFormat.MIMETYPE_VIDEO_AVC
        W2wProtocol.CODEC_HEVC -> MediaFormat.MIMETYPE_VIDEO_HEVC
        else -> null
    }

    fun selectAdaptiveMaxDimensions(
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

    /**
     * Scans Annex-B start codes only when waiting for initial decoder sync/config
     * (never invoked on steady-state P-frames).
     */
    fun containsSyncOrConfigNal(data: ByteArray, codecType: Int): Boolean {
        var i = 0
        val limit = data.size - 4
        while (i < limit) {
            if (data[i] == 0.toByte() && data[i + 1] == 0.toByte()) {
                val nalIndex = when {
                    data[i + 2] == 1.toByte() -> i + 3
                    data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte() -> i + 4
                    else -> -1
                }
                if (nalIndex in data.indices) {
                    val b = data[nalIndex].toInt() and 0xFF
                    if (codecType == W2wProtocol.CODEC_HEVC) {
                        val nalType = (b ushr 1) and 0x3F
                        // VPS(32), SPS(33), PPS(34), IDR_W_RADL(19), IDR_N_LP(20), CRA(21)
                        if (nalType == 32 || nalType == 33 || nalType == 34 ||
                            nalType == 19 || nalType == 20 || nalType == 21
                        ) {
                            return true
                        }
                    } else {
                        val nalType = b and 0x1F
                        // SPS(7), IDR(5)
                        if (nalType == 7 || nalType == 5) return true
                    }
                    i = nalIndex + 1
                    continue
                }
            }
            i++
        }
        return false
    }

    /**
     * Decodes a JPEG fallback frame and draws it onto [surface] respecting [displayMode].
     * Returns `(width, height)` of the decoded bitmap or `null` on failure.
     */
    fun renderJpegToSurface(
        frame: MediaFrame,
        surface: Surface,
        displayMode: DisplayMode
    ): Pair<Int, Int>? {
        val bmp = BitmapFactory.decodeByteArray(frame.payload, 0, frame.payload.size) ?: return null
        return try {
            val w = bmp.width
            val h = bmp.height
            runCatching {
                val canvas = surface.lockCanvas(null)
                try {
                    val rects = ViewportTransform.computeJpegRects(
                        canvasWidth = canvas.width,
                        canvasHeight = canvas.height,
                        bitmapWidth = w,
                        bitmapHeight = h,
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
            w to h
        } finally {
            if (!bmp.isRecycled) bmp.recycle()
        }
    }
}
