package com.w2w.app.protocol

/**
 * Video payload codec identifier, byte-identical across Windows, macOS, Linux, and Android.
 */
enum class VideoCodec(val code: Int, val wireName: String) {
    H264(W2wProtocol.CODEC_H264, "H264"),
    JPEG(W2wProtocol.CODEC_JPEG, "Jpeg"),
    RGBA(W2wProtocol.CODEC_RGBA, "Rgba"),
    HEVC(W2wProtocol.CODEC_HEVC, "Hevc"),
    AV1(W2wProtocol.CODEC_AV1, "Av1");

    companion object {
        fun fromCode(code: Int): VideoCodec? = entries.firstOrNull { it.code == code }

        fun fromWireName(raw: String): VideoCodec = when (raw.trim().lowercase()) {
            "h264", "avc" -> H264
            "jpeg", "jpg" -> JPEG
            "rgba" -> RGBA
            "hevc", "h265" -> HEVC
            "av1" -> AV1
            else -> H264
        }
    }
}

/**
 * Real-time audio payload codec identifier, byte-identical across Rust desktop and Android Kotlin.
 */
enum class AudioCodec(val code: Int, val wireName: String) {
    PCM16(1, "Pcm16"),
    ADPCM(2, "Adpcm"),
    OPUS(3, "Opus");

    companion object {
        fun fromCode(code: Int): AudioCodec? = entries.firstOrNull { it.code == code }

        fun fromWireName(raw: String): AudioCodec = when (raw.trim().lowercase()) {
            "pcm16", "pcm" -> PCM16
            "adpcm", "ima_adpcm", "ima-adpcm" -> ADPCM
            "opus" -> OPUS
            else -> ADPCM
        }
    }
}

/**
 * Fixed 24-byte big-endian video frame header (`"W2"`).
 * Uses zero-allocation bit-shift reads and writes on the hot media path.
 */
