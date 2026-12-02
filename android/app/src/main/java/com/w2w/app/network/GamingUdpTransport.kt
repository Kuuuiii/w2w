package com.w2w.app.network

import android.view.KeyEvent
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.math.BigInteger
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.SocketTimeoutException
import java.nio.charset.StandardCharsets
import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.SecureRandom
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPublicKeySpec
import java.util.Base64
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlin.math.ceil

/**
 * Encrypted direct UDP Gaming Mode media (`W2U`) & binary input (`W2I`) transport.
 *
 * Wire-compatible with Rust `w2w-proto` / `w2w-core`:
 * - P-256 (`secp256r1`) ephemeral ECDH (65-byte uncompressed SEC1 pubkeys) + RFC 5869 HKDF-SHA256.
 * - Outer 12-byte unencrypted AAD header (`magic[3] || packet_type[1] || packet_seq[8 BE]`) +
 *   AES-128-GCM ciphertext + 16-byte tag (`nonce = salt[0..4] || packet_seq[0..8 BE]`).
 * - Striped XOR FEC with 4-slot pre-allocated zero-GC frame reassembly ring & 8-frame retransmit ring.
 * - 50 Hz Delay-Gradient congestion control feedback + 250 ms UDP reachability probe with TCP fallback.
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

    // W2U packet types
    const val PKT_MEDIA_DATA: Byte = 0x01
    const val PKT_FEC_PARITY: Byte = 0x02
    const val PKT_NACK: Byte = 0x03
    const val PKT_FEEDBACK: Byte = 0x04
    const val PKT_PROBE_PING: Byte = 0x05
    const val PKT_PROBE_PONG: Byte = 0x06

    // W2I binary input packet types
    const val INPUT_MOUSE_REL: Byte = 0x01
    const val INPUT_MOUSE_ABS: Byte = 0x02
    const val INPUT_KEY_SCAN: Byte = 0x03
    const val INPUT_GAMEPAD_STATE: Byte = 0x04

    const val FEEDBACK_FLAG_REQUEST_IDR: Int = 0x0001
    const val UDP_NACK_MAX_MISSING: Int = 32

    private const val SALT_PREFIX = "w2w-gaming-v1:"
    private const val INFO_PREFIX = "w2w-udp-keys-v1"
    private val secureRandom = SecureRandom()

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

    fun generateEphemeralKeyPair(): EphemeralKeyPair {
        val kpg = KeyPairGenerator.getInstance("EC")
        kpg.initialize(ECGenParameterSpec("secp256r1"), secureRandom)
        val kp = kpg.generateKeyPair()
        val pub = kp.public as ECPublicKey
        val sec1 = encodeUncompressedSec1(pub)
        val b64 = Base64.getEncoder().encodeToString(sec1)
        return EphemeralKeyPair(kp, sec1, b64)
    }

    fun encodeUncompressedSec1(pub: ECPublicKey): ByteArray {
        val w = pub.w
        val out = ByteArray(65)
        out[0] = 0x04
        writeUnsigned32(w.affineX, out, 1)
        writeUnsigned32(w.affineY, out, 33)
        return out
    }

    fun decodeUncompressedSec1(sec1: ByteArray, localPubForParams: ECPublicKey): ECPublicKey {
        require(sec1.size == 65 && sec1[0] == 0x04.toByte()) {
            "Expected 65-byte uncompressed SEC1 P-256 public key"
        }
        val x = BigInteger(1, sec1.copyOfRange(1, 33))
        val y = BigInteger(1, sec1.copyOfRange(33, 65))
        val point = ECPoint(x, y)
        val spec = ECPublicKeySpec(point, localPubForParams.params)
        return KeyFactory.getInstance("EC").generatePublic(spec) as ECPublicKey
    }

    fun deriveSessionKeys(
        localKeyPair: EphemeralKeyPair,
        peerPubkeySec1B64: String,
        sasCode: String,
        isHost: Boolean
    ): SessionKeys {
        val peerSec1 = Base64.getDecoder().decode(peerPubkeySec1B64.trim())
        val localPub = localKeyPair.keyPair.public as ECPublicKey
        val peerPub = decodeUncompressedSec1(peerSec1, localPub)

        val ka = KeyAgreement.getInstance("ECDH")
        ka.init(localKeyPair.keyPair.private)
        ka.doPhase(peerPub, true)
        val rawShared = ka.generateSecret()
        val shared32 = normalizeTo32Bytes(rawShared)

        val hostPub65 = if (isHost) localKeyPair.pubkeySec1 else peerSec1
        val ctrlPub65 = if (isHost) peerSec1 else localKeyPair.pubkeySec1

        return deriveKeysFromSharedSecret(
            sharedSecret32 = shared32,
            sasCode = sasCode,
            hostPub65 = hostPub65,
            ctrlPub65 = ctrlPub65
        )
    }

    fun deriveKeysFromSharedSecret(
        sharedSecret32: ByteArray,
        sasCode: String,
        hostPub65: ByteArray,
        ctrlPub65: ByteArray
    ): SessionKeys {
        require(sharedSecret32.size == 32) { "sharedSecret32 must be 32 bytes" }
        require(hostPub65.size == 65 && ctrlPub65.size == 65) { "SEC1 keys must be 65 bytes" }

        val salt = (SALT_PREFIX + sasCode).toByteArray(StandardCharsets.UTF_8)
        val infoPrefix = INFO_PREFIX.toByteArray(StandardCharsets.UTF_8)
        val info = ByteArray(infoPrefix.size + 65 + 65)
        System.arraycopy(infoPrefix, 0, info, 0, infoPrefix.size)
        System.arraycopy(hostPub65, 0, info, infoPrefix.size, 65)
        System.arraycopy(ctrlPub65, 0, info, infoPrefix.size + 65, 65)

        val prk = hmacSha256(salt, sharedSecret32)
        val t1Input = ByteArray(info.size + 1)
        System.arraycopy(info, 0, t1Input, 0, info.size)
        t1Input[info.size] = 0x01
        val t1 = hmacSha256(prk, t1Input)

        val t2Input = ByteArray(t1.size + info.size + 1)
        System.arraycopy(t1, 0, t2Input, 0, t1.size)
        System.arraycopy(info, 0, t2Input, t1.size, info.size)
        t2Input[t1.size + info.size] = 0x02
        val t2 = hmacSha256(prk, t2Input)

        val okm = ByteArray(40)
        System.arraycopy(t1, 0, okm, 0, 32)
        System.arraycopy(t2, 0, okm, 32, 8)

        return SessionKeys(
            hostToCtrlKey = okm.copyOfRange(0, 16),
            hostToCtrlSalt = okm.copyOfRange(16, 20),
            ctrlToHostKey = okm.copyOfRange(20, 36),
            ctrlToHostSalt = okm.copyOfRange(36, 40)
        )
    }

    private fun hmacSha256(key: ByteArray, data: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        return mac.doFinal(data)
    }

    private fun writeUnsigned32(value: BigInteger, out: ByteArray, offset: Int) {
        val raw = value.toByteArray()
        val srcStart = if (raw.size > 32 && raw[0] == 0.toByte()) raw.size - 32 else 0
        val copyLen = minOf(32, raw.size - srcStart)
        val dstStart = offset + (32 - copyLen)
        for (i in offset until dstStart) out[i] = 0
        System.arraycopy(raw, srcStart, out, dstStart, copyLen)
    }

    private fun normalizeTo32Bytes(raw: ByteArray): ByteArray {
        if (raw.size == 32) return raw
        val out = ByteArray(32)
        val srcStart = if (raw.size > 32) raw.size - 32 else 0
        val copyLen = minOf(32, raw.size - srcStart)
        System.arraycopy(raw, srcStart, out, 32 - copyLen, copyLen)
        return out
    }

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

    // ---- Plaintext encoders/decoders ----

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

    /**
     * Exact 24-byte big-endian layout matching Rust `w2w_proto::gaming::FeedbackPacket`:
     * - `[0..4]`   `last_frame_seq`: u32
     * - `[4..12]`  `echoed_ts_us`: u64
     * - `[12..16]` `recv_delta_us`: i32
     * - `[16..18]` `loss_permille`: u16 (0..=1000)
     * - `[18..22]` `recv_bitrate_kbps`: u32
     * - `[22..24]` `flags`: u16 (bit 0 = FEEDBACK_FLAG_REQUEST_IDR)
     */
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

    fun encodeBinaryInput(out: ByteArray, event: BinaryInputEvent): Byte {
        for (i in 0 until INPUT_PLAINTEXT_SIZE) out[i] = 0
        return when (event) {
            is BinaryInputEvent.MouseRel -> {
                putU32(out, 0, event.inputSeq.toInt())
                putU32(out, 4, event.tsUsLow.toInt())
                putU32(out, 8, event.dx)
                putU32(out, 12, event.dy)
                out[16] = (event.buttonsMask and 0xFF).toByte()
                out[17] = (event.changedMask and 0xFF).toByte()
                putU16(out, 18, event.wheelV.toInt())
                putU16(out, 20, event.wheelH.toInt())
                INPUT_MOUSE_REL
            }

            is BinaryInputEvent.MouseAbs -> {
                putU32(out, 0, event.inputSeq.toInt())
                putU32(out, 4, event.tsUsLow.toInt())
                putU16(out, 8, event.xU16.coerceIn(0, 0xFFFF))
                putU16(out, 10, event.yU16.coerceIn(0, 0xFFFF))
                out[12] = (event.action and 0xFF).toByte()
                out[13] = (event.button and 0xFF).toByte()
                putU16(out, 14, event.wheelV.toInt())
                INPUT_MOUSE_ABS
            }

            is BinaryInputEvent.KeyScan -> {
                putU32(out, 0, event.inputSeq.toInt())
                putU32(out, 4, event.tsUsLow.toInt())
                out[8] = (event.hidUsage and 0xFF).toByte()
                out[9] = if (event.pressed) 1 else 0
                out[10] = (event.modifiers and 0xFF).toByte()
                val cappedCount = event.activeCount.coerceIn(0, 6)
                out[11] = cappedCount.toByte()
                val n = minOf(6, event.activeKeys.size)
                System.arraycopy(event.activeKeys, 0, out, 12, n)
                INPUT_KEY_SCAN
            }

            is BinaryInputEvent.GamepadState -> {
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

    /**
     * Computes striped XOR parity shard count based on frame type and observed loss.
     */
    fun computeParityCount(dataShards: Int, isKeyframe: Boolean, lossPermille: Int, fecEnabled: Boolean): Int {
        if (!fecEnabled || dataShards <= 0) return 0
        val ratio = when {
            isKeyframe -> 0.25
            lossPermille >= 30 -> 0.25
            lossPermille >= 10 -> 0.15
            else -> 0.10
        }
        val raw = ceil(dataShards * ratio).toInt().coerceAtLeast(1)
        return raw.coerceAtMost(minOf(dataShards, 32))
    }

    /**
     * Maps Android [KeyEvent] keyCode / Linux scanCode to USB HID Usage Page 0x07 code.
     */
    fun androidKeyToHidUsage(keyCode: Int, scanCode: Int = 0): Int {
        // Common printable & navigation keys
        return when (keyCode) {
            in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x04 + (keyCode - KeyEvent.KEYCODE_A)
            in KeyEvent.KEYCODE_1..KeyEvent.KEYCODE_9 -> 0x1E + (keyCode - KeyEvent.KEYCODE_1)
            KeyEvent.KEYCODE_0 -> 0x27
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> 0x28
            KeyEvent.KEYCODE_ESCAPE -> 0x29
            KeyEvent.KEYCODE_DEL -> 0x2A
            KeyEvent.KEYCODE_TAB -> 0x2B
            KeyEvent.KEYCODE_SPACE -> 0x2C
            KeyEvent.KEYCODE_MINUS -> 0x2D
            KeyEvent.KEYCODE_EQUALS -> 0x2E
            KeyEvent.KEYCODE_LEFT_BRACKET -> 0x2F
            KeyEvent.KEYCODE_RIGHT_BRACKET -> 0x30
            KeyEvent.KEYCODE_BACKSLASH -> 0x31
            KeyEvent.KEYCODE_SEMICOLON -> 0x33
            KeyEvent.KEYCODE_APOSTROPHE -> 0x34
            KeyEvent.KEYCODE_GRAVE -> 0x35
            KeyEvent.KEYCODE_COMMA -> 0x36
            KeyEvent.KEYCODE_PERIOD -> 0x37
            KeyEvent.KEYCODE_SLASH -> 0x38
            KeyEvent.KEYCODE_CAPS_LOCK -> 0x39
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x3A + (keyCode - KeyEvent.KEYCODE_F1)
            KeyEvent.KEYCODE_INSERT -> 0x49
            KeyEvent.KEYCODE_MOVE_HOME -> 0x4A
            KeyEvent.KEYCODE_PAGE_UP -> 0x4B
            KeyEvent.KEYCODE_FORWARD_DEL -> 0x4C
            KeyEvent.KEYCODE_MOVE_END -> 0x4D
            KeyEvent.KEYCODE_PAGE_DOWN -> 0x4E
            KeyEvent.KEYCODE_DPAD_RIGHT -> 0x4F
            KeyEvent.KEYCODE_DPAD_LEFT -> 0x50
            KeyEvent.KEYCODE_DPAD_DOWN -> 0x51
            KeyEvent.KEYCODE_DPAD_UP -> 0x52
            KeyEvent.KEYCODE_CTRL_LEFT -> 0xE0
            KeyEvent.KEYCODE_SHIFT_LEFT -> 0xE1
            KeyEvent.KEYCODE_ALT_LEFT -> 0xE2
            KeyEvent.KEYCODE_META_LEFT -> 0xE3
            KeyEvent.KEYCODE_CTRL_RIGHT -> 0xE4
            KeyEvent.KEYCODE_SHIFT_RIGHT -> 0xE5
            KeyEvent.KEYCODE_ALT_RIGHT -> 0xE6
            KeyEvent.KEYCODE_META_RIGHT -> 0xE7
            else -> linuxScanCodeToHidUsage(scanCode)
        }
    }

    private fun linuxScanCodeToHidUsage(scanCode: Int): Int = when (scanCode) {
        1 -> 0x29 // ESC
        in 2..10 -> 0x1E + (scanCode - 2) // 1..9
        11 -> 0x27 // 0
        14 -> 0x2A // Backspace
        15 -> 0x2B // Tab
        28 -> 0x28 // Enter
        57 -> 0x2C // Space
        16 -> 0x14 // Q
        17 -> 0x1A // W
        18 -> 0x08 // E
        19 -> 0x15 // R
        30 -> 0x04 // A
        31 -> 0x16 // S
        32 -> 0x07 // D
        33 -> 0x09 // F
        42 -> 0xE1 // LShift
        29 -> 0xE0 // LCtrl
        56 -> 0xE2 // LAlt
        else -> 0
    }
}

/**
 * Reusable zero-GC AES-128-GCM envelope codec with 64-packet sliding anti-replay window.
 */
class GamingEnvelopeCipher(
    txKeyBytes: ByteArray,
    private val txSalt4: ByteArray,
    rxKeyBytes: ByteArray,
    private val rxSalt4: ByteArray
) {
    private val txKeySpec = SecretKeySpec(txKeyBytes, "AES")
    private val rxKeySpec = SecretKeySpec(rxKeyBytes, "AES")

    // Anti-replay sliding window (64 packets)
    private var maxRxSeq: Long = -1L
    private var rxWindowMask: Long = 0L

    data class OpenedHeader(
        val isInput: Boolean,
        val packetType: Byte,
        val packetSeq: Long,
        val plaintextLen: Int
    )

    fun sealInto(
        magic3: ByteArray,
        packetType: Byte,
        packetSeq: Long,
        plaintext: ByteArray,
        plaintextLen: Int,
        outPacket: ByteArray
    ): Int {
        outPacket[0] = magic3[0]
        outPacket[1] = magic3[1]
        outPacket[2] = magic3[2]
        outPacket[3] = packetType
        GamingUdpProtocol.putU64(outPacket, 4, packetSeq)

        val nonce = threadLocalNonce.get()!!
        nonce[0] = txSalt4[0]
        nonce[1] = txSalt4[1]
        nonce[2] = txSalt4[2]
        nonce[3] = txSalt4[3]
        GamingUdpProtocol.putU64(nonce, 4, packetSeq)

        val cipher = threadLocalCipher.get()!!
        cipher.init(Cipher.ENCRYPT_MODE, txKeySpec, GCMParameterSpec(128, nonce))
        cipher.updateAAD(outPacket, 0, GamingUdpProtocol.ENVELOPE_HEADER_SIZE)
        val written = cipher.doFinal(
            plaintext,
            0,
            plaintextLen,
            outPacket,
            GamingUdpProtocol.ENVELOPE_HEADER_SIZE
        )
        return GamingUdpProtocol.ENVELOPE_HEADER_SIZE + written
    }

    fun openInto(
        packet: ByteArray,
        packetLen: Int,
        outPlaintext: ByteArray
    ): OpenedHeader? {
        if (packetLen < GamingUdpProtocol.ENVELOPE_HEADER_SIZE + GamingUdpProtocol.GCM_TAG_SIZE) {
            return null
        }
        val isMedia = packet[0] == GamingUdpProtocol.MAGIC_MEDIA[0] &&
            packet[1] == GamingUdpProtocol.MAGIC_MEDIA[1] &&
            packet[2] == GamingUdpProtocol.MAGIC_MEDIA[2]
        val isInput = !isMedia &&
            packet[0] == GamingUdpProtocol.MAGIC_INPUT[0] &&
            packet[1] == GamingUdpProtocol.MAGIC_INPUT[1] &&
            packet[2] == GamingUdpProtocol.MAGIC_INPUT[2]
        if (!isMedia && !isInput) return null

        val packetType = packet[3]
        val packetSeq = GamingUdpProtocol.getU64(packet, 4)

        if (!checkReplayCandidate(packetSeq)) return null

        val nonce = threadLocalNonce.get()!!
        nonce[0] = rxSalt4[0]
        nonce[1] = rxSalt4[1]
        nonce[2] = rxSalt4[2]
        nonce[3] = rxSalt4[3]
        GamingUdpProtocol.putU64(nonce, 4, packetSeq)

        val ptLen = try {
            val cipher = threadLocalCipher.get()!!
            cipher.init(Cipher.DECRYPT_MODE, rxKeySpec, GCMParameterSpec(128, nonce))
            cipher.updateAAD(packet, 0, GamingUdpProtocol.ENVELOPE_HEADER_SIZE)
            cipher.doFinal(
                packet,
                GamingUdpProtocol.ENVELOPE_HEADER_SIZE,
                packetLen - GamingUdpProtocol.ENVELOPE_HEADER_SIZE,
                outPlaintext,
                0
            )
        } catch (_: Throwable) {
            return null
        }

        commitReplaySeq(packetSeq)
        return OpenedHeader(isInput, packetType, packetSeq, ptLen)
    }

    private fun checkReplayCandidate(seq: Long): Boolean {
        if (maxRxSeq < 0L) return true
        if (seq > maxRxSeq) return true
        val diff = maxRxSeq - seq
        if (diff >= 64L) return false
        return (rxWindowMask and (1L shl diff.toInt())) == 0L
    }

    private fun commitReplaySeq(seq: Long) {
        if (maxRxSeq < 0L) {
            maxRxSeq = seq
            rxWindowMask = 1L
        } else if (seq > maxRxSeq) {
            val shift = seq - maxRxSeq
            rxWindowMask = if (shift >= 64L) 1L else (rxWindowMask shl shift.toInt()) or 1L
            maxRxSeq = seq
        } else {
            val diff = (maxRxSeq - seq).toInt()
            if (diff in 0..63) {
                rxWindowMask = rxWindowMask or (1L shl diff)
            }
        }
    }

    companion object {
        private val threadLocalCipher = ThreadLocal.withInitial {
            Cipher.getInstance("AES/GCM/NoPadding")
        }
        private val threadLocalNonce = ThreadLocal.withInitial {
            ByteArray(12)
        }
    }
}

/**
 * 4-slot pre-allocated zero-GC frame reassembler with striped XOR FEC recovery.
 */
class GamingFrameReassembler {
    private class FrameSlot {
        var active: Boolean = false
        var frameSeq: Long = -1L
        var dataShards: Int = 0
        var parityShards: Int = 0
        var codec: Int = 0
        var flags: Int = 0
        var width: Int = 0
        var height: Int = 0
        var timestampUs: Long = 0L
        var lastShardLen: Int = 0
        var receivedDataCount: Int = 0
        var hasMetadata: Boolean = false
        var nackSent: Boolean = false

        var dataBuf: ByteArray = ByteArray(INITIAL_DATA_SHARDS * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
        var dataReceived: BooleanArray = BooleanArray(INITIAL_DATA_SHARDS)
        var dataLens: IntArray = IntArray(INITIAL_DATA_SHARDS)

        var parityBuf: ByteArray = ByteArray(INITIAL_PARITY_SHARDS * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
        var parityReceived: BooleanArray = BooleanArray(INITIAL_PARITY_SHARDS)
        var parityLens: IntArray = IntArray(INITIAL_PARITY_SHARDS)

        fun ensureCapacity(d: Int, p: Int) {
            if (dataReceived.size < d) {
                val cap = maxOf(d, dataReceived.size * 2)
                dataReceived = BooleanArray(cap)
                dataLens = IntArray(cap)
                dataBuf = ByteArray(cap * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
            }
            if (p > 0 && parityReceived.size < p) {
                val cap = maxOf(p, parityReceived.size * 2)
                parityReceived = BooleanArray(cap)
                parityLens = IntArray(cap)
                parityBuf = ByteArray(cap * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
            }
        }

        fun reset(seq: Long, d: Int, p: Int) {
            ensureCapacity(d, p)
            active = true
            frameSeq = seq
            dataShards = d
            parityShards = p
            codec = 0
            flags = 0
            width = 0
            height = 0
            timestampUs = 0L
            lastShardLen = 0
            receivedDataCount = 0
            hasMetadata = false
            nackSent = false
            for (i in 0 until d) {
                dataReceived[i] = false
                dataLens[i] = 0
            }
            for (i in 0 until p) {
                parityReceived[i] = false
                parityLens[i] = 0
            }
        }
    }

    data class PushResult(
        val completedFrame: W2wProtocol.MediaFrame? = null,
        val nackFrameSeq: Long = -1L,
        val nackMissingIndices: IntArray? = null,
        val nackMissingCount: Int = 0,
        val needsIdr: Boolean = false
    )

    private val slots = Array(SLOT_COUNT) { FrameSlot() }
    private val scratchMissing = IntArray(GamingUdpProtocol.UDP_NACK_MAX_MISSING)

    var lastDeliveredSeq: Long = -1L
        private set
    var highestSeenSeq: Long = -1L
        private set
    var totalFecRecovered: Int = 0
        private set
    var totalDroppedFrames: Int = 0
        private set
    var totalShardsReceived: Long = 0L
        private set
    var totalShardsMissingOnEvict: Long = 0L
        private set

    fun pushMediaData(plaintext: ByteArray, len: Int, currentRttUs: Long): PushResult {
        if (len < GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE) return EMPTY_RESULT
        val frameSeq = GamingUdpProtocol.getU32Long(plaintext, 0)
        val shardIdx = GamingUdpProtocol.getU16(plaintext, 4)
        val dataShards = GamingUdpProtocol.getU16(plaintext, 6)
        val parityShards = GamingUdpProtocol.getU16(plaintext, 8)
        val codec = plaintext[10].toInt() and 0xFF
        val flags = plaintext[11].toInt() and 0xFF
        val width = GamingUdpProtocol.getU16(plaintext, 12)
        val height = GamingUdpProtocol.getU16(plaintext, 14)
        val timestampUs = GamingUdpProtocol.getU64(plaintext, 16)
        val shardLen = GamingUdpProtocol.getU16(plaintext, 24)

        if (dataShards <= 0 || dataShards > MAX_SHARDS_PER_FRAME || shardIdx >= dataShards) return EMPTY_RESULT
        if (parityShards > MAX_PARITY_SHARDS) return EMPTY_RESULT
        if (shardLen > GamingUdpProtocol.MAX_SHARD_PAYLOAD ||
            GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen > len
        ) {
            return EMPTY_RESULT
        }
        if (frameSeq <= lastDeliveredSeq) return EMPTY_RESULT

        totalShardsReceived++
        val (slot, evictResult) = acquireSlot(frameSeq, dataShards, parityShards, currentRttUs)
        slot.codec = codec
        slot.flags = flags
        slot.width = width
        slot.height = height
        slot.timestampUs = timestampUs
        slot.hasMetadata = true

        if (!slot.dataReceived[shardIdx]) {
            val dstOff = shardIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
            System.arraycopy(
                plaintext,
                GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE,
                slot.dataBuf,
                dstOff,
                shardLen
            )
            // Zero-pad tail for clean XOR parity math
            for (z in shardLen until GamingUdpProtocol.MAX_SHARD_PAYLOAD) {
                slot.dataBuf[dstOff + z] = 0
            }
            slot.dataReceived[shardIdx] = true
            slot.dataLens[shardIdx] = shardLen
            slot.receivedDataCount++
            if (shardIdx == dataShards - 1) {
                slot.lastShardLen = shardLen
            }
        }

        val completed = tryRecoverAndAssemble(slot)
        if (completed != null) {
            return evictResult.copy(completedFrame = completed)
        }
        return checkOlderSlotNack(frameSeq, currentRttUs, evictResult)
    }

    fun pushFecParity(plaintext: ByteArray, len: Int, currentRttUs: Long): PushResult {
        if (len < GamingUdpProtocol.FEC_PARITY_HEADER_SIZE) return EMPTY_RESULT
        val frameSeq = GamingUdpProtocol.getU32Long(plaintext, 0)
        val parityIdx = GamingUdpProtocol.getU16(plaintext, 4)
        val dataShards = GamingUdpProtocol.getU16(plaintext, 6)
        val parityShards = GamingUdpProtocol.getU16(plaintext, 8)
        val parityLen = GamingUdpProtocol.getU16(plaintext, 10)
        val lastShardLen = GamingUdpProtocol.getU16(plaintext, 12)

        if (dataShards <= 0 || dataShards > MAX_SHARDS_PER_FRAME) return EMPTY_RESULT
        if (parityShards <= 0 || parityShards > MAX_PARITY_SHARDS || parityIdx >= parityShards) return EMPTY_RESULT
        if (parityLen > GamingUdpProtocol.MAX_SHARD_PAYLOAD ||
            GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + parityLen > len
        ) {
            return EMPTY_RESULT
        }
        if (frameSeq <= lastDeliveredSeq) return EMPTY_RESULT

        val (slot, evictResult) = acquireSlot(frameSeq, dataShards, parityShards, currentRttUs)
        if (lastShardLen > 0) {
            slot.lastShardLen = lastShardLen
        }
        if (!slot.parityReceived[parityIdx]) {
            val dstOff = parityIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
            System.arraycopy(
                plaintext,
                GamingUdpProtocol.FEC_PARITY_HEADER_SIZE,
                slot.parityBuf,
                dstOff,
                parityLen
            )
            for (z in parityLen until GamingUdpProtocol.MAX_SHARD_PAYLOAD) {
                slot.parityBuf[dstOff + z] = 0
            }
            slot.parityReceived[parityIdx] = true
            slot.parityLens[parityIdx] = parityLen
        }

        val completed = tryRecoverAndAssemble(slot)
        return if (completed != null) evictResult.copy(completedFrame = completed) else evictResult
    }

    private fun acquireSlot(
        frameSeq: Long,
        dataShards: Int,
        parityShards: Int,
        currentRttUs: Long
    ): Pair<FrameSlot, PushResult> {
        if (frameSeq > highestSeenSeq) highestSeenSeq = frameSeq
        for (slot in slots) {
            if (slot.active && slot.frameSeq == frameSeq) {
                if (slot.dataShards != dataShards || slot.parityShards != parityShards) {
                    slot.reset(frameSeq, dataShards, parityShards)
                }
                return slot to EMPTY_RESULT
            }
        }
        for (slot in slots) {
            if (!slot.active) {
                slot.reset(frameSeq, dataShards, parityShards)
                return slot to EMPTY_RESULT
            }
        }
        // Evict oldest active slot
        var oldest = slots[0]
        for (i in 1 until slots.size) {
            if (slots[i].frameSeq < oldest.frameSeq) oldest = slots[i]
        }
        val missing = (oldest.dataShards - oldest.receivedDataCount).coerceAtLeast(0)
        totalShardsMissingOnEvict += missing
        totalDroppedFrames++
        val needsIdr = missing > 0 && currentRttUs >= NACK_RTT_THRESHOLD_US
        oldest.reset(frameSeq, dataShards, parityShards)
        return oldest to PushResult(needsIdr = needsIdr)
    }

    private fun checkOlderSlotNack(
        newerFrameSeq: Long,
        currentRttUs: Long,
        base: PushResult
    ): PushResult {
        if (currentRttUs >= NACK_RTT_THRESHOLD_US) return base
        for (slot in slots) {
            if (slot.active && !slot.nackSent && slot.frameSeq < newerFrameSeq &&
                slot.receivedDataCount < slot.dataShards
            ) {
                var count = 0
                for (i in 0 until slot.dataShards) {
                    if (!slot.dataReceived[i] && count < scratchMissing.size) {
                        scratchMissing[count++] = i
                    }
                }
                if (count > 0) {
                    slot.nackSent = true
                    return base.copy(
                        nackFrameSeq = slot.frameSeq,
                        nackMissingIndices = scratchMissing,
                        nackMissingCount = count
                    )
                }
            }
        }
        return base
    }

    private fun tryRecoverAndAssemble(slot: FrameSlot): W2wProtocol.MediaFrame? {
        if (slot.receivedDataCount < slot.dataShards && slot.parityShards > 0) {
            val pCount = slot.parityShards
            for (p in 0 until pCount) {
                if (!slot.parityReceived[p]) continue
                var missingCount = 0
                var missingIdx = -1
                var i = p
                while (i < slot.dataShards) {
                    if (!slot.dataReceived[i]) {
                        missingCount++
                        missingIdx = i
                        if (missingCount > 1) break
                    }
                    i += pCount
                }
                if (missingCount == 1 && missingIdx >= 0) {
                    val parityLen = slot.parityLens[p]
                    val dstOff = missingIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                    val parityOff = p * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                    System.arraycopy(slot.parityBuf, parityOff, slot.dataBuf, dstOff, parityLen)
                    for (z in parityLen until GamingUdpProtocol.MAX_SHARD_PAYLOAD) {
                        slot.dataBuf[dstOff + z] = 0
                    }
                    var j = p
                    while (j < slot.dataShards) {
                        if (j != missingIdx) {
                            val srcOff = j * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                            for (b in 0 until parityLen) {
                                slot.dataBuf[dstOff + b] =
                                    (slot.dataBuf[dstOff + b].toInt() xor slot.dataBuf[srcOff + b].toInt()).toByte()
                            }
                        }
                        j += pCount
                    }
                    val recoveredLen = if (missingIdx == slot.dataShards - 1 && slot.lastShardLen > 0) {
                        slot.lastShardLen
                    } else {
                        parityLen
                    }
                    slot.dataReceived[missingIdx] = true
                    slot.dataLens[missingIdx] = recoveredLen
                    slot.receivedDataCount++
                    totalFecRecovered++
                }
            }
        }

        if (slot.receivedDataCount < slot.dataShards || !slot.hasMetadata) return null

        var totalBytes = 0
        for (i in 0 until slot.dataShards) {
            totalBytes += slot.dataLens[i]
        }
        val payload = ByteArray(totalBytes)
        var cursor = 0
        for (i in 0 until slot.dataShards) {
            val len = slot.dataLens[i]
            System.arraycopy(slot.dataBuf, i * GamingUdpProtocol.MAX_SHARD_PAYLOAD, payload, cursor, len)
            cursor += len
        }

        val header = W2wProtocol.MediaFrameHeader(
            codec = slot.codec,
            flags = slot.flags,
            width = slot.width,
            height = slot.height,
            seq = slot.frameSeq,
            timestampMs = slot.timestampUs / 1000L,
            payloadLen = totalBytes
        )
        if (slot.frameSeq > lastDeliveredSeq) {
            lastDeliveredSeq = slot.frameSeq
        }
        slot.active = false
        // Retire any strictly older incomplete slots now that a newer complete frame is ready
        for (other in slots) {
            if (other.active && other.frameSeq < header.seq) {
                other.active = false
            }
        }
        return W2wProtocol.MediaFrame(header, payload)
    }

    companion object {
        private const val SLOT_COUNT = 4
        private const val INITIAL_DATA_SHARDS = 32
        private const val INITIAL_PARITY_SHARDS = 8
        private const val MAX_SHARDS_PER_FRAME = 1024
        private const val MAX_PARITY_SHARDS = 128
        private const val NACK_RTT_THRESHOLD_US = 4_000L
        private val EMPTY_RESULT = PushResult()
    }
}

/**
 * 8-frame retransmit ring storing raw frame bytes for ultra-fast NACK shard resend.
 */
class GamingRetransmitRing {
    private class Entry {
        var frameSeq: Long = -1L
        var codec: Int = 0
        var flags: Int = 0
        var width: Int = 0
        var height: Int = 0
        var timestampUs: Long = 0L
        var dataShards: Int = 0
        var parityShards: Int = 0
        var payloadLen: Int = 0
        var payload: ByteArray = ByteArray(64 * 1024)
    }

    private val entries = Array(RING_SIZE) { Entry() }

    @Synchronized
    fun store(
        frameSeq: Long,
        codec: Int,
        flags: Int,
        width: Int,
        height: Int,
        timestampUs: Long,
        dataShards: Int,
        parityShards: Int,
        payload: ByteArray,
        payloadLen: Int
    ) {
        val e = entries[(frameSeq and (RING_SIZE - 1).toLong()).toInt()]
        if (e.payload.size < payloadLen) {
            e.payload = ByteArray(maxOf(payloadLen, e.payload.size * 2))
        }
        System.arraycopy(payload, 0, e.payload, 0, payloadLen)
        e.frameSeq = frameSeq
        e.codec = codec
        e.flags = flags
        e.width = width
        e.height = height
        e.timestampUs = timestampUs
        e.dataShards = dataShards
        e.parityShards = parityShards
        e.payloadLen = payloadLen
    }

    @Synchronized
    fun writeShardPlaintext(frameSeq: Long, shardIdx: Int, outPlaintext: ByteArray): Int {
        val e = entries[(frameSeq and (RING_SIZE - 1).toLong()).toInt()]
        if (e.frameSeq != frameSeq || shardIdx < 0 || shardIdx >= e.dataShards) return -1
        val start = shardIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
        if (start >= e.payloadLen) return -1
        val shardLen = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, e.payloadLen - start)
        GamingUdpProtocol.encodeMediaDataHeader(
            out = outPlaintext,
            frameSeq = e.frameSeq,
            shardIdx = shardIdx,
            dataShards = e.dataShards,
            parityShards = e.parityShards,
            codec = e.codec,
            flags = e.flags,
            width = e.width,
            height = e.height,
            timestampUs = e.timestampUs,
            shardLen = shardLen
        )
        System.arraycopy(e.payload, start, outPlaintext, GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE, shardLen)
        return GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen
    }

    companion object {
        private const val RING_SIZE = 8
    }
}

/**
 * Full-duplex encrypted UDP Gaming Mode transport (supports both Host and Controller roles).
 */
class GamingUdpTransport(
    val isHost: Boolean,
    val localKeyPair: GamingUdpProtocol.EphemeralKeyPair = GamingUdpProtocol.generateEphemeralKeyPair()
) {
    private val socket: DatagramSocket = DatagramSocket().apply {
        reuseAddress = true
        runCatching { trafficClass = 0xB8 } // DSCP EF (Expedited Forwarding)
        runCatching { sendBufferSize = 1024 * 1024 }
        runCatching { receiveBufferSize = 1024 * 1024 }
        soTimeout = 50
    }

    val localPort: Int
        get() = socket.localPort

    private val closed = AtomicBoolean(false)
    private val peerVerified = AtomicBoolean(false)
    private val txPacketSeq = AtomicLong(1L)
    private val inputSeq = AtomicLong(1L)
    private val txLock = Any()

    // Reusable send-path buffers guarded by txLock (zero per-packet heap allocs)
    private val txPlaintextBuf = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
    private val txWireBuf = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
    private val txParityScratch = ByteArray(GamingUdpProtocol.MAX_SHARD_PAYLOAD)
    private val txDatagram = DatagramPacket(txWireBuf, 0)

    private val retransmitRing = GamingRetransmitRing()
    private val reassembler = GamingFrameReassembler()

    @Volatile
    private var cipher: GamingEnvelopeCipher? = null

    @Volatile
    private var peerAddress: InetSocketAddress? = null

    @Volatile
    var fecEnabled: Boolean = true

    @Volatile
    var lastRttUs: Long = 2_000L
        private set

    @Volatile
    private var observedLossPermille: Int = 0

    @Volatile
    private var targetBitrateBps: Int = 12_000_000

    @Volatile
    private var currentRecommendedBitrateBps: Int = 12_000_000

    // Delay-gradient estimator state (controller side)
    private var lastSenderTsUs: Long = 0L
    private var lastArrivalUs: Long = 0L
    private var delayGradientEwmaUs: Double = 0.0
    private var bytesReceivedWindow: Long = 0L
    private var rateWindowStartMs: Long = System.currentTimeMillis()
    private var lastRecvRateKbps: Long = 0L
    private val pendingIdrFlag = AtomicBoolean(false)

    // Probe handshake latch
    @Volatile
    private var pendingProbeNonce: Long = 0L

    @Volatile
    private var pendingProbeLatch: CountDownLatch? = null

    private var rxJob: Job? = null
    private var feedbackJob: Job? = null

    val isActiveAndVerified: Boolean
        get() = !closed.get() && peerVerified.get() && cipher != null && peerAddress != null

    fun configurePeer(
        peerHost: InetAddress,
        peerPort: Int,
        peerPubkeySec1B64: String,
        sasCode: String,
        initialBitrateKbps: Int = 12_000
    ) {
        val keys = GamingUdpProtocol.deriveSessionKeys(
            localKeyPair = localKeyPair,
            peerPubkeySec1B64 = peerPubkeySec1B64,
            sasCode = sasCode,
            isHost = isHost
        )
        cipher = if (isHost) {
            GamingEnvelopeCipher(
                txKeyBytes = keys.hostToCtrlKey,
                txSalt4 = keys.hostToCtrlSalt,
                rxKeyBytes = keys.ctrlToHostKey,
                rxSalt4 = keys.ctrlToHostSalt
            )
        } else {
            GamingEnvelopeCipher(
                txKeyBytes = keys.ctrlToHostKey,
                txSalt4 = keys.ctrlToHostSalt,
                rxKeyBytes = keys.hostToCtrlKey,
                rxSalt4 = keys.hostToCtrlSalt
            )
        }
        peerAddress = InetSocketAddress(peerHost, peerPort)
        targetBitrateBps = (initialBitrateKbps.toLong() * 1000L).coerceIn(2_000_000L, 35_000_000L).toInt()
        currentRecommendedBitrateBps = targetBitrateBps
        AppLogger.i("GamingUdp", "Configured UDP peer ${peerHost.hostAddress}:$peerPort (isHost=$isHost, localPort=$localPort)")
    }

    fun startLoops(
        scope: CoroutineScope,
        onMediaFrame: ((W2wProtocol.MediaFrame) -> Unit)? = null,
        onBinaryInput: ((GamingUdpProtocol.BinaryInputEvent) -> Unit)? = null,
        onRttUpdatedMs: ((Long) -> Unit)? = null,
        onKeyframeRequested: (() -> Unit)? = null,
        onBitrateRecommendationBps: ((Int) -> Unit)? = null
    ) {
        rxJob?.cancel()
        feedbackJob?.cancel()

        rxJob = scope.launch(Dispatchers.IO) {
            val rxWire = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
            val rxPlain = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
            val rxPacket = DatagramPacket(rxWire, rxWire.size)
            val nackBuf = ByteArray(256)

            while (isActive && !closed.get()) {
                rxPacket.length = rxWire.size
                try {
                    socket.receive(rxPacket)
                } catch (_: SocketTimeoutException) {
                    continue
                } catch (_: Throwable) {
                    if (closed.get()) break
                    continue
                }

                val activeCipher = cipher ?: continue
                val opened = activeCipher.openInto(rxWire, rxPacket.length, rxPlain) ?: continue

                // Latch authenticated peer source address (handles NAT port mapping)
                val senderSockAddr = rxPacket.socketAddress as? InetSocketAddress
                if (senderSockAddr != null && peerAddress != senderSockAddr) {
                    peerAddress = senderSockAddr
                }

                if (opened.isInput) {
                    val evt = GamingUdpProtocol.decodeBinaryInput(opened.packetType, rxPlain, opened.plaintextLen)
                    if (evt != null) {
                        onBinaryInput?.invoke(evt)
                    }
                    continue
                }

                when (opened.packetType) {
                    GamingUdpProtocol.PKT_PROBE_PING -> {
                        if (opened.plaintextLen >= GamingUdpProtocol.PROBE_PLAINTEXT_SIZE) {
                            val nonce = GamingUdpProtocol.getU64(rxPlain, 0)
                            val tsUs = GamingUdpProtocol.getU64(rxPlain, 8)
                            peerVerified.set(true)
                            sendProbePacket(GamingUdpProtocol.PKT_PROBE_PONG, nonce, tsUs)
                        }
                    }

                    GamingUdpProtocol.PKT_PROBE_PONG -> {
                        if (opened.plaintextLen >= GamingUdpProtocol.PROBE_PLAINTEXT_SIZE) {
                            val nonce = GamingUdpProtocol.getU64(rxPlain, 0)
                            val echoedTsUs = GamingUdpProtocol.getU64(rxPlain, 8)
                            val nowUs = System.nanoTime() / 1000L
                            val rtt = (nowUs - echoedTsUs).coerceIn(100L, 500_000L)
                            lastRttUs = rtt
                            onRttUpdatedMs?.invoke((rtt + 500L) / 1000L)
                            if (nonce == pendingProbeNonce) {
                                peerVerified.set(true)
                                pendingProbeLatch?.countDown()
                            }
                        }
                    }

                    GamingUdpProtocol.PKT_MEDIA_DATA -> {
                        updateControllerMetrics(rxPlain, rxPacket.length)
                        val res = reassembler.pushMediaData(rxPlain, opened.plaintextLen, lastRttUs)
                        handleReassemblerResult(res, nackBuf, onMediaFrame, onKeyframeRequested)
                    }

                    GamingUdpProtocol.PKT_FEC_PARITY -> {
                        bytesReceivedWindow += rxPacket.length
                        val res = reassembler.pushFecParity(rxPlain, opened.plaintextLen, lastRttUs)
                        handleReassemblerResult(res, nackBuf, onMediaFrame, onKeyframeRequested)
                    }

                    GamingUdpProtocol.PKT_NACK -> {
                        if (isHost && opened.plaintextLen >= 6) {
                            val reqFrameSeq = GamingUdpProtocol.getU32Long(rxPlain, 0)
                            val count = GamingUdpProtocol.getU16(rxPlain, 4).coerceAtMost((opened.plaintextLen - 6) / 2)
                            for (i in 0 until count) {
                                val missingIdx = GamingUdpProtocol.getU16(rxPlain, 6 + i * 2)
                                resendShardFromRing(reqFrameSeq, missingIdx)
                            }
                        }
                    }

                    GamingUdpProtocol.PKT_FEEDBACK -> {
                        if (isHost) {
                            val fb = GamingUdpProtocol.decodeFeedback(rxPlain, opened.plaintextLen)
                            if (fb != null) {
                                handleHostFeedback(fb, onRttUpdatedMs, onKeyframeRequested, onBitrateRecommendationBps)
                            }
                        }
                    }
                }
            }
        }

        if (!isHost) {
            // 50 Hz Delay-Gradient feedback + periodic RTT probe loop on Controller
            feedbackJob = scope.launch(Dispatchers.IO) {
                var tick = 0
                val fbBuf = ByteArray(GamingUdpProtocol.FEEDBACK_PLAINTEXT_SIZE)
                while (isActive && !closed.get()) {
                    delay(20L) // 50 Hz
                    if (!peerVerified.get()) continue
                    tick++
                    if (tick % 25 == 0) {
                        // Periodic 2 Hz RTT probe to keep RTT fresh
                        sendProbePacket(
                            GamingUdpProtocol.PKT_PROBE_PING,
                            tick.toLong(),
                            System.nanoTime() / 1000L
                        )
                    }
                    val totalSeen = reassembler.totalShardsReceived + reassembler.totalShardsMissingOnEvict
                    val lossPm = if (totalSeen > 0L) {
                        ((reassembler.totalShardsMissingOnEvict * 1000L) / totalSeen).toInt().coerceIn(0, 1000)
                    } else {
                        0
                    }
                    val flags = if (pendingIdrFlag.getAndSet(false)) {
                        GamingUdpProtocol.FEEDBACK_FLAG_REQUEST_IDR
                    } else {
                        0
                    }
                    val fb = GamingUdpProtocol.FeedbackPacket(
                        lastFrameSeq = reassembler.highestSeenSeq.coerceAtLeast(0L),
                        echoedTsUs = lastSenderTsUs,
                        recvDeltaUs = delayGradientEwmaUs.toInt(),
                        lossPermille = lossPm,
                        recvBitrateKbps = lastRecvRateKbps,
                        flags = flags
                    )
                    val fbLen = GamingUdpProtocol.encodeFeedback(fbBuf, fb)
                    sendEncryptedPacket(GamingUdpProtocol.MAGIC_MEDIA, GamingUdpProtocol.PKT_FEEDBACK, fbBuf, fbLen)
                }
            }
        }
    }

    /**
     * Runs a 250ms UDP reachability probe (3 pings spaced 60ms apart).
     * Returns true if authenticated ProbePong is received within [timeoutMs].
     */
    suspend fun probeReachability(timeoutMs: Long = 250L): Boolean {
        if (closed.get() || cipher == null || peerAddress == null) return false
        val nonce = (System.nanoTime() xor 0x57325501L)
        val latch = CountDownLatch(1)
        pendingProbeNonce = nonce
        pendingProbeLatch = latch

        val startMs = System.currentTimeMillis()
        for (attempt in 0 until 3) {
            if (closed.get() || latch.count == 0L) break
            sendProbePacket(GamingUdpProtocol.PKT_PROBE_PING, nonce, System.nanoTime() / 1000L)
            val remaining = timeoutMs - (System.currentTimeMillis() - startMs)
            if (remaining <= 0L) break
            val waitSlice = minOf(65L, remaining)
            if (latch.await(waitSlice, TimeUnit.MILLISECONDS)) {
                break
            }
        }
        val finalWait = (timeoutMs - (System.currentTimeMillis() - startMs)).coerceAtLeast(0L)
        if (latch.count > 0L && finalWait > 0L) {
            latch.await(finalWait, TimeUnit.MILLISECONDS)
        }
        val ok = peerVerified.get()
        AppLogger.i("GamingUdp", "UDP reachability probe finished: ok=$ok (rtt=${lastRttUs / 1000}ms)")
        return ok
    }

    fun sendMediaFrame(frame: W2wProtocol.MediaFrame): Boolean {
        if (!isActiveAndVerified) return false
        val payloadLen = frame.header.payloadLen.coerceIn(0, frame.payload.size)
        if (payloadLen <= 0) return false

        val dataShards = (payloadLen + GamingUdpProtocol.MAX_SHARD_PAYLOAD - 1) / GamingUdpProtocol.MAX_SHARD_PAYLOAD
        val parityShards = GamingUdpProtocol.computeParityCount(
            dataShards = dataShards,
            isKeyframe = frame.header.isKeyframe,
            lossPermille = observedLossPermille,
            fecEnabled = fecEnabled
        )
        val timestampUs = frame.header.timestampMs * 1000L

        retransmitRing.store(
            frameSeq = frame.header.seq,
            codec = frame.header.codec,
            flags = frame.header.flags,
            width = frame.header.width,
            height = frame.header.height,
            timestampUs = timestampUs,
            dataShards = dataShards,
            parityShards = parityShards,
            payload = frame.payload,
            payloadLen = payloadLen
        )

        synchronized(txLock) {
            // Send data shards
            for (shardIdx in 0 until dataShards) {
                val start = shardIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                val shardLen = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, payloadLen - start)
                GamingUdpProtocol.encodeMediaDataHeader(
                    out = txPlaintextBuf,
                    frameSeq = frame.header.seq,
                    shardIdx = shardIdx,
                    dataShards = dataShards,
                    parityShards = parityShards,
                    codec = frame.header.codec,
                    flags = frame.header.flags,
                    width = frame.header.width,
                    height = frame.header.height,
                    timestampUs = timestampUs,
                    shardLen = shardLen
                )
                System.arraycopy(
                    frame.payload,
                    start,
                    txPlaintextBuf,
                    GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE,
                    shardLen
                )
                sendEncryptedLocked(
                    GamingUdpProtocol.MAGIC_MEDIA,
                    GamingUdpProtocol.PKT_MEDIA_DATA,
                    txPlaintextBuf,
                    GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen
                )
            }

            // Send striped XOR FEC parity shards
            if (parityShards > 0) {
                val lastShardLen = payloadLen - (dataShards - 1) * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                for (p in 0 until parityShards) {
                    var maxStripeLen = 0
                    var i = p
                    while (i < dataShards) {
                        val start = i * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                        val len = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, payloadLen - start)
                        if (len > maxStripeLen) maxStripeLen = len
                        i += parityShards
                    }
                    val parityLen = maxOf(maxStripeLen, lastShardLen)
                    for (b in 0 until parityLen) txParityScratch[b] = 0
                    i = p
                    while (i < dataShards) {
                        val start = i * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                        val len = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, payloadLen - start)
                        for (b in 0 until len) {
                            txParityScratch[b] = (txParityScratch[b].toInt() xor frame.payload[start + b].toInt()).toByte()
                        }
                        i += parityShards
                    }
                    GamingUdpProtocol.encodeFecParityHeader(
                        out = txPlaintextBuf,
                        frameSeq = frame.header.seq,
                        parityIdx = p,
                        dataShards = dataShards,
                        parityShards = parityShards,
                        parityLen = parityLen,
                        lastShardLen = lastShardLen
                    )
                    System.arraycopy(
                        txParityScratch,
                        0,
                        txPlaintextBuf,
                        GamingUdpProtocol.FEC_PARITY_HEADER_SIZE,
                        parityLen
                    )
                    sendEncryptedLocked(
                        GamingUdpProtocol.MAGIC_MEDIA,
                        GamingUdpProtocol.PKT_FEC_PARITY,
                        txPlaintextBuf,
                        GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + parityLen
                    )
                }
            }
        }
        return true
    }

    fun sendMouseRel(
        dx: Int,
        dy: Int,
        buttonsMask: Int = 0,
        changedMask: Int = 0,
        wheelV: Int = 0,
        wheelH: Int = 0
    ): Boolean {
        if (!isActiveAndVerified) return false
        val evt = GamingUdpProtocol.BinaryInputEvent.MouseRel(
            inputSeq = inputSeq.getAndIncrement(),
            tsUsLow = (System.nanoTime() / 1000L) and 0xFFFFFFFFL,
            dx = dx,
            dy = dy,
            buttonsMask = buttonsMask,
            changedMask = changedMask,
            wheelV = wheelV.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort(),
            wheelH = wheelH.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
        )
        return sendBinaryInput(evt)
    }

    fun sendKeyScan(
        hidUsage: Int,
        pressed: Boolean,
        modifiers: Int,
        activeCount: Int,
        activeKeys: ByteArray
    ): Boolean {
        if (!isActiveAndVerified) return false
        val evt = GamingUdpProtocol.BinaryInputEvent.KeyScan(
            inputSeq = inputSeq.getAndIncrement(),
            tsUsLow = (System.nanoTime() / 1000L) and 0xFFFFFFFFL,
            hidUsage = hidUsage and 0xFF,
            pressed = pressed,
            modifiers = modifiers and 0xFF,
            activeCount = activeCount.coerceIn(0, 6),
            activeKeys = activeKeys
        )
        return sendBinaryInput(evt)
    }

    fun sendBinaryInput(event: GamingUdpProtocol.BinaryInputEvent): Boolean {
        if (!isActiveAndVerified) return false
        synchronized(txLock) {
            val pktType = GamingUdpProtocol.encodeBinaryInput(txPlaintextBuf, event)
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_INPUT,
                pktType,
                txPlaintextBuf,
                GamingUdpProtocol.INPUT_PLAINTEXT_SIZE
            )
        }
    }

    fun updateTargetBitrateKbps(bitrateKbps: Int) {
        targetBitrateBps = (bitrateKbps.toLong() * 1000L).coerceIn(2_000_000L, 35_000_000L).toInt()
        currentRecommendedBitrateBps = minOf(currentRecommendedBitrateBps, targetBitrateBps)
    }

    private fun handleReassemblerResult(
        res: GamingFrameReassembler.PushResult,
        nackBuf: ByteArray,
        onMediaFrame: ((W2wProtocol.MediaFrame) -> Unit)?,
        onKeyframeRequested: (() -> Unit)?
    ) {
        if (res.nackFrameSeq >= 0L && res.nackMissingIndices != null && res.nackMissingCount > 0) {
            val nackLen = GamingUdpProtocol.encodeNack(nackBuf, res.nackFrameSeq, res.nackMissingIndices, res.nackMissingCount)
            sendEncryptedPacket(GamingUdpProtocol.MAGIC_MEDIA, GamingUdpProtocol.PKT_NACK, nackBuf, nackLen)
        }
        if (res.needsIdr) {
            pendingIdrFlag.set(true)
            onKeyframeRequested?.invoke()
        }
        res.completedFrame?.let { frame ->
            onMediaFrame?.invoke(frame)
        }
    }

    private fun updateControllerMetrics(mediaPlaintext: ByteArray, wireBytes: Int) {
        bytesReceivedWindow += wireBytes
        val nowMs = System.currentTimeMillis()
        val elapsedMs = nowMs - rateWindowStartMs
        if (elapsedMs >= 500L) {
            lastRecvRateKbps = (bytesReceivedWindow * 8L) / elapsedMs
            bytesReceivedWindow = 0L
            rateWindowStartMs = nowMs
        }
        if (mediaPlaintext.size >= 24) {
            val senderTsUs = GamingUdpProtocol.getU64(mediaPlaintext, 16)
            val arrivalUs = System.nanoTime() / 1000L
            if (lastSenderTsUs > 0L && senderTsUs > lastSenderTsUs) {
                val sendDelta = senderTsUs - lastSenderTsUs
                val recvDelta = arrivalUs - lastArrivalUs
                val instantGrad = (recvDelta - sendDelta).coerceIn(-50_000L, 50_000L)
                delayGradientEwmaUs = delayGradientEwmaUs * 0.85 + instantGrad * 0.15
            }
            lastSenderTsUs = senderTsUs
            lastArrivalUs = arrivalUs
        }
    }

    private fun handleHostFeedback(
        fb: GamingUdpProtocol.FeedbackPacket,
        onRttUpdatedMs: ((Long) -> Unit)?,
        onKeyframeRequested: (() -> Unit)?,
        onBitrateRecommendationBps: ((Int) -> Unit)?
    ) {
        if (fb.echoedTsUs > 0L) {
            val nowUs = System.currentTimeMillis() * 1000L
            val estRtt = (nowUs - fb.echoedTsUs).coerceIn(500L, 500_000L)
            if (estRtt in 500L..250_000L) {
                lastRttUs = estRtt
                onRttUpdatedMs?.invoke((estRtt + 500L) / 1000L)
            }
        }
        observedLossPermille = fb.lossPermille
        if (fb.requestsIdr) {
            onKeyframeRequested?.invoke()
        }

        // Delay-Gradient AIMD bitrate controller
        val cur = currentRecommendedBitrateBps
        val next = when {
            fb.recvDeltaUs > 2_500 || fb.lossPermille > 20 -> {
                ((cur.toLong() * 88L) / 100L).toInt().coerceAtLeast(2_000_000)
            }
            fb.recvDeltaUs < 500 && fb.lossPermille == 0 -> {
                (cur + 250_000).coerceAtMost(targetBitrateBps)
            }
            else -> cur
        }
        if (next != cur) {
            currentRecommendedBitrateBps = next
            onBitrateRecommendationBps?.invoke(next)
        }
    }

    private fun resendShardFromRing(frameSeq: Long, shardIdx: Int) {
        synchronized(txLock) {
            val len = retransmitRing.writeShardPlaintext(frameSeq, shardIdx, txPlaintextBuf)
            if (len > 0) {
                sendEncryptedLocked(
                    GamingUdpProtocol.MAGIC_MEDIA,
                    GamingUdpProtocol.PKT_MEDIA_DATA,
                    txPlaintextBuf,
                    len
                )
            }
        }
    }

    private fun sendProbePacket(pktType: Byte, nonce: Long, timestampUs: Long) {
        synchronized(txLock) {
            val len = GamingUdpProtocol.encodeProbe(txPlaintextBuf, nonce, timestampUs)
            sendEncryptedLocked(GamingUdpProtocol.MAGIC_MEDIA, pktType, txPlaintextBuf, len)
        }
    }

    private fun sendEncryptedPacket(magic3: ByteArray, pktType: Byte, plaintext: ByteArray, len: Int): Boolean {
        synchronized(txLock) {
            return sendEncryptedLocked(magic3, pktType, plaintext, len)
        }
    }

    private fun sendEncryptedLocked(magic3: ByteArray, pktType: Byte, plaintext: ByteArray, len: Int): Boolean {
        if (closed.get()) return false
        val activeCipher = cipher ?: return false
        val peer = peerAddress ?: return false
        val seq = txPacketSeq.getAndIncrement()
        return runCatching {
            val wireLen = activeCipher.sealInto(magic3, pktType, seq, plaintext, len, txWireBuf)
            txDatagram.setData(txWireBuf, 0, wireLen)
            txDatagram.socketAddress = peer
            socket.send(txDatagram)
            true
        }.getOrDefault(false)
    }

    fun close() {
        if (closed.compareAndSet(false, true)) {
            peerVerified.set(false)
            pendingProbeLatch?.countDown()
            rxJob?.cancel()
            feedbackJob?.cancel()
            runCatching { socket.close() }
        }
    }
}

/**
 * 6-KRO active key tracker for Gaming Mode keyboard input (`W2I KeyScan`).
 */
class SixKroKeyTracker {
    private val active = ByteArray(6)

    data class Snapshot(
        val activeCount: Int,
        val activeKeys: ByteArray
    )

    @Synchronized
    fun onKey(hidUsage: Int, pressed: Boolean): Snapshot {
        val code = (hidUsage and 0xFF).toByte()
        if (code != 0.toByte() && hidUsage in 0x04..0xDD) {
            if (pressed) {
                var alreadyPresent = false
                var emptyIdx = -1
                for (i in 0 until 6) {
                    if (active[i] == code) {
                        alreadyPresent = true
                        break
                    }
                    if (active[i] == 0.toByte() && emptyIdx < 0) {
                        emptyIdx = i
                    }
                }
                if (!alreadyPresent) {
                    val slot = if (emptyIdx >= 0) emptyIdx else 5
                    active[slot] = code
                }
            } else {
                for (i in 0 until 6) {
                    if (active[i] == code) active[i] = 0
                }
            }
        }
        // Pack non-zero active keys into leading slots [0..count)
        val packed = ByteArray(6)
        var count = 0
        for (i in 0 until 6) {
            val k = active[i]
            if (k != 0.toByte()) {
                packed[count++] = k
            }
        }
        System.arraycopy(packed, 0, active, 0, 6)
        return Snapshot(count, packed)
    }

    @Synchronized
    fun clear() {
        for (i in 0 until 6) active[i] = 0
    }
}
