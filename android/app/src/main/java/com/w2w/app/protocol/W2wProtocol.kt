package com.w2w.app.protocol

import android.os.Build
import com.w2w.app.media.HardwareCodecCatalog
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom

enum class DiagnosticSeverity {
    INFO,
    WARNING,
    ERROR
}

data class DiagnosticTriplet(
    val localNet: String,
    val remoteNet: String,
    val failureReason: String,
    val suggestedAction: String,
    val severity: DiagnosticSeverity = DiagnosticSeverity.ERROR
)

/**
 * Cross-platform (Windows / macOS / Linux / Android) protocol constants, capability bitmasks,
 * SAS-4 verification code derivation, and façade delegates matching `crates/w2w-proto` byte-for-byte.
 */
object W2wProtocol {
    const val PROTOCOL_VERSION: Int = 1
    const val UDP_DISCOVERY_PORT: Int = 47820
    const val LAN_MULTICAST_ADDR_V4: String = "239.255.47.82"
    const val DEFAULT_SIGNAL_PORT: Int = 47821
    const val OFFLINE_CODE_PREFIX: String = "w2w1:"

    val MEDIA_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), '2'.code.toByte())
    val MEDIA_CHUNK_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), 'C'.code.toByte())
    val CONTROL_STREAM_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), 'K'.code.toByte())
    val AUDIO_FRAME_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), 'A'.code.toByte())
    val DIRECT_AEAD_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), 'E'.code.toByte())

    const val MEDIA_HEADER_SIZE: Int = 24
    const val MEDIA_CHUNK_HEADER_SIZE: Int = 12
    const val AUDIO_FRAME_HEADER_SIZE: Int = 20
    const val MAX_MEDIA_PAYLOAD_BYTES: Int = 32 * 1024 * 1024
    const val MAX_AUDIO_PAYLOAD_BYTES: Int = 64 * 1024
    const val MAX_CONTROL_PAYLOAD_BYTES: Int = 256 * 1024
    const val MAX_INFLATED_SIGNAL_BYTES: Int = 256 * 1024

    const val CODEC_H264: Int = 1
    const val CODEC_JPEG: Int = 2
    const val CODEC_RGBA: Int = 3
    const val CODEC_HEVC: Int = 4
    const val CODEC_AV1: Int = 5

    // Codec bitmask used in DisplayCapabilities.encCodecs / decCodecs (aligned with Rust w2w-proto)
    const val CODEC_BIT_H264: Int = 1 shl 0
    const val CODEC_BIT_HEVC: Int = 1 shl 1
    const val CODEC_BIT_AV1: Int = 1 shl 2
    const val CODEC_BIT_H264_444: Int = 1 shl 3
    const val CODEC_BIT_HEVC_444: Int = 1 shl 4

    const val FLAG_KEYFRAME: Int = 0x01
    const val FLAG_ROTATION_SHIFT: Int = 1
    const val FLAG_ROTATION_MASK: Int = 0x06
    const val FRAME_FLAG_GAMING_MODE: Int = 0x08
    const val FRAME_FLAG_INTRA_REFRESH: Int = 0x10
    const val FRAME_FLAG_HDR10_PQ: Int = 0x20
    const val FRAME_FLAG_CHROMA_444: Int = 0x40

    // Capability bitmask aligned byte-for-byte with crates/w2w-proto/src/control.rs
    // NOTE: Bit 31 (0x8000_0000) is PERMANENTLY BANNED so signed 32-bit JSON parsers never overflow.
    const val CAP_VALID_MASK: Int = 0x7FFF_FFFF
    const val CAP_KEYFRAME_REQUEST: Int = 1 shl 0
    const val CAP_DISPLAY_INFO: Int = 1 shl 1
    const val CAP_LOW_LATENCY: Int = 1 shl 2
    const val CAP_UDP_MEDIA: Int = 1 shl 3
    const val CAP_BINARY_INPUT: Int = 1 shl 4
    const val CAP_FEC: Int = 1 shl 5
    const val CAP_GAMING_240HZ: Int = 1 shl 6
    const val CAP_CODEC_HEVC: Int = 1 shl 7
    const val CAP_INTRA_REFRESH: Int = 1 shl 8
    const val CAP_HDR10: Int = 1 shl 9
    const val CAP_AUDIO: Int = 1 shl 10
    const val CAP_CODEC_AV1: Int = 1 shl 11
    const val CAP_CHROMA_444: Int = 1 shl 12
    const val CAP_FEC_RS: Int = 1 shl 13
    const val CAP_AUDIO_OPUS: Int = 1 shl 14
    const val CAP_BIDIR_MIC: Int = 1 shl 15
    const val CAP_GAMEPAD: Int = 1 shl 16
    const val CAP_GAMEPAD_RUMBLE: Int = 1 shl 17
    const val CAP_MULTI_MONITOR: Int = 1 shl 18
    const val CAP_TCP_AEAD: Int = 1 shl 19
    const val CAP_STAGE_TELEMETRY: Int = 1 shl 20
    const val CAP_COLOR_METADATA: Int = 1 shl 21
    const val CAP_SUBFRAME_SLICE: Int = 1 shl 22

    // Legacy static constant preserved for v1.3.x test compatibility; runtime sessions call localCapabilities().
    const val LOCAL_CAPABILITIES: Int =
        CAP_KEYFRAME_REQUEST or
            CAP_DISPLAY_INFO or
            CAP_LOW_LATENCY or
            CAP_UDP_MEDIA or
            CAP_BINARY_INPUT or
            CAP_FEC or
            CAP_GAMING_240HZ or
            CAP_CODEC_HEVC or
            CAP_AUDIO

    /**
     * Dynamically probes actual device hardware codec & ABI capabilities for v1.4.0 negotiation.
     * Never advertises CAP_HDR10, CAP_INTRA_REFRESH, CAP_SUBFRAME_SLICE, or bit 31.
     */
    fun localCapabilities(): Int {
        val hevcSupported = runCatching {
            HardwareCodecCatalog.isHardwareHevcDecodeSupported() ||
                HardwareCodecCatalog.isHardwareHevcEncodeSupported()
        }.getOrDefault(false)
        val is64Bit = runCatching {
            Build.SUPPORTED_64_BIT_ABIS?.isNotEmpty() == true
        }.getOrDefault(false)
        return computeLocalCapabilities(hevcSupported = hevcSupported, is64BitAbi = is64Bit)
    }

    internal fun computeLocalCapabilities(
        hevcSupported: Boolean,
        is64BitAbi: Boolean
    ): Int {
        var caps = CAP_KEYFRAME_REQUEST or
            CAP_DISPLAY_INFO or
            CAP_LOW_LATENCY or
            CAP_UDP_MEDIA or
            CAP_BINARY_INPUT or
            CAP_FEC or
            CAP_GAMING_240HZ or
            CAP_AUDIO or
            CAP_TCP_AEAD or
            CAP_STAGE_TELEMETRY or
            CAP_COLOR_METADATA
        if (hevcSupported) {
            caps = caps or CAP_CODEC_HEVC
        }
        if (is64BitAbi) {
            caps = caps or CAP_FEC_RS
        }
        return caps and CAP_VALID_MASK
    }

    const val PLATFORM_ANDROID: String = "android"
    const val PLATFORM_IOS: String = "ios"
    const val PLATFORM_WINDOWS: String = "windows"
    const val PLATFORM_LINUX: String = "linux"
    const val PLATFORM_MACOS: String = "macos"

    // Keyboard modifier mask aligned with crates/w2w-proto/src/control.rs
    const val MOD_SHIFT: Int = 0x01
    const val MOD_CTRL: Int = 0x02
    const val MOD_ALT: Int = 0x04
    const val MOD_META: Int = 0x08

    // Mouse button codes aligned with crates/w2w-proto/src/control.rs
    const val BUTTON_LEFT: Int = 0
    const val BUTTON_RIGHT: Int = 1
    const val BUTTON_MIDDLE: Int = 2

    private val secureRandom = SecureRandom()

    fun rotationDegFromFlags(flags: Int): Int = ((flags shr FLAG_ROTATION_SHIFT) and 0x03) * 90

    fun flagsWithRotation(
        keyframe: Boolean,
        rotationDeg: Int,
        gamingMode: Boolean = false
    ): Int {
        val rotCode = (((rotationDeg % 360) + 360) % 360) / 90
        return (if (keyframe) FLAG_KEYFRAME else 0) or
            ((rotCode and 0x03) shl FLAG_ROTATION_SHIFT) or
            (if (gamingMode) FRAME_FLAG_GAMING_MODE else 0)
    }

    fun randomHex(byteCount: Int): String {
        val bytes = ByteArray(byteCount)
        secureRandom.nextBytes(bytes)
        return bytes.joinToString("") { "%02x".format(it) }
    }

    /**
     * Order-independent 4-digit SAS verification code matching `crates/w2w-proto::compute_sas_code`:
     * `SHA-256("w2w-sas-v1:" + min(a, b) + ":" + max(a, b))[0..4] BE u32 % 10_000`.
     */
    fun computeSasCode(nonceA: String, nonceB: String): String {
        W2wNative.computeSasOrNull(nonceA, nonceB)?.let { return it }
        val (first, second) = if (nonceA <= nonceB) nonceA to nonceB else nonceB to nonceA
        val md = MessageDigest.getInstance("SHA-256")
        md.update("w2w-sas-v1:".toByteArray(StandardCharsets.UTF_8))
        md.update(first.toByteArray(StandardCharsets.UTF_8))
        md.update(":".toByteArray(StandardCharsets.UTF_8))
        md.update(second.toByteArray(StandardCharsets.UTF_8))
        val digest = md.digest()
        val value = ((digest[0].toInt() and 0xFF) shl 24) or
            ((digest[1].toInt() and 0xFF) shl 16) or
            ((digest[2].toInt() and 0xFF) shl 8) or
            (digest[3].toInt() and 0xFF)
        val positive = value.toLong() and 0xFFFFFFFFL
        return "%04d".format(positive % 10_000L)
    }

    fun deriveSas4(vararg parts: String): String {
        return when (parts.size) {
            0 -> randomSas4()
            1 -> computeSasCode(parts[0], "")
            2 -> computeSasCode(parts[0], parts[1])
            else -> computeSasCode(parts.first(), parts.drop(1).joinToString("|"))
        }
    }

    fun randomSas4(): String = "%04d".format(secureRandom.nextInt(10_000))

    // Façade delegates for offline signal codec
    fun encodeOfflineCode(signal: CompactSignal): String = OfflineSignalCodec.encodeOfflineCode(signal)

    fun decodeOfflineCode(code: String): CompactSignal = OfflineSignalCodec.decodeOfflineCode(code)
}