data class MediaFrameHeader(
    val codec: Int,
    val flags: Int,
    val width: Int,
    val height: Int,
    val seq: Long,
    val timestampMs: Long,
    val payloadLen: Int
) {
    val isKeyframe: Boolean get() = (flags and W2wProtocol.FLAG_KEYFRAME) != 0
    val rotationDeg: Int get() = W2wProtocol.rotationDegFromFlags(flags)
    val isGamingMode: Boolean get() = (flags and W2wProtocol.FRAME_FLAG_GAMING_MODE) != 0
    val isIntraRefresh: Boolean get() = (flags and W2wProtocol.FRAME_FLAG_INTRA_REFRESH) != 0
    val isHdr10Pq: Boolean get() = (flags and W2wProtocol.FRAME_FLAG_HDR10_PQ) != 0
    val isChroma444: Boolean get() = (flags and W2wProtocol.FRAME_FLAG_CHROMA_444) != 0
    val videoCodec: VideoCodec? get() = VideoCodec.fromCode(codec)

    fun encodeInto(out: ByteArray, offset: Int = 0, overridePayloadLen: Int = payloadLen) {
        require(out.size - offset >= W2wProtocol.MEDIA_HEADER_SIZE) {
            "Destination buffer requires ${W2wProtocol.MEDIA_HEADER_SIZE} bytes"
        }
        require(width in 0..0xFFFF) { "width out of u16 range: $width" }
        require(height in 0..0xFFFF) { "height out of u16 range: $height" }
        require(overridePayloadLen in 0..W2wProtocol.MAX_MEDIA_PAYLOAD_BYTES) {
            "payloadLen out of range: $overridePayloadLen"
        }
        out[offset] = W2wProtocol.MEDIA_MAGIC[0]
        out[offset + 1] = W2wProtocol.MEDIA_MAGIC[1]
        out[offset + 2] = codec.toByte()
        out[offset + 3] = flags.toByte()
        out[offset + 4] = ((width ushr 8) and 0xFF).toByte()
        out[offset + 5] = (width and 0xFF).toByte()
        out[offset + 6] = ((height ushr 8) and 0xFF).toByte()
        out[offset + 7] = (height and 0xFF).toByte()
        val seqInt = (seq and 0xFFFFFFFFL).toInt()
        out[offset + 8] = ((seqInt ushr 24) and 0xFF).toByte()
        out[offset + 9] = ((seqInt ushr 16) and 0xFF).toByte()
        out[offset + 10] = ((seqInt ushr 8) and 0xFF).toByte()
        out[offset + 11] = (seqInt and 0xFF).toByte()
        out[offset + 12] = ((timestampMs ushr 56) and 0xFFL).toByte()
        out[offset + 13] = ((timestampMs ushr 48) and 0xFFL).toByte()
        out[offset + 14] = ((timestampMs ushr 40) and 0xFFL).toByte()
        out[offset + 15] = ((timestampMs ushr 32) and 0xFFL).toByte()
        out[offset + 16] = ((timestampMs ushr 24) and 0xFFL).toByte()
        out[offset + 17] = ((timestampMs ushr 16) and 0xFFL).toByte()
        out[offset + 18] = ((timestampMs ushr 8) and 0xFFL).toByte()
        out[offset + 19] = (timestampMs and 0xFFL).toByte()
        out[offset + 20] = ((overridePayloadLen ushr 24) and 0xFF).toByte()
        out[offset + 21] = ((overridePayloadLen ushr 16) and 0xFF).toByte()
        out[offset + 22] = ((overridePayloadLen ushr 8) and 0xFF).toByte()
        out[offset + 23] = (overridePayloadLen and 0xFF).toByte()
    }

    fun encode(): ByteArray {
        val out = ByteArray(W2wProtocol.MEDIA_HEADER_SIZE)
        encodeInto(out, 0, payloadLen)
        return out
    }

    companion object {
        fun decode(bytes: ByteArray, offset: Int = 0): MediaFrameHeader {
            require(bytes.size - offset >= W2wProtocol.MEDIA_HEADER_SIZE) {
                "MediaFrameHeader requires ${W2wProtocol.MEDIA_HEADER_SIZE} bytes"
            }
            require(bytes[offset] == W2wProtocol.MEDIA_MAGIC[0] && bytes[offset + 1] == W2wProtocol.MEDIA_MAGIC[1]) {
                "Invalid media frame magic"
            }
            val codec = bytes[offset + 2].toInt() and 0xFF
            val flags = bytes[offset + 3].toInt() and 0xFF
            val width = ((bytes[offset + 4].toInt() and 0xFF) shl 8) or
                (bytes[offset + 5].toInt() and 0xFF)
            val height = ((bytes[offset + 6].toInt() and 0xFF) shl 8) or
                (bytes[offset + 7].toInt() and 0xFF)
            val seqInt = ((bytes[offset + 8].toInt() and 0xFF) shl 24) or
                ((bytes[offset + 9].toInt() and 0xFF) shl 16) or
                ((bytes[offset + 10].toInt() and 0xFF) shl 8) or
                (bytes[offset + 11].toInt() and 0xFF)
            val seq = seqInt.toLong() and 0xFFFFFFFFL
            val timestampMs = ((bytes[offset + 12].toLong() and 0xFFL) shl 56) or
                ((bytes[offset + 13].toLong() and 0xFFL) shl 48) or
                ((bytes[offset + 14].toLong() and 0xFFL) shl 40) or
                ((bytes[offset + 15].toLong() and 0xFFL) shl 32) or
                ((bytes[offset + 16].toLong() and 0xFFL) shl 24) or
                ((bytes[offset + 17].toLong() and 0xFFL) shl 16) or
                ((bytes[offset + 18].toLong() and 0xFFL) shl 8) or
                (bytes[offset + 19].toLong() and 0xFFL)
            val payloadLen = ((bytes[offset + 20].toInt() and 0xFF) shl 24) or
                ((bytes[offset + 21].toInt() and 0xFF) shl 16) or
                ((bytes[offset + 22].toInt() and 0xFF) shl 8) or
                (bytes[offset + 23].toInt() and 0xFF)
            require(payloadLen in 0..W2wProtocol.MAX_MEDIA_PAYLOAD_BYTES) {
                "Invalid media payload length: $payloadLen"
            }
            return MediaFrameHeader(
                codec = codec,
                flags = flags,
                width = width,
                height = height,
                seq = seq,
                timestampMs = timestampMs,
                payloadLen = payloadLen
            )
        }
    }
}

/**
 * Complete framed video packet (24-byte BE header + encoded payload).
 */
