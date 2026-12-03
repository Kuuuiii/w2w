package com.w2w.app.network

import java.security.KeyPair
import java.security.interfaces.ECPublicKey
import kotlin.math.ceil

/**
 * Encrypted direct UDP Gaming Mode media (`W2U`) & binary input (`W2I`) wire protocol constants,
 * packet structures, and zero-allocation big-endian serializers.
 *
 * Wire-compatible byte-for-byte with Rust `w2w-proto::gaming`.
 */
object GamingUdpProtocol {
    val MAGIC_MEDIA: ByteArray = byteArrayOf('W'.code.toByte(), '2'.code.toByte(), 'U'.code.toByte())
    val MAGIC_INPUT: ByteArray = byteArrayOf('W'.code.toByte(), '2'.code.toByte(), 'I'.code.toByte())

    const val ENVELOPE_HEADER_SIZE: Int = 12
    const val GCM_TAG_SIZE: Int = 16
    const val MAX_UDP_PACKET_BYTES: Int = 1200
    const val UDP_BUFFER_SIZE: Int = 1280
    const val MEDIA_DATA_HEADER_SIZE: Int = 26
    const val MAX_SHARD_PAYLOAD: Int = 1146 // 1200 - 12 - 16 - 26
    const val FEC_PARITY_HEADER_SIZE: Int = 14
    const val FEEDBACK_PLAINTEXT_SIZE: Int = 24
    const val PROBE_PLAINTEXT_SIZE: Int = 16
    const val INPUT_PLAINTEXT_SIZE: Int = 24
    const val MAX_AUDIO_UDP_PLAINTEXT: Int = MAX_UDP_PACKET_BYTES - ENVELOPE_HEADER_SIZE - GCM_TAG_SIZE // 1172

    // W2U packet types
    const val PKT_MEDIA_DATA: Byte = 0x01
    const val PKT_FEC_PARITY: Byte = 0x02
    const val PKT_NACK: Byte = 0x03
    const val PKT_FEEDBACK: Byte = 0x04
    const val PKT_PROBE_PING: Byte = 0x05
    const val PKT_PROBE_PONG: Byte = 0x06
    const val PKT_AUDIO_DATA: Byte = 0x07
    const val PACKET_AUDIO_DATA: Byte = PKT_AUDIO_DATA

    // W2I binary input packet types
    const val INPUT_MOUSE_REL: Byte = 0x01
    const val INPUT_MOUSE_ABS: Byte = 0x02
    const val INPUT_KEY_SCAN: Byte = 0x03
    const val INPUT_GAMEPAD_STATE: Byte = 0x04

    const val FEEDBACK_FLAG_REQUEST_IDR: Int = 0x0001
    const val UDP_NACK_MAX_MISSING: Int = 32

    data class EphemeralKeyPair(
        val keyPair: KeyPair,
        val pubkeySec1: ByteArray,
        val pubkeySec1B64: String
    )

    data class SessionKeys(
        val hostToCtrlKey: ByteArray,
        val hostToCtrlSalt: ByteArray,
        val ctrlToHostKey: ByteArray,
        val ctrlToHostSalt: ByteArray
    )

    // Thin delegates to GamingCrypto & HidInputMapper for clean API compatibility
    fun generateEphemeralKeyPair(): EphemeralKeyPair = GamingCrypto.generateEphemeralKeyPair()

    fun encodeUncompressedSec1(pub: ECPublicKey): ByteArray = GamingCrypto.encodeUncompressedSec1(pub)

    fun decodeUncompressedSec1(sec1: ByteArray, localPubForParams: ECPublicKey): ECPublicKey =
        GamingCrypto.decodeUncompressedSec1(sec1, localPubForParams)

    fun deriveSessionKeys(
        localKeyPair: EphemeralKeyPair,
        peerPubkeySec1B64: String,
        sasCode: String,
        isHost: Boolean
    ): SessionKeys = GamingCrypto.deriveSessionKeys(localKeyPair, peerPubkeySec1B64, sasCode, isHost)

