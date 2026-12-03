package com.w2w.app.network

import com.w2w.app.protocol.W2wProtocol
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.interfaces.ECPublicKey
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

class DirectStreamAeadException(message: String, cause: Throwable? = null) : IOException(message, cause)

/**
 * DirectStream TCP `"WE"` 1-RTT Ephemeral P-256 ECDH + HKDF-SHA256 + AES-128-GCM framed transport,
 * wire-compatible byte-for-byte with Rust `w2w-core::direct_aead`.
 *
 * Wire format:
 * - 89-byte Hello:
 *   `WE(2) | ver=1(1) | flags(1: bit0=SENDER_IS_HOST) | caps_be(4) | pub_sec1(65) | nonce(16)`
 * - Transcript (32B):
 *   `SHA256("w2w-tcp-we-v1:" || host_caps_be(4) || ctrl_caps_be(4) || host_pub(65) || ctrl_pub(65) || ctrl_nonce(16) || host_nonce(16))`
 * - SAS-4:
 *   `"%04d".format(be_u32(transcript[0..4]) % 10_000)`
 * - HKDF-SHA256 OKM (40B):
 *   `ikm = ecdh_x32`, `salt = "w2w-tcp-aead-v1:" || transcript`, `info = "w2w-tcp-keys-v1"`
 *   `[0..16] hostToCtrlKey, [16..20] hostToCtrlSalt, [20..36] ctrlToHostKey, [36..40] ctrlToHostSalt`
 * - Record header (8B, authenticated as GCM AAD):
 *   `WE(2) | recType(1: 1=Control, 2=Media, 3=Audio) | recFlags(1: bit0=MORE_FRAGMENTS) | ptLen_be(2, 1..=32768) | reserved(2=0)`
 * - Nonce (12B):
 *   `salt4 || seq_u64_be` (strictly monotonic per direction starting at 0)
 * - Wire record:
 *   `8B header + ciphertext + 16B GCM tag`
 */
object DirectStreamAead {
    const val MAGIC_0: Byte = 'W'.code.toByte()
    const val MAGIC_1: Byte = 'E'.code.toByte()
    const val VERSION: Int = 1

    const val HELLO_SIZE: Int = 89
    const val NONCE_HELLO_SIZE: Int = 16
    const val RECORD_HEADER_SIZE: Int = 8
    const val GCM_TAG_SIZE: Int = 16
    const val MAX_RECORD_PLAINTEXT: Int = 32_768
    const val MAX_VIDEO_REASSEMBLY_BYTES: Int = W2wProtocol.MAX_MEDIA_PAYLOAD_BYTES // 32 MiB

    const val FLAG_SENDER_IS_HOST: Int = 0x01

    const val REC_TYPE_CONTROL: Int = 1
    const val REC_TYPE_MEDIA: Int = 2
    const val REC_TYPE_AUDIO: Int = 3

    const val REC_FLAG_MORE_FRAGMENTS: Int = 0x01

    private val TRANSCRIPT_PREFIX = "w2w-tcp-we-v1:".toByteArray(StandardCharsets.UTF_8)
    private val SALT_PREFIX = "w2w-tcp-aead-v1:".toByteArray(StandardCharsets.UTF_8)
    private val INFO_BYTES = "w2w-tcp-keys-v1".toByteArray(StandardCharsets.UTF_8)

    private val secureRandom = SecureRandom()