data class MediaFrame(
    val header: MediaFrameHeader,
    val payload: ByteArray
) {
    fun encode(): ByteArray {
        val headerBytes = header.copy(payloadLen = payload.size).encode()
        val out = ByteArray(W2wProtocol.MEDIA_HEADER_SIZE + payload.size)
        System.arraycopy(headerBytes, 0, out, 0, W2wProtocol.MEDIA_HEADER_SIZE)
        System.arraycopy(payload, 0, out, W2wProtocol.MEDIA_HEADER_SIZE, payload.size)
        return out
    }

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is MediaFrame) return false
        return header == other.header && payload.contentEquals(other.payload)
    }

    override fun hashCode(): Int = 31 * header.hashCode() + payload.contentHashCode()

    companion object {
        fun decode(bytes: ByteArray): MediaFrame {
            val header = MediaFrameHeader.decode(bytes, 0)
            require(bytes.size >= W2wProtocol.MEDIA_HEADER_SIZE + header.payloadLen) {
                "Truncated media frame payload"
            }
            val payload = bytes.copyOfRange(
                W2wProtocol.MEDIA_HEADER_SIZE,
                W2wProtocol.MEDIA_HEADER_SIZE + header.payloadLen
            )
            return MediaFrame(header, payload)
        }
    }
}

/**
 * Fixed 20-byte big-endian real-time audio frame header (`"WA"`).
 *
 * Layout (big-endian):
 * - `[0..2]`   `magic`: `"WA"` (`[0x57, 0x41]`)
 * - `[2]`      `codec`: `1=PCM16`, `2=ADPCM`, `3=OPUS`
 * - `[3]`      `channels`: `u8` (1 or 2)
 * - `[4..6]`   `sampleRateHz`: `u16` (e.g. 48000)
 * - `[6..8]`   `samplesPerChannel`: `u16` (e.g. 480 for 10ms @ 48kHz)
 * - `[8..12]`  `seq`: `u32`
 * - `[12..16]` `timestampMsLow`: `u32`
 * - `[16..20]` `payloadLen`: `u32`
 */
