package com.w2w.app.controller

import android.graphics.BitmapFactory
import android.graphics.Rect
import android.media.MediaCodec
import android.media.MediaFormat
import android.view.Surface
import com.w2w.app.protocol.W2wProtocol

/**
 * 主控端硬件解码直出渲染器。
 *
 * - CODEC_H264 (1): 使用 MediaCodec("video/avc") 硬解零拷贝直出到 SurfaceView 的 Surface；
 * - CODEC_JPEG (2): 兜底通过 BitmapFactory + Surface.lockCanvas() 绘制兼容桌面端 JPEG 快速帧。
 */
class VideoDecoderRenderer {
    private val lock = Any()

    @Volatile
    private var outputSurface: Surface? = null
    private var decoder: MediaCodec? = null
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private var hasReceivedKeyframe: Boolean = false

    fun attachSurface(surface: Surface?) {
        synchronized(lock) {
            if (outputSurface === surface) return
            releaseDecoderLocked()
            outputSurface = surface
            hasReceivedKeyframe = false
        }
    }

    fun renderFrame(frame: W2wProtocol.MediaFrame) {
        synchronized(lock) {
            val surface = outputSurface ?: return
            if (!surface.isValid) return

            when (frame.header.codec) {
                W2wProtocol.CODEC_H264 -> renderH264Locked(surface, frame)
                W2wProtocol.CODEC_JPEG -> renderJpegLocked(surface, frame.payload)
                else -> Unit
            }
        }
    }

    private fun renderH264Locked(surface: Surface, frame: W2wProtocol.MediaFrame) {
        val w = frame.header.width.coerceAtLeast(16)
        val h = frame.header.height.coerceAtLeast(16)

        if (decoder == null || configuredWidth != w || configuredHeight != h) {
            if (!frame.header.isKeyframe && !containsSpsNal(frame.payload)) {
                // 等待首个包含 SPS/PPS 的关键帧再初始化解码器，防止花屏或异常
                return
            }
            releaseDecoderLocked()
            val codec = runCatching {
                val c = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
                val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h)
                c.configure(fmt, surface, null, 0)
                c.start()
                c
            }.getOrNull() ?: return
            decoder = codec
            configuredWidth = w
            configuredHeight = h
            hasReceivedKeyframe = true
        }

        if (!hasReceivedKeyframe) {
            if (!frame.header.isKeyframe) return
            hasReceivedKeyframe = true
        }

        val codec = decoder ?: return
        runCatching {
            val inIndex = codec.dequeueInputBuffer(10_000L)
            if (inIndex >= 0) {
                val inBuf = codec.getInputBuffer(inIndex)
                if (inBuf != null) {
                    inBuf.clear()
                    inBuf.put(frame.payload)
                    val flags = if (frame.header.isKeyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                    codec.queueInputBuffer(
                        inIndex,
                        0,
                        frame.payload.size,
                        frame.header.timestampMs * 1000L,
                        flags
                    )
                }
            }
            val outInfo = MediaCodec.BufferInfo()
            var outIndex = codec.dequeueOutputBuffer(outInfo, 0L)
            while (outIndex >= 0) {
                codec.releaseOutputBuffer(outIndex, true)
                outIndex = codec.dequeueOutputBuffer(outInfo, 0L)
            }
        }.onFailure {
            releaseDecoderLocked()
        }
    }

    private fun renderJpegLocked(surface: Surface, payload: ByteArray) {
        releaseDecoderLocked()
        val bmp = BitmapFactory.decodeByteArray(payload, 0, payload.size) ?: return
        runCatching {
            val canvas = surface.lockCanvas(null)
            try {
                val dst = Rect(0, 0, canvas.width, canvas.height)
                canvas.drawBitmap(bmp, null, dst, null)
            } finally {
                surface.unlockCanvasAndPost(canvas)
            }
        }
        bmp.recycle()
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

    fun release() {
        synchronized(lock) {
            releaseDecoderLocked()
            outputSurface = null
        }
    }

    private fun releaseDecoderLocked() {
        runCatching { decoder?.stop() }
        runCatching { decoder?.release() }
        decoder = null
        configuredWidth = 0
        configuredHeight = 0
        hasReceivedKeyframe = false
    }
}
