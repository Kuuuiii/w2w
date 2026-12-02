package com.w2w.app

import com.w2w.app.network.GamingEnvelopeCipher
import com.w2w.app.network.GamingFrameReassembler
import com.w2w.app.network.GamingRetransmitRing
import com.w2w.app.network.GamingUdpProtocol
import com.w2w.app.network.GamingUdpTransport
import com.w2w.app.network.SixKroKeyTracker
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

class GamingUdpTransportTest {

    private fun hexToBytes(hex: String): ByteArray {
        val clean = hex.trim()
        require(clean.length % 2 == 0)
        return ByteArray(clean.length / 2) { i ->
            clean.substring(i * 2, i * 2 + 2).toInt(16).toByte()
        }
    }

    private fun bytesToHex(bytes: ByteArray): String =
        bytes.joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    @Test
    fun hkdfCrossLanguageVector_matchesRustExactBytes() {
        val hostPubSec1 = hexToBytes(
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296" +
                "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
        )
        val ctrlPubSec1 = hexToBytes(
            "047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978" +
                "07775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1"
        )
        val sharedSecret32 = hexToBytes(
            "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"
        )

        val keys = GamingUdpProtocol.deriveKeysFromSharedSecret(
            sharedSecret32 = sharedSecret32,
            sasCode = "4829",
            hostPub65 = hostPubSec1,
            ctrlPub65 = ctrlPubSec1
        )

        assertEquals("8d0484efe5112d66ac13ee30e207c8e6", bytesToHex(keys.hostToCtrlKey))
        assertEquals("a933384a", bytesToHex(keys.hostToCtrlSalt))
        assertEquals("6dc659cc39c1eece43f0868095eaf456", bytesToHex(keys.ctrlToHostKey))
        assertEquals("6fa796b7", bytesToHex(keys.ctrlToHostSalt))

        val combinedOkm = keys.hostToCtrlKey + keys.hostToCtrlSalt + keys.ctrlToHostKey + keys.ctrlToHostSalt
        assertEquals(
            "8d0484efe5112d66ac13ee30e207c8e6a933384a6dc659cc39c1eece43f0868095eaf4566fa796b7",
            bytesToHex(combinedOkm)
        )

        // Verify all 5 VideoCodec wire names match Rust serde default enum names
        val expectedWireNames = mapOf(
            W2wProtocol.VideoCodec.H264 to "H264",
            W2wProtocol.VideoCodec.JPEG to "Jpeg",
            W2wProtocol.VideoCodec.RGBA to "Rgba",
            W2wProtocol.VideoCodec.HEVC to "Hevc",
            W2wProtocol.VideoCodec.AV1 to "Av1"
        )
        for ((codec, wireName) in expectedWireNames) {
            assertEquals(wireName, codec.wireName)
            assertEquals(codec, W2wProtocol.VideoCodec.fromWireName(wireName))
            val offerJson = W2wProtocol.ControlMessage.GamingChannelOffer(
                udpPort = 51000,
                pubkeySec1B64 = "BAAA",
                preferredCodec = codec,
                targetFps = 144,
                targetBitrateKbps = 20000,
                gamingMode = true
            ).toJsonString()
            assertTrue(offerJson.contains("\"preferred_codec\":\"$wireName\""))
            val acceptJson = W2wProtocol.ControlMessage.GamingChannelAccept(
                udpPort = 51001,
                pubkeySec1B64 = "BAAA",
                selectedCodec = codec,
                acceptedFps = 144,
                accepted = true
            ).toJsonString()
            assertTrue(acceptJson.contains("\"selected_codec\":\"$wireName\""))
            val cfgJson = W2wProtocol.ControlMessage.GamingModeConfig(
                enabled = true,
                targetFps = 144,
                targetBitrateKbps = 20000,
                preferredCodec = codec
            ).toJsonString()
            assertTrue(cfgJson.contains("\"preferred_codec\":\"$wireName\""))
        }
    }