    fun deriveKeysFromSharedSecret(
        sharedSecret32: ByteArray,
        sasCode: String,
        hostPub65: ByteArray,
        ctrlPub65: ByteArray
    ): SessionKeys = GamingCrypto.deriveKeysFromSharedSecret(sharedSecret32, sasCode, hostPub65, ctrlPub65)

    fun androidKeyToHidUsage(keyCode: Int, scanCode: Int = 0): Int =
        HidInputMapper.androidKeyToHidUsage(keyCode, scanCode)

    // ---- Big-endian primitive helpers (zero allocation) ----

    fun putU16(buf: ByteArray, off: Int, v: Int) {
        buf[off] = ((v ushr 8) and 0xFF).toByte()
        buf[off + 1] = (v and 0xFF).toByte()
    }

    fun getU16(buf: ByteArray, off: Int): Int =
        ((buf[off].toInt() and 0xFF) shl 8) or (buf[off + 1].toInt() and 0xFF)

    fun getI16(buf: ByteArray, off: Int): Short = getU16(buf, off).toShort()

    fun putU32(buf: ByteArray, off: Int, v: Int) {
        buf[off] = ((v ushr 24) and 0xFF).toByte()
        buf[off + 1] = ((v ushr 16) and 0xFF).toByte()
        buf[off + 2] = ((v ushr 8) and 0xFF).toByte()
        buf[off + 3] = (v and 0xFF).toByte()
    }

    fun getU32Int(buf: ByteArray, off: Int): Int =
        ((buf[off].toInt() and 0xFF) shl 24) or
            ((buf[off + 1].toInt() and 0xFF) shl 16) or
            ((buf[off + 2].toInt() and 0xFF) shl 8) or
            (buf[off + 3].toInt() and 0xFF)

    fun getU32Long(buf: ByteArray, off: Int): Long = getU32Int(buf, off).toLong() and 0xFFFFFFFFL

    fun putU64(buf: ByteArray, off: Int, v: Long) {
        buf[off] = ((v ushr 56) and 0xFFL).toByte()
        buf[off + 1] = ((v ushr 48) and 0xFFL).toByte()
        buf[off + 2] = ((v ushr 40) and 0xFFL).toByte()
        buf[off + 3] = ((v ushr 32) and 0xFFL).toByte()
        buf[off + 4] = ((v ushr 24) and 0xFFL).toByte()
        buf[off + 5] = ((v ushr 16) and 0xFFL).toByte()
        buf[off + 6] = ((v ushr 8) and 0xFFL).toByte()
        buf[off + 7] = (v and 0xFFL).toByte()
    }

    fun getU64(buf: ByteArray, off: Int): Long =
        ((buf[off].toLong() and 0xFFL) shl 56) or
            ((buf[off + 1].toLong() and 0xFFL) shl 48) or
            ((buf[off + 2].toLong() and 0xFFL) shl 40) or
            ((buf[off + 3].toLong() and 0xFFL) shl 32) or
            ((buf[off + 4].toLong() and 0xFFL) shl 24) or
            ((buf[off + 5].toLong() and 0xFFL) shl 16) or
            ((buf[off + 6].toLong() and 0xFFL) shl 8) or
            (buf[off + 7].toLong() and 0xFFL)

    // ---- Plaintext encoders / decoders ----

    fun encodeMediaDataHeader(
        out: ByteArray,
        frameSeq: Long,
        shardIdx: Int,
        dataShards: Int,
        parityShards: Int,
        codec: Int,
        flags: Int,
        width: Int,
        height: Int,
        timestampUs: Long,
        shardLen: Int
    ) {
        putU32(out, 0, frameSeq.toInt())
        putU16(out, 4, shardIdx)
        putU16(out, 6, dataShards)
        putU16(out, 8, parityShards)
        out[10] = (codec and 0xFF).toByte()
        out[11] = (flags and 0xFF).toByte()
        putU16(out, 12, width)
        putU16(out, 14, height)
        putU64(out, 16, timestampUs)
        putU16(out, 24, shardLen)
    }