data class AudioFrameHeader(
    val codec: Int,
    val channels: Int,
    val sampleRateHz: Int,
    val samplesPerChannel: Int,
    val seq: Long,
    val timestampMsLow: Long,
    val payloadLen: Int
) {
    val audioCodec: AudioCodec? get() = AudioCodec.fromCode(codec)

    fun encodeInto(out: ByteArray, offset: Int = 0, overridePayloadLen: Int = payloadLen) {
        require(out.size - offset >= W2wProtocol.AUDIO_FRAME_HEADER_SIZE) {
            "Destination buffer requires ${W2wProtocol.AUDIO_FRAME_HEADER_SIZE} bytes"
        }
        require(channels in 1..2) { "channels must be 1 or 2: $channels" }
        require(sampleRateHz in 1..0xFFFF) { "sampleRateHz out of u16 range: $sampleRateHz" }
        require(samplesPerChannel in 1..0xFFFF) { "samplesPerChannel out of u16 range: $samplesPerChannel" }
        require(overridePayloadLen in 0..W2wProtocol.MAX_AUDIO_PAYLOAD_BYTES) {
            "audio payloadLen out of range: $overridePayloadLen"
        }
        out[offset] = W2wProtocol.AUDIO_FRAME_MAGIC[0]
        out[offset + 1] = W2wProtocol.AUDIO_FRAME_MAGIC[1]
        out[offset + 2] = (codec and 0xFF).toByte()
        out[offset + 3] = (channels and 0xFF).toByte()
        out[offset + 4] = ((sampleRateHz ushr 8) and 0xFF).toByte()
        out[offset + 5] = (sampleRateHz and 0xFF).toByte()
        out[offset + 6] = ((samplesPerChannel ushr 8) and 0xFF).toByte()
        out[offset + 7] = (samplesPerChannel and 0xFF).toByte()
        val seqInt = (seq and 0xFFFFFFFFL).toInt()
        out[offset + 8] = ((seqInt ushr 24) and 0xFF).toByte()
        out[offset + 9] = ((seqInt ushr 16) and 0xFF).toByte()
        out[offset + 10] = ((seqInt ushr 8) and 0xFF).toByte()
        out[offset + 11] = (seqInt and 0xFF).toByte()
        val tsInt = (timestampMsLow and 0xFFFFFFFFL).toInt()
        out[offset + 12] = ((tsInt ushr 24) and 0xFF).toByte()
        out[offset + 13] = ((tsInt ushr 16) and 0xFF).toByte()
        out[offset + 14] = ((tsInt ushr 8) and 0xFF).toByte()
        out[offset + 15] = (tsInt and 0xFF).toByte()
        out[offset + 16] = ((overridePayloadLen ushr 24) and 0xFF).toByte()
        out[offset + 17] = ((overridePayloadLen ushr 16) and 0xFF).toByte()
        out[offset + 18] = ((overridePayloadLen ushr 8) and 0xFF).toByte()
        out[offset + 19] = (overridePayloadLen and 0xFF).toByte()
    }

    fun encode(): ByteArray {
        val out = ByteArray(W2wProtocol.AUDIO_FRAME_HEADER_SIZE)
        encodeInto(out, 0, payloadLen)
        return out
    }

    companion object {
        fun decode(bytes: ByteArray, offset: Int = 0): AudioFrameHeader {
            require(bytes.size - offset >= W2wProtocol.AUDIO_FRAME_HEADER_SIZE) {
                "AudioFrameHeader requires ${W2wProtocol.AUDIO_FRAME_HEADER_SIZE} bytes"
            }
            require(
                bytes[offset] == W2wProtocol.AUDIO_FRAME_MAGIC[0] &&
                    bytes[offset + 1] == W2wProtocol.AUDIO_FRAME_MAGIC[1]
            ) {
                "Invalid audio frame magic"
            }
            val codec = bytes[offset + 2].toInt() and 0xFF
            val channels = bytes[offset + 3].toInt() and 0xFF
            val sampleRateHz = ((bytes[offset + 4].toInt() and 0xFF) shl 8) or
                (bytes[offset + 5].toInt() and 0xFF)
            val samplesPerChannel = ((bytes[offset + 6].toInt() and 0xFF) shl 8) or
                (bytes[offset + 7].toInt() and 0xFF)
            val seqInt = ((bytes[offset + 8].toInt() and 0xFF) shl 24) or
                ((bytes[offset + 9].toInt() and 0xFF) shl 16) or
                ((bytes[offset + 10].toInt() and 0xFF) shl 8) or
                (bytes[offset + 11].toInt() and 0xFF)
            val tsInt = ((bytes[offset + 12].toInt() and 0xFF) shl 24) or
                ((bytes[offset + 13].toInt() and 0xFF) shl 16) or
                ((bytes[offset + 14].toInt() and 0xFF) shl 8) or
                (bytes[offset + 15].toInt() and 0xFF)
            val payloadLen = ((bytes[offset + 16].toInt() and 0xFF) shl 24) or
                ((bytes[offset + 17].toInt() and 0xFF) shl 16) or
                ((bytes[offset + 18].toInt() and 0xFF) shl 8) or
                (bytes[offset + 19].toInt() and 0xFF)
            require(channels in 1..2) { "Invalid audio channel count: $channels" }
            require(sampleRateHz > 0) { "Invalid audio sample rate: $sampleRateHz" }
            require(samplesPerChannel > 0) { "Invalid audio samplesPerChannel: $samplesPerChannel" }
            require(payloadLen in 0..W2wProtocol.MAX_AUDIO_PAYLOAD_BYTES) {
                "Invalid audio payload length: $payloadLen"
            }
            return AudioFrameHeader(
                codec = codec,
                channels = channels,
                sampleRateHz = sampleRateHz,
                samplesPerChannel = samplesPerChannel,
                seq = seqInt.toLong() and 0xFFFFFFFFL,
                timestampMsLow = tsInt.toLong() and 0xFFFFFFFFL,
                payloadLen = payloadLen
            )
        }
    }
}

/**
 * Complete framed audio packet (20-byte BE `"WA"` header + encoded audio payload).
 */
data class AudioFrame(
    val header: AudioFrameHeader,
    val payload: ByteArray
) {
    fun encode(): ByteArray {
        val len = header.payloadLen.coerceIn(0, payload.size)
        val out = ByteArray(W2wProtocol.AUDIO_FRAME_HEADER_SIZE + len)
        header.encodeInto(out, 0, overridePayloadLen = len)
        if (len > 0) {
            System.arraycopy(payload, 0, out, W2wProtocol.AUDIO_FRAME_HEADER_SIZE, len)
        }
        return out
    }

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is AudioFrame) return false
        return header == other.header && payload.contentEquals(other.payload)
    }

    override fun hashCode(): Int = 31 * header.hashCode() + payload.contentHashCode()

    companion object {
        fun decode(bytes: ByteArray, offset: Int = 0, totalLen: Int = bytes.size - offset): AudioFrame {
            val header = AudioFrameHeader.decode(bytes, offset)
            require(totalLen >= W2wProtocol.AUDIO_FRAME_HEADER_SIZE + header.payloadLen) {
                "Truncated audio frame payload"
            }
            val start = offset + W2wProtocol.AUDIO_FRAME_HEADER_SIZE
            val payload = bytes.copyOfRange(start, start + header.payloadLen)
            return AudioFrame(header, payload)
        }
    }
}