    @Test
    fun ecdhAndHkdf_hostAndControllerDeriveIdenticalKeysAndBindToSas() {
        val hostKp = GamingUdpProtocol.generateEphemeralKeyPair()
        val ctrlKp = GamingUdpProtocol.generateEphemeralKeyPair()

        assertEquals(65, hostKp.pubkeySec1.size)
        assertEquals(0x04.toByte(), hostKp.pubkeySec1[0])
        assertEquals(65, ctrlKp.pubkeySec1.size)
        assertEquals(0x04.toByte(), ctrlKp.pubkeySec1[0])

        val hostKeys = GamingUdpProtocol.deriveSessionKeys(
            localKeyPair = hostKp,
            peerPubkeySec1B64 = ctrlKp.pubkeySec1B64,
            sasCode = "4829",
            isHost = true
        )
        val ctrlKeys = GamingUdpProtocol.deriveSessionKeys(
            localKeyPair = ctrlKp,
            peerPubkeySec1B64 = hostKp.pubkeySec1B64,
            sasCode = "4829",
            isHost = false
        )

        assertArrayEquals(hostKeys.hostToCtrlKey, ctrlKeys.hostToCtrlKey)
        assertArrayEquals(hostKeys.hostToCtrlSalt, ctrlKeys.hostToCtrlSalt)
        assertArrayEquals(hostKeys.ctrlToHostKey, ctrlKeys.ctrlToHostKey)
        assertArrayEquals(hostKeys.ctrlToHostSalt, ctrlKeys.ctrlToHostSalt)
        assertFalse(hostKeys.hostToCtrlKey.contentEquals(hostKeys.ctrlToHostKey))

        // Different SAS code must produce completely different session keys
        val wrongSasKeys = GamingUdpProtocol.deriveSessionKeys(
            localKeyPair = ctrlKp,
            peerPubkeySec1B64 = hostKp.pubkeySec1B64,
            sasCode = "9999",
            isHost = false
        )
        assertFalse(hostKeys.hostToCtrlKey.contentEquals(wrongSasKeys.hostToCtrlKey))
    }

    @Test
    fun aesGcmEnvelope_sealOpenTamperAndAntiReplay() {
        val hostKp = GamingUdpProtocol.generateEphemeralKeyPair()
        val ctrlKp = GamingUdpProtocol.generateEphemeralKeyPair()
        val keys = GamingUdpProtocol.deriveSessionKeys(hostKp, ctrlKp.pubkeySec1B64, "1357", isHost = true)

        val hostCipher = GamingEnvelopeCipher(
            txKeyBytes = keys.hostToCtrlKey,
            txSalt4 = keys.hostToCtrlSalt,
            rxKeyBytes = keys.ctrlToHostKey,
            rxSalt4 = keys.ctrlToHostSalt
        )
        val ctrlCipher = GamingEnvelopeCipher(
            txKeyBytes = keys.ctrlToHostKey,
            txSalt4 = keys.ctrlToHostSalt,
            rxKeyBytes = keys.hostToCtrlKey,
            rxSalt4 = keys.hostToCtrlSalt
        )

        val plaintext = "gaming-payload-240hz".toByteArray()
        val wire = ByteArray(1280)
        val outPt = ByteArray(1280)

        val wireLen = hostCipher.sealInto(
            GamingUdpProtocol.MAGIC_MEDIA,
            GamingUdpProtocol.PKT_MEDIA_DATA,
            packetSeq = 10L,
            plaintext = plaintext,
            plaintextLen = plaintext.size,
            outPacket = wire
        )
        assertEquals(12 + plaintext.size + 16, wireLen)

        // Tampering with AAD header byte fails GCM verification
        val tampered = wire.copyOf()
        tampered[3] = GamingUdpProtocol.PKT_NACK
        assertNull(ctrlCipher.openInto(tampered, wireLen, outPt))

        // Tampering with ciphertext fails GCM verification
        val tamperedCt = wire.copyOf()
        tamperedCt[14] = (tamperedCt[14].toInt() xor 0xFF).toByte()
        assertNull(ctrlCipher.openInto(tamperedCt, wireLen, outPt))

        // Valid open succeeds
        val opened = ctrlCipher.openInto(wire, wireLen, outPt)
        assertNotNull(opened)
        assertFalse(opened!!.isInput)
        assertEquals(GamingUdpProtocol.PKT_MEDIA_DATA, opened.packetType)
        assertEquals(10L, opened.packetSeq)
        assertArrayEquals(plaintext, outPt.copyOfRange(0, opened.plaintextLen))

        // Duplicate packet sequence is rejected by anti-replay window
        assertNull(ctrlCipher.openInto(wire, wireLen, outPt))

        // Out-of-order earlier sequence (within 64-packet window) is accepted once
        val wireEarlier = ByteArray(1280)
        val earlierLen = hostCipher.sealInto(
            GamingUdpProtocol.MAGIC_MEDIA,
            GamingUdpProtocol.PKT_MEDIA_DATA,
            packetSeq = 7L,
            plaintext = plaintext,
            plaintextLen = plaintext.size,
            outPacket = wireEarlier
        )
        assertNotNull(ctrlCipher.openInto(wireEarlier, earlierLen, outPt))
        assertNull(ctrlCipher.openInto(wireEarlier, earlierLen, outPt))
    }