    data class Hello(
        val version: Int,
        val senderIsHost: Boolean,
        val caps: Int,
        val pubSec1: ByteArray,
        val nonce: ByteArray
    ) {
        fun encode(): ByteArray {
            require(pubSec1.size == 65 && pubSec1[0] == 0x04.toByte()) {
                "pubSec1 must be 65-byte uncompressed SEC1 point"
            }
            require(nonce.size == NONCE_HELLO_SIZE) {
                "hello nonce must be $NONCE_HELLO_SIZE bytes"
            }
            val out = ByteArray(HELLO_SIZE)
            out[0] = MAGIC_0
            out[1] = MAGIC_1
            out[2] = (version and 0xFF).toByte()
            out[3] = if (senderIsHost) FLAG_SENDER_IS_HOST.toByte() else 0
            GamingUdpProtocol.putU32(out, 4, caps and W2wProtocol.CAP_VALID_MASK)
            System.arraycopy(pubSec1, 0, out, 8, 65)
            System.arraycopy(nonce, 0, out, 73, NONCE_HELLO_SIZE)
            return out
        }

        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is Hello) return false
            return version == other.version &&
                senderIsHost == other.senderIsHost &&
                caps == other.caps &&
                pubSec1.contentEquals(other.pubSec1) &&
                nonce.contentEquals(other.nonce)
        }

        override fun hashCode(): Int {
            var r = version
            r = 31 * r + senderIsHost.hashCode()
            r = 31 * r + caps
            r = 31 * r + pubSec1.contentHashCode()
            r = 31 * r + nonce.contentHashCode()
            return r
        }

        companion object {
            fun decode(bytes: ByteArray, offset: Int = 0): Hello {
                if (bytes.size - offset < HELLO_SIZE) {
                    throw DirectStreamAeadException("Truncated WE hello (${bytes.size - offset} bytes)")
                }
                if (bytes[offset] != MAGIC_0 || bytes[offset + 1] != MAGIC_1) {
                    throw DirectStreamAeadException(
                        "Invalid WE hello magic: 0x%02X 0x%02X".format(bytes[offset], bytes[offset + 1])
                    )
                }
                val version = bytes[offset + 2].toInt() and 0xFF
                if (version != VERSION) {
                    throw DirectStreamAeadException("Unsupported WE hello version: $version")
                }
                val flags = bytes[offset + 3].toInt() and 0xFF
                val senderIsHost = (flags and FLAG_SENDER_IS_HOST) != 0
                val caps = GamingUdpProtocol.getU32Int(bytes, offset + 4) and W2wProtocol.CAP_VALID_MASK
                val pubSec1 = bytes.copyOfRange(offset + 8, offset + 73)
                if (pubSec1[0] != 0x04.toByte()) {
                    throw DirectStreamAeadException("Invalid SEC1 public key prefix in WE hello")
                }
                val nonce = bytes.copyOfRange(offset + 73, offset + 89)
                return Hello(
                    version = version,
                    senderIsHost = senderIsHost,
                    caps = caps,
                    pubSec1 = pubSec1,
                    nonce = nonce
                )
            }
        }
    }

    data class SessionKeys(
        val hostToCtrlKey: ByteArray,
        val hostToCtrlSalt: ByteArray,
        val ctrlToHostKey: ByteArray,
        val ctrlToHostSalt: ByteArray
    )

    data class HandshakeResult(
        val channel: Channel,
        val transcript: ByteArray,
        val sas4: String,
        val peerCaps: Int,
        val negotiatedCaps: Int
    )

    data class ReceivedMessage(
        val recordType: Int,
        val payload: ByteArray
    )

    fun randomHelloNonce(): ByteArray = ByteArray(NONCE_HELLO_SIZE).also { secureRandom.nextBytes(it) }

    fun computeTranscript(
        hostCaps: Int,
        ctrlCaps: Int,
        hostPub65: ByteArray,
        ctrlPub65: ByteArray,
        ctrlNonce16: ByteArray,
        hostNonce16: ByteArray
    ): ByteArray {
        require(hostPub65.size == 65 && ctrlPub65.size == 65) { "SEC1 public keys must be 65 bytes" }
        require(ctrlNonce16.size == NONCE_HELLO_SIZE && hostNonce16.size == NONCE_HELLO_SIZE) {
            "Hello nonces must be $NONCE_HELLO_SIZE bytes"
        }
        val md = MessageDigest.getInstance("SHA-256")
        md.update(TRANSCRIPT_PREFIX)
        val capsBuf = ByteArray(8)
        GamingUdpProtocol.putU32(capsBuf, 0, hostCaps and W2wProtocol.CAP_VALID_MASK)
        GamingUdpProtocol.putU32(capsBuf, 4, ctrlCaps and W2wProtocol.CAP_VALID_MASK)
        md.update(capsBuf)
        md.update(hostPub65)
        md.update(ctrlPub65)
        md.update(ctrlNonce16)
        md.update(hostNonce16)
        return md.digest()
    }

    fun deriveSas4FromTranscript(transcript32: ByteArray): String {
        require(transcript32.size >= 4) { "Transcript must be at least 4 bytes" }
        val u32 = GamingUdpProtocol.getU32Long(transcript32, 0)
        return "%04d".format(u32 % 10_000L)
    }

    fun deriveKeysFromSharedSecret(
        sharedSecret32: ByteArray,
        transcript32: ByteArray
    ): SessionKeys {
        require(sharedSecret32.size == 32) { "sharedSecret32 must be 32 bytes" }
        require(transcript32.size == 32) { "transcript32 must be 32 bytes" }

        val salt = ByteArray(SALT_PREFIX.size + 32)
        System.arraycopy(SALT_PREFIX, 0, salt, 0, SALT_PREFIX.size)
        System.arraycopy(transcript32, 0, salt, SALT_PREFIX.size, 32)

        val prk = GamingCrypto.hmacSha256(salt, sharedSecret32)

        val t1Input = ByteArray(INFO_BYTES.size + 1)
        System.arraycopy(INFO_BYTES, 0, t1Input, 0, INFO_BYTES.size)
        t1Input[INFO_BYTES.size] = 0x01
        val t1 = GamingCrypto.hmacSha256(prk, t1Input)

        val t2Input = ByteArray(t1.size + INFO_BYTES.size + 1)
        System.arraycopy(t1, 0, t2Input, 0, t1.size)
        System.arraycopy(INFO_BYTES, 0, t2Input, t1.size, INFO_BYTES.size)
        t2Input[t1.size + INFO_BYTES.size] = 0x02
        val t2 = GamingCrypto.hmacSha256(prk, t2Input)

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

    /**
     * Executes the simultaneous 1-RTT `"WE"` handshake over [input]/[output].
     *
     * @param isHost `true` for Host (`SENDER_IS_HOST=1`), `false` for Controller (`SENDER_IS_HOST=0`).
     * @param localCaps local capability bitmask (bit 31 automatically masked out).
     * @param prefetchedPrefix optional first 2 bytes already read by `HostTcpAcceptor` (`"WE"`).
     */
    fun performHandshake(
        input: InputStream,
        output: OutputStream,
        isHost: Boolean,
        localCaps: Int,
        prefetchedPrefix: ByteArray? = null,
        localKeyPair: GamingUdpProtocol.EphemeralKeyPair = GamingCrypto.generateEphemeralKeyPair(),
        localNonce: ByteArray = randomHelloNonce()
    ): HandshakeResult {
        val cleanLocalCaps = localCaps and W2wProtocol.CAP_VALID_MASK
        val localHello = Hello(
            version = VERSION,
            senderIsHost = isHost,
            caps = cleanLocalCaps,
            pubSec1 = localKeyPair.pubkeySec1,
            nonce = localNonce
        )

        // 1-RTT simultaneous send: write our 89-byte Hello immediately before blocking on peer's Hello
        output.write(localHello.encode())
        output.flush()

        val peerHelloBytes = ByteArray(HELLO_SIZE)
        var offset = 0
        if (prefetchedPrefix != null && prefetchedPrefix.isNotEmpty()) {
            val copyLen = minOf(prefetchedPrefix.size, HELLO_SIZE)
            System.arraycopy(prefetchedPrefix, 0, peerHelloBytes, 0, copyLen)
            offset = copyLen
        }
        while (offset < HELLO_SIZE) {
            val n = input.read(peerHelloBytes, offset, HELLO_SIZE - offset)
            if (n <= 0) {
                throw DirectStreamAeadException("EOF during WE handshake (received $offset/$HELLO_SIZE bytes)")
            }
            offset += n
        }

        val peerHello = Hello.decode(peerHelloBytes, 0)
        if (peerHello.senderIsHost == isHost) {
            throw DirectStreamAeadException(
                "WE role mismatch: both peers advertised senderIsHost=$isHost"
            )
        }

        val localPub = localKeyPair.keyPair.public as ECPublicKey
        val peerPub = try {
            GamingCrypto.decodeUncompressedSec1(peerHello.pubSec1, localPub)
        } catch (t: Throwable) {
            throw DirectStreamAeadException("Invalid peer P-256 public key in WE hello: ${t.message}", t)
        }

        val shared32 = try {
            val ka = KeyAgreement.getInstance("ECDH")
            ka.init(localKeyPair.keyPair.private)
            ka.doPhase(peerPub, true)
            GamingCrypto.normalizeTo32Bytes(ka.generateSecret())
        } catch (t: Throwable) {
            throw DirectStreamAeadException("ECDH key agreement failed: ${t.message}", t)
        }

        val hostCaps = if (isHost) cleanLocalCaps else peerHello.caps
        val ctrlCaps = if (isHost) peerHello.caps else cleanLocalCaps
        val hostPub65 = if (isHost) localHello.pubSec1 else peerHello.pubSec1
        val ctrlPub65 = if (isHost) peerHello.pubSec1 else localHello.pubSec1
        val ctrlNonce16 = if (isHost) peerHello.nonce else localHello.nonce
        val hostNonce16 = if (isHost) localHello.nonce else peerHello.nonce

        val transcript = computeTranscript(
            hostCaps = hostCaps,
            ctrlCaps = ctrlCaps,
            hostPub65 = hostPub65,
            ctrlPub65 = ctrlPub65,
            ctrlNonce16 = ctrlNonce16,
            hostNonce16 = hostNonce16
        )
        val sas4 = deriveSas4FromTranscript(transcript)
        val keys = deriveKeysFromSharedSecret(shared32, transcript)

        val channel = if (isHost) {
            Channel(
                txKeyBytes = keys.hostToCtrlKey,
                txSalt4 = keys.hostToCtrlSalt,
                rxKeyBytes = keys.ctrlToHostKey,
                rxSalt4 = keys.ctrlToHostSalt
            )
        } else {
            Channel(
                txKeyBytes = keys.ctrlToHostKey,
                txSalt4 = keys.ctrlToHostSalt,
                rxKeyBytes = keys.hostToCtrlKey,
                rxSalt4 = keys.hostToCtrlSalt
            )
        }

        return HandshakeResult(
            channel = channel,
            transcript = transcript,
            sas4 = sas4,
            peerCaps = peerHello.caps,
            negotiatedCaps = cleanLocalCaps and peerHello.caps
        )
    }

    /**
     * Stateful full-duplex AES-128-GCM record channel with strictly monotonic per-direction nonces
     * (`salt4 || seq_u64_be`) and independent stream reassembly buffers so Control (1) and Audio (3)
     * records preempt cleanly between 32 KiB Video (2) chunks.
     *
     * Thread safety: TX methods are intended for a single dedicated TX thread (`txLock`-free);
     * RX methods are intended for a single dedicated RX thread.
     */
    class Channel(
        txKeyBytes: ByteArray,
        private val txSalt4: ByteArray,
        rxKeyBytes: ByteArray,
        private val rxSalt4: ByteArray
    ) {
        private val txKeySpec = SecretKeySpec(txKeyBytes, "AES")
        private val rxKeySpec = SecretKeySpec(rxKeyBytes, "AES")
        private val txCipher = Cipher.getInstance("AES/GCM/NoPadding")
        private val rxCipher = Cipher.getInstance("AES/GCM/NoPadding")
        private val txNonce = ByteArray(12)
        private val rxNonce = ByteArray(12)

        private val txHeaderBuf = ByteArray(RECORD_HEADER_SIZE)
        private val txCtBuf = ByteArray(MAX_RECORD_PLAINTEXT + GCM_TAG_SIZE)

        private val rxHeaderBuf = ByteArray(RECORD_HEADER_SIZE)
        private val rxCtBuf = ByteArray(MAX_RECORD_PLAINTEXT + GCM_TAG_SIZE)
        private val rxPtBuf = ByteArray(MAX_RECORD_PLAINTEXT)

        private var txSeq: Long = 0L
        private var rxSeq: Long = 0L

        // Independent reassembly streams so Control(1) & Audio(3) cleanly preempt between 32KiB Video(2) chunks
        private var activeVideoReassembly: ByteArrayOutputStream? = null
        private var activeControlReassembly: ByteArrayOutputStream? = null
        private var activeAudioReassembly: ByteArrayOutputStream? = null

        /**
         * Seals and writes a single `"WE"` encrypted record (`1..=32768` plaintext bytes).
         */
        fun writeRecord(
            output: OutputStream,
            recType: Int,
            moreFragments: Boolean,
            plaintext: ByteArray,
            offset: Int,
            len: Int,
            flush: Boolean = true
        ) {
            if (len !in 1..MAX_RECORD_PLAINTEXT) {
                throw DirectStreamAeadException("WE record plaintext length out of range: $len")
            }
            if (recType != REC_TYPE_CONTROL && recType != REC_TYPE_MEDIA && recType != REC_TYPE_AUDIO) {
                throw DirectStreamAeadException("Invalid WE record type: $recType")
            }
            val seq = txSeq
            if (seq == Long.MAX_VALUE) {
                throw DirectStreamAeadException("WE TX sequence space exhausted")
            }
            txSeq = seq + 1L

            txHeaderBuf[0] = MAGIC_0
            txHeaderBuf[1] = MAGIC_1
            txHeaderBuf[2] = recType.toByte()
            txHeaderBuf[3] = if (moreFragments) REC_FLAG_MORE_FRAGMENTS.toByte() else 0
            GamingUdpProtocol.putU16(txHeaderBuf, 4, len)
            txHeaderBuf[6] = 0
            txHeaderBuf[7] = 0

            txNonce[0] = txSalt4[0]
            txNonce[1] = txSalt4[1]
            txNonce[2] = txSalt4[2]
            txNonce[3] = txSalt4[3]
            GamingUdpProtocol.putU64(txNonce, 4, seq)

            txCipher.init(Cipher.ENCRYPT_MODE, txKeySpec, GCMParameterSpec(128, txNonce))
            txCipher.updateAAD(txHeaderBuf, 0, RECORD_HEADER_SIZE)
            val written = txCipher.doFinal(plaintext, offset, len, txCtBuf, 0)

            output.write(txHeaderBuf, 0, RECORD_HEADER_SIZE)
            output.write(txCtBuf, 0, written)
            if (flush) {
                output.flush()
            }
        }

        /**
         * Writes an entire message split into `<= 32 KiB` encrypted records.
         */
        fun writeMessage(
            output: OutputStream,
            recType: Int,
            payload: ByteArray,
            offset: Int = 0,
            length: Int = payload.size - offset
        ) {
            if (length <= 0) {
                throw DirectStreamAeadException("WE message payload must be non-empty")
            }
            var cursor = 0
            while (cursor < length) {
                val chunk = minOf(MAX_RECORD_PLAINTEXT, length - cursor)
                val more = (cursor + chunk) < length
                writeRecord(
                    output = output,
                    recType = recType,
                    moreFragments = more,
                    plaintext = payload,
                    offset = offset + cursor,
                    len = chunk,
                    flush = true
                )
                cursor += chunk
            }
        }

        /**
         * Reads and decrypts records from [input] until one complete logical message
         * (Control, Media, or Audio) is reassembled.
         *
         * Control (1) and Audio (3) records received mid-video-frame are returned immediately
         * without discarding the single active fragmented Video (2) frame reassembly buffer.
         */
        fun readMessage(input: DataInputStream): ReceivedMessage {
            while (true) {
                input.readFully(rxHeaderBuf, 0, RECORD_HEADER_SIZE)
                if (rxHeaderBuf[0] != MAGIC_0 || rxHeaderBuf[1] != MAGIC_1) {
                    throw DirectStreamAeadException(
                        "Invalid WE record magic: 0x%02X 0x%02X".format(rxHeaderBuf[0], rxHeaderBuf[1])
                    )
                }
                val recType = rxHeaderBuf[2].toInt() and 0xFF
                val recFlags = rxHeaderBuf[3].toInt() and 0xFF
                val ptLen = GamingUdpProtocol.getU16(rxHeaderBuf, 4)
                val reserved = GamingUdpProtocol.getU16(rxHeaderBuf, 6)

                if (reserved != 0) {
                    throw DirectStreamAeadException("Non-zero WE record reserved field: $reserved")
                }
                if (ptLen !in 1..MAX_RECORD_PLAINTEXT) {
                    throw DirectStreamAeadException("Invalid WE record plaintext length: $ptLen")
                }
                if (recType != REC_TYPE_CONTROL && recType != REC_TYPE_MEDIA && recType != REC_TYPE_AUDIO) {
                    throw DirectStreamAeadException("Invalid WE record type: $recType")
                }

                val wireCtLen = ptLen + GCM_TAG_SIZE
                input.readFully(rxCtBuf, 0, wireCtLen)

                val seq = rxSeq
                if (seq == Long.MAX_VALUE) {
                    throw DirectStreamAeadException("WE RX sequence space exhausted")
                }
                rxSeq = seq + 1L

                rxNonce[0] = rxSalt4[0]
                rxNonce[1] = rxSalt4[1]
                rxNonce[2] = rxSalt4[2]
                rxNonce[3] = rxSalt4[3]
                GamingUdpProtocol.putU64(rxNonce, 4, seq)

                val decodedLen = try {
                    rxCipher.init(Cipher.DECRYPT_MODE, rxKeySpec, GCMParameterSpec(128, rxNonce))
                    rxCipher.updateAAD(rxHeaderBuf, 0, RECORD_HEADER_SIZE)
                    rxCipher.doFinal(rxCtBuf, 0, wireCtLen, rxPtBuf, 0)
                } catch (t: Throwable) {
                    throw DirectStreamAeadException("WE AES-128-GCM authentication failed at seq=$seq", t)
                }
                if (decodedLen != ptLen) {
                    throw DirectStreamAeadException("WE plaintext length mismatch ($decodedLen != $ptLen)")
                }

                val more = (recFlags and REC_FLAG_MORE_FRAGMENTS) != 0
                val completed = accumulateFragment(recType, more, rxPtBuf, decodedLen)
                if (completed != null) {
                    return ReceivedMessage(recType, completed)
                }
            }
        }

        private fun accumulateFragment(
            recType: Int,
            more: Boolean,
            chunk: ByteArray,
            chunkLen: Int
        ): ByteArray? {
            val maxCap = when (recType) {
                REC_TYPE_CONTROL -> W2wProtocol.MAX_CONTROL_PAYLOAD_BYTES
                REC_TYPE_AUDIO -> W2wProtocol.MAX_AUDIO_PAYLOAD_BYTES
                REC_TYPE_MEDIA -> MAX_VIDEO_REASSEMBLY_BYTES
                else -> throw DirectStreamAeadException("Unknown WE record type: $recType")
            }

            val existing = when (recType) {
                REC_TYPE_CONTROL -> activeControlReassembly
                REC_TYPE_AUDIO -> activeAudioReassembly
                REC_TYPE_MEDIA -> activeVideoReassembly
                else -> null
            }

            if (existing == null && !more) {
                // Fast path: single-record unfragmented message
                return chunk.copyOf(chunkLen)
            }

            val buf = existing ?: ByteArrayOutputStream(maxOf(chunkLen * 2, 64 * 1024)).also {
                when (recType) {
                    REC_TYPE_CONTROL -> activeControlReassembly = it
                    REC_TYPE_AUDIO -> activeAudioReassembly = it
                    REC_TYPE_MEDIA -> activeVideoReassembly = it
                }
            }

            if (buf.size().toLong() + chunkLen.toLong() > maxCap.toLong()) {
                when (recType) {
                    REC_TYPE_CONTROL -> activeControlReassembly = null
                    REC_TYPE_AUDIO -> activeAudioReassembly = null
                    REC_TYPE_MEDIA -> activeVideoReassembly = null
                }
                throw DirectStreamAeadException(
                    "WE reassembly cap exceeded for recType=$recType (${buf.size() + chunkLen} > $maxCap)"
                )
            }

            buf.write(chunk, 0, chunkLen)
            if (!more) {
                when (recType) {
                    REC_TYPE_CONTROL -> activeControlReassembly = null
                    REC_TYPE_AUDIO -> activeAudioReassembly = null
                    REC_TYPE_MEDIA -> activeVideoReassembly = null
                }
                return buf.toByteArray()
            }
            return null
        }
    }
}
