package com.w2w.app

import com.w2w.app.host.HostTcpAcceptor
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.DirectStreamAead
import com.w2w.app.network.DirectStreamAeadException
import com.w2w.app.network.GamingCrypto
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.P2pSession
import com.w2w.app.network.P2pTransport
import com.w2w.app.protocol.AudioCodec
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.AudioFrameHeader
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.IceCandidateInfo
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.MediaFrameHeader
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.charset.StandardCharsets
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

class DirectStreamAeadTest {

    private fun hexToBytes(hex: String): ByteArray {
        val clean = hex.trim()
        return ByteArray(clean.length / 2) { i ->
            clean.substring(i * 2, i * 2 + 2).toInt(16).toByte()
        }
    }

    private fun bytesToHex(bytes: ByteArray): String =
        bytes.joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    @Test
    fun rustCrossLanguageGoldenVector_matchesDirectStreamWeAeadByteForByte() {
        val hostPub = hexToBytes(
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296" +
                "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
        )
        val ctrlPub = hexToBytes(
            "047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978" +
                "07775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1"
        )
        // Scalar 1 * (Scalar 2 * G) = 2*G -> X coordinate equals ctrlPub[1..33]
        val shared32 = hexToBytes(
            "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"
        )
        val hostNonce = hexToBytes("a0a1a2a3a4a5a6a7a8a9aaabacadaeaf")
        val ctrlNonce = hexToBytes("101112131415161718191a1b1c1d1e1f")
        val hostCaps = 0x007fffff
        val ctrlCaps = 0x001a247f

        val hostHello = DirectStreamAead.Hello(1, true, hostCaps, hostPub, hostNonce)
        val ctrlHello = DirectStreamAead.Hello(1, false, ctrlCaps, ctrlPub, ctrlNonce)

        assertEquals(
            "57450101007fffff046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5a0a1a2a3a4a5a6a7a8a9aaabacadaeaf",
            bytesToHex(hostHello.encode())
        )
        assertEquals(
            "57450100001a247f047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc4766997807775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1101112131415161718191a1b1c1d1e1f",
            bytesToHex(ctrlHello.encode())
        )

        val transcript = DirectStreamAead.computeTranscript(
            hostCaps = hostCaps,
            ctrlCaps = ctrlCaps,
            hostPub65 = hostPub,
            ctrlPub65 = ctrlPub,
            ctrlNonce16 = ctrlNonce,
            hostNonce16 = hostNonce
        )
        assertEquals(
            "f0a3b0af998058f9be1ba957c1f3d6847bd1aeb97a2334cbe76f3a9b653ac9ed",
            bytesToHex(transcript)
        )
        assertEquals("9439", DirectStreamAead.deriveSas4FromTranscript(transcript))

        val keys = DirectStreamAead.deriveKeysFromSharedSecret(shared32, transcript)
        val okm = keys.hostToCtrlKey + keys.hostToCtrlSalt + keys.ctrlToHostKey + keys.ctrlToHostSalt
        assertEquals(
            "4b220ab1b202533759da1e3885e4d9ae2bc6e5e1ebc4fbf1bedc2880dc1d42576668c9a1241ad59a",
            bytesToHex(okm)
        )

        // First sealed Host->Ctrl Control record (seq=0, pt="hello from host over WE AEAD", 52B)
        val hostChannel = DirectStreamAead.Channel(
            txKeyBytes = keys.hostToCtrlKey,
            txSalt4 = keys.hostToCtrlSalt,
            rxKeyBytes = keys.ctrlToHostKey,
            rxSalt4 = keys.ctrlToHostSalt
        )
        val ctrlChannel = DirectStreamAead.Channel(
            txKeyBytes = keys.ctrlToHostKey,
            txSalt4 = keys.ctrlToHostSalt,
            rxKeyBytes = keys.hostToCtrlKey,
            rxSalt4 = keys.hostToCtrlSalt
        )
        val pt = "hello from host over WE AEAD".toByteArray(StandardCharsets.UTF_8)
        val wireOut = ByteArrayOutputStream()
        hostChannel.writeMessage(wireOut, DirectStreamAead.REC_TYPE_CONTROL, pt)
        val sealedBytes = wireOut.toByteArray()
        assertEquals(52, sealedBytes.size)
        val expectedSealedHex =
            "57450100001c00000caed939e33620113ba6e9b9f1fb75f67bf7d5f808ebd98c1e06dbc45dae43db92d9d7ed6981dff208d3fde5"
        assertEquals(expectedSealedHex, bytesToHex(sealedBytes))

        // And Controller decrypts exact Rust golden wire record back to original plaintext
        val opened = ctrlChannel.readMessage(DataInputStream(ByteArrayInputStream(hexToBytes(expectedSealedHex))))
        assertEquals(DirectStreamAead.REC_TYPE_CONTROL, opened.recordType)
        assertArrayEquals(pt, opened.payload)
    }