    @Test
    fun stripedXorFec_recoversSingleBurstAndShorterLastShard() {
        val totalLen = GamingUdpProtocol.MAX_SHARD_PAYLOAD * 7 + 317 // 8 data shards, last shard shorter (317B)
        val original = ByteArray(totalLen) { idx -> ((idx * 37 + 11) and 0xFF).toByte() }
        val dataShards = 8
        val parityShards = 3
        val lastShardLen = 317

        fun buildDataShard(idx: Int): Pair<ByteArray, Int> {
            val start = idx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
            val shardLen = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, totalLen - start)
            val buf = ByteArray(GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen)
            GamingUdpProtocol.encodeMediaDataHeader(
                out = buf,
                frameSeq = 42L,
                shardIdx = idx,
                dataShards = dataShards,
                parityShards = parityShards,
                codec = W2wProtocol.CODEC_HEVC,
                flags = W2wProtocol.flagsWithRotation(true, 90, gamingMode = true),
                width = 1920,
                height = 1080,
                timestampUs = 987_654_000L,
                shardLen = shardLen
            )
            System.arraycopy(original, start, buf, GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE, shardLen)
            return buf to buf.size
        }

        fun buildParityShard(p: Int): Pair<ByteArray, Int> {
            var maxStripeLen = 0
            var i = p
            while (i < dataShards) {
                val start = i * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                val len = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, totalLen - start)
                if (len > maxStripeLen) maxStripeLen = len
                i += parityShards
            }
            val parityLen = maxOf(maxStripeLen, lastShardLen)
            val buf = ByteArray(GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + parityLen)
            GamingUdpProtocol.encodeFecParityHeader(
                out = buf,
                frameSeq = 42L,
                parityIdx = p,
                dataShards = dataShards,
                parityShards = parityShards,
                parityLen = parityLen,
                lastShardLen = lastShardLen
            )
            i = p
            while (i < dataShards) {
                val start = i * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                val len = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, totalLen - start)
                for (b in 0 until len) {
                    buf[GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + b] =
                        (buf[GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + b].toInt() xor original[start + b].toInt()).toByte()
                }
                i += parityShards
            }
            return buf to buf.size
        }

        // Case 1: Burst loss of 3 consecutive shards (5, 6, 7 - including the shorter last shard 7!)
        val reassembler = GamingFrameReassembler()
        var recovered: W2wProtocol.MediaFrame? = null
        for (i in 0 until 5) {
            val (buf, len) = buildDataShard(i)
            val res = reassembler.pushMediaData(buf, len, currentRttUs = 2_000L)
            assertNull(res.completedFrame)
        }
        for (p in 0 until parityShards) {
            val (buf, len) = buildParityShard(p)
            val res = reassembler.pushFecParity(buf, len, currentRttUs = 2_000L)
            if (res.completedFrame != null) recovered = res.completedFrame
        }

        assertNotNull("Expected 3-shard burst (including shorter last shard) to recover via striped XOR FEC", recovered)
        assertEquals(42L, recovered!!.header.seq)
        assertEquals(W2wProtocol.CODEC_HEVC, recovered.header.codec)
        assertTrue(recovered.header.isKeyframe)
        assertTrue(recovered.header.isGamingMode)
        assertEquals(90, recovered.header.rotationDeg)
        assertEquals(totalLen, recovered.payload.size)
        assertArrayEquals(original, recovered.payload)
        assertEquals(3, reassembler.totalFecRecovered)
    }

    @Test
    fun reassembler_4SlotRingNackWhenLowRttAndIdrWhenHighRtt() {
        val lowRttReassembler = GamingFrameReassembler()
        val shardBuf = ByteArray(GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + 100)
        // Frame 1 missing shard 1
        GamingUdpProtocol.encodeMediaDataHeader(
            shardBuf, frameSeq = 1L, shardIdx = 0, dataShards = 2, parityShards = 0,
            codec = W2wProtocol.CODEC_H264, flags = 0, width = 1280, height = 720,
            timestampUs = 1000L, shardLen = 100
        )
        lowRttReassembler.pushMediaData(shardBuf, shardBuf.size, currentRttUs = 1_500L)

        // Frame 2 arrives while Frame 1 is incomplete & RTT < 4ms -> NACK emitted for Frame 1 shard 1
        GamingUdpProtocol.encodeMediaDataHeader(
            shardBuf, frameSeq = 2L, shardIdx = 0, dataShards = 2, parityShards = 0,
            codec = W2wProtocol.CODEC_H264, flags = 0, width = 1280, height = 720,
            timestampUs = 2000L, shardLen = 100
        )
        val nackRes = lowRttReassembler.pushMediaData(shardBuf, shardBuf.size, currentRttUs = 1_500L)
        assertEquals(1L, nackRes.nackFrameSeq)
        assertEquals(1, nackRes.nackMissingCount)
        assertEquals(1, nackRes.nackMissingIndices!![0])

        // High RTT (>= 4ms): overflow 4-slot ring -> eviction flags needsIdr=true
        val highRttReassembler = GamingFrameReassembler()
        var idrTriggered = false
        for (seq in 10L..15L) {
            GamingUdpProtocol.encodeMediaDataHeader(
                shardBuf, frameSeq = seq, shardIdx = 0, dataShards = 2, parityShards = 0,
                codec = W2wProtocol.CODEC_H264, flags = 0, width = 1280, height = 720,
                timestampUs = seq * 1000L, shardLen = 100
            )
            val res = highRttReassembler.pushMediaData(shardBuf, shardBuf.size, currentRttUs = 12_000L)
            assertEquals(-1L, res.nackFrameSeq)
            if (res.needsIdr) idrTriggered = true
        }
        assertTrue(idrTriggered)
    }

    @Test
    fun wireCodecs_feedbackAndBinaryInputExact24BytesMatchingRust() {
        // FeedbackPacket 24B BE
        val fb = GamingUdpProtocol.FeedbackPacket(
            lastFrameSeq = 0x11223344L,
            echoedTsUs = 0x0102030405060708L,
            recvDeltaUs = -1250,
            lossPermille = 35,
            recvBitrateKbps = 18500L,
            flags = GamingUdpProtocol.FEEDBACK_FLAG_REQUEST_IDR
        )
        val fbBuf = ByteArray(24)
        assertEquals(24, GamingUdpProtocol.encodeFeedback(fbBuf, fb))
        assertEquals(fb, GamingUdpProtocol.decodeFeedback(fbBuf, 24))
        assertTrue(fb.requestsIdr)

        // All 4 W2I 24B binary input variants
        val tracker = SixKroKeyTracker()
        tracker.onKey(0x1A, true) // W
        val kro = tracker.onKey(0x04, true) // A
        assertEquals(2, kro.activeCount)

        val events = listOf(
            GamingUdpProtocol.BinaryInputEvent.MouseRel(
                inputSeq = 101L, tsUsLow = 5000L, dx = -42, dy = 19,
                buttonsMask = 0x01, changedMask = 0x01, wheelV = 120, wheelH = -60
            ),
            GamingUdpProtocol.BinaryInputEvent.MouseAbs(
                inputSeq = 102L, tsUsLow = 6000L, xU16 = 32768, yU16 = 65535,
                action = 1, button = 0, wheelV = 0
            ),
            GamingUdpProtocol.BinaryInputEvent.KeyScan(
                inputSeq = 103L, tsUsLow = 7000L, hidUsage = 0x04, pressed = true,
                modifiers = W2wProtocol.MOD_SHIFT, activeCount = kro.activeCount, activeKeys = kro.activeKeys
            ),
            GamingUdpProtocol.BinaryInputEvent.GamepadState(
                inputSeq = 104L, tsUsLow = 8000L, buttons = 0x00FF, lt = 200, rt = 255,
                lx = -12000, ly = 12000, rx = 300, ry = -300
            )
        )
        val inBuf = ByteArray(24)
        for (evt in events) {
            val opcode = GamingUdpProtocol.encodeBinaryInput(inBuf, evt)
            val decoded = GamingUdpProtocol.decodeBinaryInput(opcode, inBuf, 24)
            assertEquals(evt, decoded)
        }
    }

    @Test
    fun retransmitRing_storesAndResendsRequestedShard() {
        val ring = GamingRetransmitRing()
        val payload = ByteArray(GamingUdpProtocol.MAX_SHARD_PAYLOAD * 2 + 50) { (it and 0xFF).toByte() }
        ring.store(
            frameSeq = 77L,
            codec = W2wProtocol.CODEC_HEVC,
            flags = W2wProtocol.FLAG_KEYFRAME,
            width = 1920,
            height = 1080,
            timestampUs = 55_000L,
            dataShards = 3,
            parityShards = 1,
            payload = payload,
            payloadLen = payload.size
        )
        val out = ByteArray(1280)
        val len = ring.writeShardPlaintext(77L, 2, out)
        assertEquals(GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + 50, len)
        assertEquals(77L, GamingUdpProtocol.getU32Long(out, 0))
        assertEquals(2, GamingUdpProtocol.getU16(out, 4))
        assertEquals(50, GamingUdpProtocol.getU16(out, 24))
        assertArrayEquals(
            payload.copyOfRange(GamingUdpProtocol.MAX_SHARD_PAYLOAD * 2, payload.size),
            out.copyOfRange(GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE, len)
        )
    }

    @Test
    fun loopbackUdpTransport_probeMediaFrameAndBinaryInputRoundTrip() = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        val hostUdp = GamingUdpTransport(isHost = true)
        val ctrlUdp = GamingUdpTransport(isHost = false)
        try {
            val localhost = InetAddress.getLoopbackAddress()
            hostUdp.configurePeer(localhost, ctrlUdp.localPort, ctrlUdp.localKeyPair.pubkeySec1B64, "7392")
            ctrlUdp.configurePeer(localhost, hostUdp.localPort, hostUdp.localKeyPair.pubkeySec1B64, "7392")

            val frameLatch = CountDownLatch(1)
            val receivedFrame = AtomicReference<W2wProtocol.MediaFrame?>(null)
            val inputLatch = CountDownLatch(1)
            val receivedInput = AtomicReference<GamingUdpProtocol.BinaryInputEvent?>(null)

            hostUdp.startLoops(
                scope = scope,
                onBinaryInput = { evt ->
                    receivedInput.set(evt)
                    inputLatch.countDown()
                }
            )
            ctrlUdp.startLoops(
                scope = scope,
                onMediaFrame = { frame ->
                    receivedFrame.set(frame)
                    frameLatch.countDown()
                }
            )

            assertTrue("Loopback UDP probe should succeed within 250ms", ctrlUdp.probeReachability(250L))
            assertTrue(hostUdp.isActiveAndVerified)
            assertTrue(ctrlUdp.isActiveAndVerified)

            // Send multi-shard HEVC frame Host -> Controller over encrypted W2U + FEC
            val payload = ByteArray(4096) { ((it * 13 + 5) and 0xFF).toByte() }
            val frame = W2wProtocol.MediaFrame(
                header = W2wProtocol.MediaFrameHeader(
                    codec = W2wProtocol.CODEC_HEVC,
                    flags = W2wProtocol.flagsWithRotation(true, 0, gamingMode = true),
                    width = 1920,
                    height = 1080,
                    seq = 1L,
                    timestampMs = 12345L,
                    payloadLen = payload.size
                ),
                payload = payload
            )
            assertTrue(hostUdp.sendMediaFrame(frame))
            assertTrue("Controller should receive encrypted W2U MediaFrame", frameLatch.await(1, TimeUnit.SECONDS))
            val got = receivedFrame.get()
            assertNotNull(got)
            assertEquals(W2wProtocol.CODEC_HEVC, got!!.header.codec)
            assertArrayEquals(payload, got.payload)

            // Send W2I MouseRel Controller -> Host
            assertTrue(ctrlUdp.sendMouseRel(dx = -25, dy = 14, buttonsMask = 0x01, changedMask = 0x01))
            assertTrue("Host should receive encrypted W2I MouseRel", inputLatch.await(1, TimeUnit.SECONDS))
            val gotInput = receivedInput.get() as? GamingUdpProtocol.BinaryInputEvent.MouseRel
            assertNotNull(gotInput)
            assertEquals(-25, gotInput!!.dx)
            assertEquals(14, gotInput.dy)
            assertEquals(0x01, gotInput.buttonsMask)
            assertNotEquals(0L, gotInput.inputSeq)
        } finally {
            hostUdp.close()
            ctrlUdp.close()
            scope.cancel()
        }
    }
}