    fun encodeFecParityHeader(
        out: ByteArray,
        frameSeq: Long,
        parityIdx: Int,
        dataShards: Int,
        parityShards: Int,
        parityLen: Int,
        lastShardLen: Int
    ) {
        putU32(out, 0, frameSeq.toInt())
        putU16(out, 4, parityIdx)
        putU16(out, 6, dataShards)
        putU16(out, 8, parityShards)
        putU16(out, 10, parityLen)
        putU16(out, 12, lastShardLen)
    }

    fun encodeNack(out: ByteArray, frameSeq: Long, missingIndices: IntArray, count: Int): Int {
        val capped = count.coerceAtMost(UDP_NACK_MAX_MISSING)
        putU32(out, 0, frameSeq.toInt())
        putU16(out, 4, capped)
        for (i in 0 until capped) {
            putU16(out, 6 + i * 2, missingIndices[i])
        }
        return 6 + capped * 2
    }

    data class FeedbackPacket(
        val lastFrameSeq: Long,
        val echoedTsUs: Long,
        val recvDeltaUs: Int,
        val lossPermille: Int,
        val recvBitrateKbps: Long,
        val flags: Int
    ) {
        val requestsIdr: Boolean get() = (flags and FEEDBACK_FLAG_REQUEST_IDR) != 0
    }

    fun encodeFeedback(out: ByteArray, fb: FeedbackPacket): Int {
        putU32(out, 0, fb.lastFrameSeq.toInt())
        putU64(out, 4, fb.echoedTsUs)
        putU32(out, 12, fb.recvDeltaUs)
        putU16(out, 16, fb.lossPermille.coerceIn(0, 1000))
        putU32(out, 18, fb.recvBitrateKbps.toInt())
        putU16(out, 22, fb.flags and 0xFFFF)
        return FEEDBACK_PLAINTEXT_SIZE
    }

    fun decodeFeedback(buf: ByteArray, len: Int): FeedbackPacket? {
        if (len < FEEDBACK_PLAINTEXT_SIZE) return null
        return FeedbackPacket(
            lastFrameSeq = getU32Long(buf, 0),
            echoedTsUs = getU64(buf, 4),
            recvDeltaUs = getU32Int(buf, 12),
            lossPermille = getU16(buf, 16),
            recvBitrateKbps = getU32Long(buf, 18),
            flags = getU16(buf, 22)
        )
    }

    fun encodeProbe(out: ByteArray, nonce: Long, timestampUs: Long): Int {
        putU64(out, 0, nonce)
        putU64(out, 8, timestampUs)
        return PROBE_PLAINTEXT_SIZE
    }

    // ---- W2I Binary Gaming Input (fixed 24B BE, exact match to Rust `GamingInputPacket`) ----

    sealed class BinaryInputEvent {
        data class MouseRel(
            val inputSeq: Long,
            val tsUsLow: Long,
            val dx: Int,
            val dy: Int,
            val buttonsMask: Int = 0,
            val changedMask: Int = 0,
            val wheelV: Short = 0,
            val wheelH: Short = 0
        ) : BinaryInputEvent()

        data class MouseAbs(
            val inputSeq: Long,
            val tsUsLow: Long,
            val xU16: Int,
            val yU16: Int,
            val action: Int = 0,
            val button: Int = 0,
            val wheelV: Short = 0
        ) : BinaryInputEvent()