    @Test
    fun hello89Bytes_exactWireLayoutAndDeterministicTranscriptVector() {
        val hostPub = hexToBytes(
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296" +
                "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
        )
        val ctrlPub = hexToBytes(
            "047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978" +
                "07775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1"
        )
        val shared32 = hexToBytes(
            "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"
        )
        val ctrlNonce = hexToBytes("000102030405060708090a0b0c0d0e0f")
        val hostNonce = hexToBytes("101112131415161718191a1b1c1d1e1f")

        val hostCaps = W2wProtocol.CAP_TCP_AEAD or W2wProtocol.CAP_AUDIO or W2wProtocol.CAP_UDP_MEDIA
        val ctrlCaps = W2wProtocol.CAP_TCP_AEAD or W2wProtocol.CAP_AUDIO or W2wProtocol.CAP_STAGE_TELEMETRY

        val hostHello = DirectStreamAead.Hello(
            version = DirectStreamAead.VERSION,
            senderIsHost = true,
            caps = hostCaps,
            pubSec1 = hostPub,
            nonce = hostNonce
        )
        val wireHello = hostHello.encode()
        assertEquals(89, wireHello.size)
        assertEquals('W'.code.toByte(), wireHello[0])
        assertEquals('E'.code.toByte(), wireHello[1])
        assertEquals(1.toByte(), wireHello[2])
        assertEquals(DirectStreamAead.FLAG_SENDER_IS_HOST.toByte(), wireHello[3])
        assertEquals(hostHello, DirectStreamAead.Hello.decode(wireHello))

        val transcript = DirectStreamAead.computeTranscript(
            hostCaps = hostCaps,
            ctrlCaps = ctrlCaps,
            hostPub65 = hostPub,
            ctrlPub65 = ctrlPub,
            ctrlNonce16 = ctrlNonce,
            hostNonce16 = hostNonce
        )
        assertEquals(32, transcript.size)
        val sas4 = DirectStreamAead.deriveSas4FromTranscript(transcript)
        assertEquals(4, sas4.length)
        assertTrue(sas4.all(Char::isDigit))

        val keys = DirectStreamAead.deriveKeysFromSharedSecret(shared32, transcript)
        assertEquals(16, keys.hostToCtrlKey.size)
        assertEquals(4, keys.hostToCtrlSalt.size)
        assertEquals(16, keys.ctrlToHostKey.size)
        assertEquals(4, keys.ctrlToHostSalt.size)
        assertFalse(keys.hostToCtrlKey.contentEquals(keys.ctrlToHostKey))

        // Print deterministic golden vector for cross-language Rust verification
        val okmHex = bytesToHex(
            keys.hostToCtrlKey + keys.hostToCtrlSalt + keys.ctrlToHostKey + keys.ctrlToHostSalt
        )
        println("WE_GOLDEN_TRANSCRIPT=${bytesToHex(transcript)}")
        println("WE_GOLDEN_SAS4=$sas4")
        println("WE_GOLDEN_OKM40=$okmHex")

        // Verify MITM stripping a single capability bit alters BOTH Transcript SAS and derived keys!
        val strippedTranscript = DirectStreamAead.computeTranscript(
            hostCaps = hostCaps,
            ctrlCaps = ctrlCaps and W2wProtocol.CAP_STAGE_TELEMETRY.inv(),
            hostPub65 = hostPub,
            ctrlPub65 = ctrlPub,
            ctrlNonce16 = ctrlNonce,
            hostNonce16 = hostNonce
        )
        assertFalse(transcript.contentEquals(strippedTranscript))
        val strippedKeys = DirectStreamAead.deriveKeysFromSharedSecret(shared32, strippedTranscript)
        assertFalse(keys.hostToCtrlKey.contentEquals(strippedKeys.hostToCtrlKey))
        assertFalse(keys.ctrlToHostKey.contentEquals(strippedKeys.ctrlToHostKey))
    }

