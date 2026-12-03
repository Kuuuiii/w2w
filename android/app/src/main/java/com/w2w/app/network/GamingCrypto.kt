package com.w2w.app.network

import java.math.BigInteger
import java.nio.charset.StandardCharsets
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.SecureRandom
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPublicKeySpec
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * Ephemeral P-256 (`secp256r1`) ECDH + RFC 5869 HKDF-SHA256 key derivation for Gaming UDP.
 */
object GamingCrypto {
    private const val SALT_PREFIX = "w2w-gaming-v1:"
    private const val INFO_PREFIX = "w2w-udp-keys-v1"
    private val secureRandom = SecureRandom()

    fun generateEphemeralKeyPair(): GamingUdpProtocol.EphemeralKeyPair {
        val kpg = KeyPairGenerator.getInstance("EC")
        kpg.initialize(ECGenParameterSpec("secp256r1"), secureRandom)
        val kp = kpg.generateKeyPair()
        val pub = kp.public as ECPublicKey
        val sec1 = encodeUncompressedSec1(pub)
        val b64 = Base64.getEncoder().encodeToString(sec1)
        return GamingUdpProtocol.EphemeralKeyPair(kp, sec1, b64)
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
        localKeyPair: GamingUdpProtocol.EphemeralKeyPair,
        peerPubkeySec1B64: String,
        sasCode: String,
        isHost: Boolean
    ): GamingUdpProtocol.SessionKeys {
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
    ): GamingUdpProtocol.SessionKeys {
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

        return GamingUdpProtocol.SessionKeys(
            hostToCtrlKey = okm.copyOfRange(0, 16),
            hostToCtrlSalt = okm.copyOfRange(16, 20),
            ctrlToHostKey = okm.copyOfRange(20, 36),
            ctrlToHostSalt = okm.copyOfRange(36, 40)
        )
    }

    internal fun hmacSha256(key: ByteArray, data: ByteArray): ByteArray {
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

    internal fun normalizeTo32Bytes(raw: ByteArray): ByteArray {
        if (raw.size == 32) return raw
        val out = ByteArray(32)
        val srcStart = if (raw.size > 32) raw.size - 32 else 0
        val copyLen = minOf(32, raw.size - srcStart)
        System.arraycopy(raw, srcStart, out, 32 - copyLen, copyLen)
        return out
    }
}

/**
 * Reusable zero-GC AES-128-GCM envelope codec with 256-packet sliding anti-replay window.
 */
class GamingEnvelopeCipher(
    txKeyBytes: ByteArray,
    private val txSalt4: ByteArray,
    rxKeyBytes: ByteArray,
    private val rxSalt4: ByteArray
) {
    private val txKeySpec = SecretKeySpec(txKeyBytes, "AES")
    private val rxKeySpec = SecretKeySpec(rxKeyBytes, "AES")

    // Anti-replay sliding window (256 packets = 4 x 64-bit words)
    // Bit k (0..255) corresponds to packet sequence (maxRxSeq - k).
    private var maxRxSeq: Long = -1L
    private val rxWindow = LongArray(4)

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
        if (diff >= REPLAY_WINDOW_SIZE) return false
        val wordIdx = (diff ushr 6).toInt()
        val bitIdx = (diff and 63L).toInt()
        return (rxWindow[wordIdx] and (1L shl bitIdx)) == 0L
    }

    private fun commitReplaySeq(seq: Long) {
        if (maxRxSeq < 0L) {
            maxRxSeq = seq
            rxWindow[0] = 1L
            rxWindow[1] = 0L
            rxWindow[2] = 0L
            rxWindow[3] = 0L
        } else if (seq > maxRxSeq) {
            val shift = seq - maxRxSeq
            if (shift >= REPLAY_WINDOW_SIZE) {
                rxWindow[0] = 1L
                rxWindow[1] = 0L
                rxWindow[2] = 0L
                rxWindow[3] = 0L
            } else {
                val wordShift = (shift ushr 6).toInt()
                val bitShift = (shift and 63L).toInt()
                for (w in 3 downTo 0) {
                    val srcWord = w - wordShift
                    var v = if (srcWord >= 0) rxWindow[srcWord] shl bitShift else 0L
                    if (bitShift != 0 && srcWord - 1 >= 0) {
                        v = v or (rxWindow[srcWord - 1] ushr (64 - bitShift))
                    }
                    rxWindow[w] = v
                }
                rxWindow[0] = rxWindow[0] or 1L
            }
            maxRxSeq = seq
        } else {
            val diff = maxRxSeq - seq
            if (diff in 0L until REPLAY_WINDOW_SIZE) {
                val wordIdx = (diff ushr 6).toInt()
                val bitIdx = (diff and 63L).toInt()
                rxWindow[wordIdx] = rxWindow[wordIdx] or (1L shl bitIdx)
            }
        }
    }

    companion object {
        const val REPLAY_WINDOW_SIZE: Long = 256L
        private val threadLocalCipher = ThreadLocal.withInitial {
            Cipher.getInstance("AES/GCM/NoPadding")
        }
        private val threadLocalNonce = ThreadLocal.withInitial {
            ByteArray(12)
        }
    }
}