        data class KeyScan(
            val inputSeq: Long,
            val tsUsLow: Long,
            val hidUsage: Int,
            val pressed: Boolean,
            val modifiers: Int,
            val activeCount: Int = 0,
            val activeKeys: ByteArray = ByteArray(6)
        ) : BinaryInputEvent() {
            override fun equals(other: Any?): Boolean {
                if (this === other) return true
                if (other !is KeyScan) return false
                return inputSeq == other.inputSeq &&
                    tsUsLow == other.tsUsLow &&
                    hidUsage == other.hidUsage &&
                    pressed == other.pressed &&
                    modifiers == other.modifiers &&
                    activeCount == other.activeCount &&
                    activeKeys.contentEquals(other.activeKeys)
            }

            override fun hashCode(): Int {
                var r = inputSeq.hashCode()
                r = 31 * r + tsUsLow.hashCode()
                r = 31 * r + hidUsage
                r = 31 * r + pressed.hashCode()
                r = 31 * r + modifiers
                r = 31 * r + activeCount
                r = 31 * r + activeKeys.contentHashCode()
                return r
            }
        }

        data class GamepadState(
            val inputSeq: Long,
            val tsUsLow: Long,
            val buttons: Int,
            val lt: Int,
            val rt: Int,
            val lx: Short,
            val ly: Short,
            val rx: Short,
            val ry: Short
        ) : BinaryInputEvent()
    }

    // Zero-allocation primitive input encoders
    fun encodeMouseRelInto(
        out: ByteArray,
        inputSeq: Long,
        tsUsLow: Long,
        dx: Int,
        dy: Int,
        buttonsMask: Int,
        changedMask: Int,
        wheelV: Short,
        wheelH: Short
    ): Byte {
        putU32(out, 0, inputSeq.toInt())
        putU32(out, 4, tsUsLow.toInt())
        putU32(out, 8, dx)
        putU32(out, 12, dy)
        out[16] = (buttonsMask and 0xFF).toByte()
        out[17] = (changedMask and 0xFF).toByte()
        putU16(out, 18, wheelV.toInt())
        putU16(out, 20, wheelH.toInt())
        out[22] = 0
        out[23] = 0
        return INPUT_MOUSE_REL
    }

    fun encodeMouseAbsInto(
        out: ByteArray,
        inputSeq: Long,
        tsUsLow: Long,
        xU16: Int,
        yU16: Int,
        action: Int,
        button: Int,
        wheelV: Short
    ): Byte {
        putU32(out, 0, inputSeq.toInt())
        putU32(out, 4, tsUsLow.toInt())
        putU16(out, 8, xU16.coerceIn(0, 0xFFFF))
        putU16(out, 10, yU16.coerceIn(0, 0xFFFF))
        out[12] = (action and 0xFF).toByte()
        out[13] = (button and 0xFF).toByte()
        putU16(out, 14, wheelV.toInt())
        for (i in 16 until INPUT_PLAINTEXT_SIZE) out[i] = 0
        return INPUT_MOUSE_ABS
    }

    fun encodeKeyScanInto(
        out: ByteArray,
        inputSeq: Long,
        tsUsLow: Long,
        hidUsage: Int,
        pressed: Boolean,
        modifiers: Int,
        activeCount: Int,
        activeKeys: ByteArray
    ): Byte {
        putU32(out, 0, inputSeq.toInt())
        putU32(out, 4, tsUsLow.toInt())
        out[8] = (hidUsage and 0xFF).toByte()
        out[9] = if (pressed) 1 else 0
        out[10] = (modifiers and 0xFF).toByte()
        out[11] = activeCount.coerceIn(0, 6).toByte()
        val n = minOf(6, activeKeys.size)
        System.arraycopy(activeKeys, 0, out, 12, n)
        for (i in (12 + n) until INPUT_PLAINTEXT_SIZE) out[i] = 0
        return INPUT_KEY_SCAN
    }