    @Test
    fun mitmCapStrip_breaksSasAndGcmDecryption() {
        val hostKp = GamingCrypto.generateEphemeralKeyPair()
        val ctrlKp = GamingCrypto.generateEphemeralKeyPair()
        val hostNonce = DirectStreamAead.randomHelloNonce()
        val ctrlNonce = DirectStreamAead.randomHelloNonce()
        val hostCaps = W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true)
        val ctrlCaps = W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true)

        // Controller sends authentic Hello; MITM strips CAP_CODEC_HEVC before Host receives it
        val ctrlHelloWire = DirectStreamAead.Hello(1, false, ctrlCaps, ctrlKp.pubkeySec1, ctrlNonce).encode()
        val tamperedCtrlHello = DirectStreamAead.Hello(
            1, false, ctrlCaps and W2wProtocol.CAP_CODEC_HEVC.inv(), ctrlKp.pubkeySec1, ctrlNonce
        ).encode()
        val hostHelloWire = DirectStreamAead.Hello(1, true, hostCaps, hostKp.pubkeySec1, hostNonce).encode()

        val hostHs = DirectStreamAead.performHandshake(
            input = ByteArrayInputStream(tamperedCtrlHello),
            output = ByteArrayOutputStream(),
            isHost = true,
            localCaps = hostCaps,
            localKeyPair = hostKp,
            localNonce = hostNonce
        )
        val ctrlHs = DirectStreamAead.performHandshake(
            input = ByteArrayInputStream(hostHelloWire),
            output = ByteArrayOutputStream(),
            isHost = false,
            localCaps = ctrlCaps,
            localKeyPair = ctrlKp,
            localNonce = ctrlNonce
        )

        assertFalse("Transcript MUST differ under MITM cap-strip", hostHs.transcript.contentEquals(ctrlHs.transcript))
        assertNotEquals("Negotiated caps differ due to MITM", hostHs.negotiatedCaps, ctrlHs.negotiatedCaps)

        // Controller seals a record under its authentic transcript keys; Host MUST reject GCM tag!
        val wireOut = ByteArrayOutputStream()
        ctrlHs.channel.writeMessage(wireOut, DirectStreamAead.REC_TYPE_CONTROL, """{"type":"request_keyframe"}""".toByteArray())
        try {
            hostHs.channel.readMessage(DataInputStream(ByteArrayInputStream(wireOut.toByteArray())))
            fail("Expected AES-128-GCM auth failure when peer caps were tampered by MITM")
        } catch (e: DirectStreamAeadException) {
            assertTrue(e.message!!.contains("authentication failed"))
        }
        assertEquals(89, ctrlHelloWire.size)
    }

    @Test
    fun chunk32KiB_controlAndAudioPreemptMidVideoFrameAndReassembleCleanly() {
        val hostKp = GamingCrypto.generateEphemeralKeyPair()
        val ctrlKp = GamingCrypto.generateEphemeralKeyPair()
        val hostNonce = DirectStreamAead.randomHelloNonce()
        val ctrlNonce = DirectStreamAead.randomHelloNonce()
        val caps = W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true)

        val hostHello = DirectStreamAead.Hello(1, true, caps, hostKp.pubkeySec1, hostNonce).encode()
        val ctrlHello = DirectStreamAead.Hello(1, false, caps, ctrlKp.pubkeySec1, ctrlNonce).encode()

        val hostHs = DirectStreamAead.performHandshake(
            ByteArrayInputStream(ctrlHello), ByteArrayOutputStream(), isHost = true,
            localCaps = caps, localKeyPair = hostKp, localNonce = hostNonce
        )
        val ctrlHs = DirectStreamAead.performHandshake(
            ByteArrayInputStream(hostHello), ByteArrayOutputStream(), isHost = false,
            localCaps = caps, localKeyPair = ctrlKp, localNonce = ctrlNonce
        )
        assertEquals(hostHs.sas4, ctrlHs.sas4)

        // Build a 100 KiB video frame (4 chunks: 32KiB + 32KiB + 32KiB + remainder)
        val videoBytes = ByteArray(100_000) { ((it * 31 + 7) and 0xFF).toByte() }
        val ctrlPayload = ControlMessage.Ping(seq = 77L, sentMs = 123456L).toJsonString().toByteArray(StandardCharsets.UTF_8)
        val audioPayload = AudioFrame(
            AudioFrameHeader(AudioCodec.ADPCM.code, 2, 48_000, 240, 9L, 999L, 247),
            ByteArray(247) { 0x5A }
        ).encode()

        val wire = ByteArrayOutputStream()
        // Video chunk 0 (32 KiB, MORE_FRAGMENTS=true)
        hostHs.channel.writeRecord(wire, DirectStreamAead.REC_TYPE_MEDIA, true, videoBytes, 0, 32_768)
        // Control preempts between video chunks!
        hostHs.channel.writeMessage(wire, DirectStreamAead.REC_TYPE_CONTROL, ctrlPayload)
        // Video chunk 1 (32 KiB, MORE_FRAGMENTS=true)
        hostHs.channel.writeRecord(wire, DirectStreamAead.REC_TYPE_MEDIA, true, videoBytes, 32_768, 32_768)
        // Audio preempts between video chunks!
        hostHs.channel.writeMessage(wire, DirectStreamAead.REC_TYPE_AUDIO, audioPayload)
        // Video chunk 2 (32 KiB, MORE_FRAGMENTS=true)
        hostHs.channel.writeRecord(wire, DirectStreamAead.REC_TYPE_MEDIA, true, videoBytes, 65_536, 32_768)
        // Video chunk 3 (remaining 1696 bytes, MORE_FRAGMENTS=false)
        hostHs.channel.writeRecord(wire, DirectStreamAead.REC_TYPE_MEDIA, false, videoBytes, 98_304, videoBytes.size - 98_304)

        val rx = DataInputStream(ByteArrayInputStream(wire.toByteArray()))
        val msg0 = ctrlHs.channel.readMessage(rx)
        assertEquals(DirectStreamAead.REC_TYPE_CONTROL, msg0.recordType)
        assertArrayEquals(ctrlPayload, msg0.payload)

        val msg1 = ctrlHs.channel.readMessage(rx)
        assertEquals(DirectStreamAead.REC_TYPE_AUDIO, msg1.recordType)
        assertArrayEquals(audioPayload, msg1.payload)

        val msg2 = ctrlHs.channel.readMessage(rx)
        assertEquals(DirectStreamAead.REC_TYPE_MEDIA, msg2.recordType)
        assertArrayEquals(videoBytes, msg2.payload)
    }

    @Test
    fun reassemblyCap_rejectsVideoOver32MiB() {
        val key = ByteArray(16) { 0x11 }
        val salt = ByteArray(4) { 0x22 }
        val tx = DirectStreamAead.Channel(key, salt, key, salt)
        val rx = DirectStreamAead.Channel(key, salt, key, salt)

        val chunk = ByteArray(DirectStreamAead.MAX_RECORD_PLAINTEXT) { 0x33 }
        val wire = ByteArrayOutputStream()
        // 1024 chunks * 32 KiB = exact 32 MiB; 1025th chunk (even 1 byte) MUST be rejected!
        for (i in 0 until 1024) {
            tx.writeRecord(wire, DirectStreamAead.REC_TYPE_MEDIA, true, chunk, 0, chunk.size, flush = false)
        }
        tx.writeRecord(wire, DirectStreamAead.REC_TYPE_MEDIA, false, chunk, 0, 1, flush = true)

        try {
            rx.readMessage(DataInputStream(ByteArrayInputStream(wire.toByteArray())))
            fail("Expected DirectStreamAeadException when fragmented video exceeds 32 MiB")
        } catch (e: DirectStreamAeadException) {
            assertTrue(e.message!!.contains("reassembly cap exceeded"))
        }
    }

    @Test
    fun failClosed_hostRejectsPlaintextWkAndControllerRejectsPlaintextHostByDefault() {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        val attached = AtomicReference<P2pSession?>(null)
        val acceptor = HostTcpAcceptor(
            scope = scope,
            localCapsProvider = { W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true) }
        ) { session ->
            attached.set(session)
            true
        }
        val port = acceptor.start(0)
        try {
            assertFalse("HostTcpAcceptor must default to fail-closed (allowLegacyPlaintext=false)", acceptor.allowLegacyPlaintext)

            // 1. Plaintext "WK" client sent to fail-closed Host MUST be closed without attaching session
            Socket("127.0.0.1", port).use { sock ->
                sock.soTimeout = 1500
                val out = sock.getOutputStream()
                val ctrlBytes = """{"type":"request_keyframe"}""".toByteArray(StandardCharsets.UTF_8)
                out.write(byteArrayOf('W'.code.toByte(), 'K'.code.toByte(), 0, 0, 0, ctrlBytes.size.toByte()))
                out.write(ctrlBytes)
                out.flush()
                val eof = sock.getInputStream().read()
                assertEquals("Fail-closed Host must close legacy WK socket", -1, eof)
            }
            assertEquals(null, attached.get())

            // 2. Controller fail-closed connectToTarget against a plaintext server MUST fail!
            val dummyPlainServer = ServerSocket(0)
            val exec = Executors.newSingleThreadExecutor()
            try {
                exec.submit {
                    runCatching {
                        dummyPlainServer.accept().use { client ->
                            client.getOutputStream().write(byteArrayOf('W'.code.toByte(), 'K'.code.toByte(), 0, 0, 0, 2, '{'.code.toByte(), '}'.code.toByte()))
                            client.getOutputStream().flush()
                        }
                    }
                }
                val profile = LocalNetworkProfile(
                    isWifi = true, isCellular = false, hasOverlay = false,
                    overlayIps = emptyList(), lanIps = listOf("127.0.0.1"),
                    globalIpv6s = emptyList(), interfaces = emptyList(),
                    preferredChannel = ChannelKind.LAN, summaryLabel = "LAN", yellowCardWarning = null
                )
                val res = P2pTransport.connectToTarget(
                    candidates = listOf(IceCandidateInfo("127.0.0.1", dummyPlainServer.localPort, "lan")),
                    localProfile = profile,
                    timeoutMs = 1500,
                    allowLegacyPlaintext = false,
                    localCaps = W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true),
                    enableUsbReverseDial = false
                )
                assertTrue("Controller must fail-closed when peer sends WK instead of WE", res.isFailure)
            } finally {
                runCatching { dummyPlainServer.close() }
                exec.shutdownNow()
            }
        } finally {
            acceptor.stop()
            scope.cancel()
        }
    }

    @Test
    fun rolePreservingUsbReverseDial_preservesHostControllerRolesAndTranscriptSas() {
        val listener = ServerSocket().apply {
            reuseAddress = true
            bind(InetSocketAddress("127.0.0.1", 0))
        }
        val caps = W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true)
        val exec = Executors.newSingleThreadExecutor()
        val ctrlSessionRef = AtomicReference<P2pSession?>(null)
        val latch = CountDownLatch(1)
        try {
            exec.submit {
                val res = P2pTransport.acceptReverseDialAsController(listener, localCaps = caps, timeoutMs = 2000)
                ctrlSessionRef.set(res.getOrNull())
                latch.countDown()
            }

            val hostRes = P2pTransport.dialReverseAsHost("127.0.0.1", listener.localPort, localCaps = caps, timeoutMs = 2000)
            assertTrue("Host reverse-dial must succeed", hostRes.isSuccess)
            assertTrue("Controller accept must finish", latch.await(2, TimeUnit.SECONDS))

            val hostSession = hostRes.getOrThrow()
            val ctrlSession = ctrlSessionRef.get()
            assertNotNull(ctrlSession)
            try {
                assertTrue(hostSession.isEncrypted)
                assertTrue(ctrlSession!!.isEncrypted)
                assertEquals(ChannelKind.WIRED_USB, hostSession.channelKind)
                assertEquals(ChannelKind.WIRED_USB, ctrlSession.channelKind)
                assertNotNull(hostSession.transportSasCode)
                assertEquals(
                    "Host and Controller MUST derive identical 4-digit Transcript SAS in reverse-dial",
                    hostSession.transportSasCode,
                    ctrlSession.transportSasCode
                )

                // Verify encrypted round-trip MediaFrame over reverse-dialed WE session
                val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
                val frameLatch = CountDownLatch(1)
                val gotFrame = AtomicReference<MediaFrame?>(null)
                ctrlSession.startLoops(
                    scope = scope,
                    onControl = {},
                    onMediaFrame = { mf -> gotFrame.set(mf); frameLatch.countDown() },
                    onRttUpdated = {},
                    onDisconnected = {}
                )
                val payload = ByteArray(40_000) { (it and 0xFF).toByte() }
                val mf = MediaFrame(
                    MediaFrameHeader(W2wProtocol.CODEC_H264, W2wProtocol.FLAG_KEYFRAME, 1920, 1080, 1L, 100L, payload.size),
                    payload
                )
                assertTrue(hostSession.sendMediaFrame(mf))
                assertTrue(frameLatch.await(2, TimeUnit.SECONDS))
                assertEquals(mf, gotFrame.get())
                scope.cancel()
            } finally {
                hostSession.close()
                ctrlSession?.close()
            }
        } finally {
            runCatching { listener.close() }
            exec.shutdownNow()
        }
    }
}