    fun encodeBinaryInput(out: ByteArray, event: BinaryInputEvent): Byte {
        return when (event) {
            is BinaryInputEvent.MouseRel -> encodeMouseRelInto(
                out, event.inputSeq, event.tsUsLow, event.dx, event.dy,
                event.buttonsMask, event.changedMask, event.wheelV, event.wheelH
            )

            is BinaryInputEvent.MouseAbs -> encodeMouseAbsInto(
                out, event.inputSeq, event.tsUsLow, event.xU16, event.yU16,
                event.action, event.button, event.wheelV
            )

            is BinaryInputEvent.KeyScan -> encodeKeyScanInto(
                out, event.inputSeq, event.tsUsLow, event.hidUsage, event.pressed,
                event.modifiers, event.activeCount, event.activeKeys
            )

            is BinaryInputEvent.GamepadState -> {
                for (i in 0 until INPUT_PLAINTEXT_SIZE) out[i] = 0
                putU32(out, 0, event.inputSeq.toInt())
                putU32(out, 4, event.tsUsLow.toInt())
                putU16(out, 8, event.buttons.coerceIn(0, 0xFFFF))
                out[10] = (event.lt and 0xFF).toByte()
                out[11] = (event.rt and 0xFF).toByte()
                putU16(out, 12, event.lx.toInt())
                putU16(out, 14, event.ly.toInt())
                putU16(out, 16, event.rx.toInt())
                putU16(out, 18, event.ry.toInt())
                INPUT_GAMEPAD_STATE
            }
        }
    }

    fun decodeBinaryInput(packetType: Byte, buf: ByteArray, len: Int): BinaryInputEvent? {
        if (len < INPUT_PLAINTEXT_SIZE) return null
        val inputSeq = getU32Long(buf, 0)
        val tsUsLow = getU32Long(buf, 4)
        return when (packetType) {
            INPUT_MOUSE_REL -> BinaryInputEvent.MouseRel(
                inputSeq = inputSeq,
                tsUsLow = tsUsLow,
                dx = getU32Int(buf, 8),
                dy = getU32Int(buf, 12),
                buttonsMask = buf[16].toInt() and 0xFF,
                changedMask = buf[17].toInt() and 0xFF,
                wheelV = getI16(buf, 18),
                wheelH = getI16(buf, 20)
            )

            INPUT_MOUSE_ABS -> BinaryInputEvent.MouseAbs(
                inputSeq = inputSeq,
                tsUsLow = tsUsLow,
                xU16 = getU16(buf, 8),
                yU16 = getU16(buf, 10),
                action = buf[12].toInt() and 0xFF,
                button = buf[13].toInt() and 0xFF,
                wheelV = getI16(buf, 14)
            )

            INPUT_KEY_SCAN -> {
                val activeCount = buf[11].toInt() and 0xFF
                if (activeCount > 6) return null
                BinaryInputEvent.KeyScan(
                    inputSeq = inputSeq,
                    tsUsLow = tsUsLow,
                    hidUsage = buf[8].toInt() and 0xFF,
                    pressed = buf[9] != 0.toByte(),
                    modifiers = buf[10].toInt() and 0xFF,
                    activeCount = activeCount,
                    activeKeys = buf.copyOfRange(12, 18)
                )
            }

            INPUT_GAMEPAD_STATE -> BinaryInputEvent.GamepadState(
                inputSeq = inputSeq,
                tsUsLow = tsUsLow,
                buttons = getU16(buf, 8),
                lt = buf[10].toInt() and 0xFF,
                rt = buf[11].toInt() and 0xFF,
                lx = getI16(buf, 12),
                ly = getI16(buf, 14),
                rx = getI16(buf, 16),
                ry = getI16(buf, 18)
            )

            else -> null
        }
    }

    fun computeParityCount(dataShards: Int, isKeyframe: Boolean, lossPermille: Int, fecEnabled: Boolean): Int {
        if (!fecEnabled || dataShards <= 0) return 0
        if (!isKeyframe && lossPermille <= 0) return 0
        val ratio = when {
            isKeyframe && lossPermille <= 0 -> 0.10
            isKeyframe && lossPermille < 20 -> 0.15
            isKeyframe -> 0.25
            lossPermille >= 30 -> 0.25
            lossPermille >= 10 -> 0.15
            else -> 0.10
        }
        val raw = ceil(dataShards * ratio).toInt().coerceAtLeast(1)
        return raw.coerceAtMost(minOf(dataShards, 32))
    }
}
