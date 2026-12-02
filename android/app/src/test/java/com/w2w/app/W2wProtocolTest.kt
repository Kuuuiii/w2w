package com.w2w.app

import com.w2w.app.network.ChannelKind
import com.w2w.app.network.OverlayScanner
import com.w2w.app.network.ScannedInterface
import com.w2w.app.protocol.AudioCodec
import com.w2w.app.protocol.CompactSignal
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.DiagnosticSeverity
import com.w2w.app.protocol.IceCandidateInfo
import com.w2w.app.protocol.LanBeacon
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.MediaFrameHeader
import com.w2w.app.protocol.NavActionType
import com.w2w.app.protocol.PointerAction
import com.w2w.app.protocol.SdpMin
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wNative
import com.w2w.app.protocol.W2wProtocol
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.net.InetAddress
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.zip.Deflater

class W2wProtocolTest {

    @Test
    fun lanBeacon_roundTripAndListenPortCompat() {
        val original = LanBeacon(
            v = 1,
            deviceId = "dev-android-01",
            deviceName = "Pixel 9",
            platform = W2wProtocol.PLATFORM_ANDROID,
            signalPort = 47821,
            hostReady = true,
            overlayIps = listOf("100.88.1.2", "fd7a:115c:a1e0::12"),
            pubkeyFp = "abcdef0123456789"
        )
        val json = original.toJsonString()
        val parsed = LanBeacon.fromJsonString(json)
        assertEquals(original, parsed)

        val legacyJson = """{"v":1,"device_id":"win-1","device_name":"Workstation","platform":"windows","listen_port":49000,"host_ready":true,"overlay_ips":["100.64.0.9"]}"""
        val legacy = LanBeacon.fromJsonString(legacyJson)
        assertEquals("win-1", legacy.deviceId)
        assertEquals("windows", legacy.platform)
        assertEquals(49000, legacy.signalPort)
        assertEquals(listOf("100.64.0.9"), legacy.overlayIps)
    }

    @Test
    fun offlineCode_roundTripRustSdpAndZlibFallback() {
        val signal = CompactSignal(
            role = "offer",
            sessionId = "sess9988",
            deviceName = "Galaxy S25",
            platform = W2wProtocol.PLATFORM_ANDROID,
            sasNonce = "4291",
            sdpMin = SdpMin(
                iceUfrag = "ufrag1",
                icePwd = "pwd1234567890",
                dtlsFingerprint = "sha256:deadbeef",
                candidates = listOf(
                    IceCandidateInfo("100.100.1.5", 47821, "overlay", "tcp"),
                    IceCandidateInfo("192.168.1.20", 47821, "lan", "tcp")
                )
            )
        )

        val code = W2wProtocol.encodeOfflineCode(signal)
        assertTrue(code.startsWith("w2w1:"))
        assertFalse(code.contains("="))
        val decoded = W2wProtocol.decodeOfflineCode(code)
        assertEquals(signal.sessionId, decoded.sessionId)
        assertEquals(signal.sdpMin, decoded.sdpMin)

        val rustSdp = """
            v=0
            a=ice-ufrag:rustufrag
            a=ice-pwd:rustpassword123456
            a=fingerprint:sha-256 AA:BB:CC
            a=candidate:1 1 udp 2122260223 100.90.1.10 51234 typ host
            a=candidate:2 1 udp 2122194687 192.168.50.8 51234 typ host
        """.trimIndent()
        val rustSignal = CompactSignal(
            role = "offer",
            sessionId = "rust-sess",
            deviceName = "WinPC",
            platform = "windows",
            sasNonce = "nonceA",
            sdpMin = SdpMin("", "", "", emptyList()),
            rawSdpOrOffer = rustSdp
        )
        val rustCode = W2wProtocol.encodeOfflineCode(rustSignal)
        val decodedRust = W2wProtocol.decodeOfflineCode(rustCode)
        assertEquals("rustufrag", decodedRust.sdpMin.iceUfrag)
        assertEquals(2, decodedRust.sdpMin.candidates.size)
        assertEquals("overlay", decodedRust.sdpMin.candidates[0].kind)
        assertEquals("100.90.1.10", decodedRust.sdpMin.candidates[0].ip)
        assertEquals(51234, decodedRust.sdpMin.candidates[0].port)

        // Verify zlib-wrapped deflate fallback (nowrap = false)
        val rawBytes = signal.toJsonString().toByteArray(StandardCharsets.UTF_8)
        val zlibDeflater = Deflater(Deflater.DEFAULT_COMPRESSION, false)
        zlibDeflater.setInput(rawBytes)
        zlibDeflater.finish()
        val bos = ByteArrayOutputStream()
        val buf = ByteArray(512)
        while (!zlibDeflater.finished()) {
            val n = zlibDeflater.deflate(buf)
            if (n <= 0) break
            bos.write(buf, 0, n)
        }
        zlibDeflater.end()
        val zlibCode = "w2w1:" + Base64.getUrlEncoder().withoutPadding().encodeToString(bos.toByteArray())
        assertEquals(signal.sdpMin, W2wProtocol.decodeOfflineCode(zlibCode).sdpMin)
    }

    @Test
    fun mediaFrameHeader_exactBigEndian24Bytes() {
        val payload = byteArrayOf(0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E)
        val header = MediaFrameHeader(
            codec = W2wProtocol.CODEC_H264,
            flags = W2wProtocol.FLAG_KEYFRAME,
            width = 1920,
            height = 1080,
            seq = 0x01020304L,
            timestampMs = 0x0000018E12345678L,
            payloadLen = payload.size
        )
        val frame = MediaFrame(header, payload)
        val encoded = frame.encode()

        assertEquals(24 + payload.size, encoded.size)
        assertEquals('W'.code.toByte(), encoded[0])
        assertEquals('2'.code.toByte(), encoded[1])
        assertEquals(1.toByte(), encoded[2])
        assertEquals(1.toByte(), encoded[3])
        assertEquals(0x07.toByte(), encoded[4])
        assertEquals(0x80.toByte(), encoded[5])
        assertEquals(0x04.toByte(), encoded[6])
        assertEquals(0x38.toByte(), encoded[7])
        assertArrayEquals(byteArrayOf(0x01, 0x02, 0x03, 0x04), encoded.copyOfRange(8, 12))
        assertArrayEquals(byteArrayOf(0x00, 0x00, 0x00, 0x08), encoded.copyOfRange(20, 24))

        val decoded = MediaFrame.decode(encoded)
        assertEquals(frame, decoded)
        assertTrue(decoded.header.isKeyframe)
        assertEquals(0, decoded.header.rotationDeg)
    }

    @Test
    fun mediaFrameHeader_rotationBitsPreserveKeyframeFlag() {
        for (deg in listOf(0, 90, 180, 270)) {
            val keyFlags = W2wProtocol.flagsWithRotation(keyframe = true, rotationDeg = deg, gamingMode = true)
            val keyHeader = MediaFrameHeader(
                codec = W2wProtocol.CODEC_HEVC,
                flags = keyFlags,
                width = 1280,
                height = 720,
                seq = 1L,
                timestampMs = 100L,
                payloadLen = 4
            )
            val decodedKey = MediaFrameHeader.decode(keyHeader.encode(), 0)
            assertTrue(decodedKey.isKeyframe)
            assertTrue(decodedKey.isGamingMode)
            assertEquals(VideoCodec.HEVC, decodedKey.videoCodec)
            assertEquals(deg, decodedKey.rotationDeg)

            val deltaFlags = W2wProtocol.flagsWithRotation(keyframe = false, rotationDeg = deg, gamingMode = false)
            val deltaHeader = keyHeader.copy(codec = W2wProtocol.CODEC_H264, flags = deltaFlags)
            val decodedDelta = MediaFrameHeader.decode(deltaHeader.encode(), 0)
            assertFalse(decodedDelta.isKeyframe)
            assertFalse(decodedDelta.isGamingMode)
            assertEquals(VideoCodec.H264, decodedDelta.videoCodec)
            assertEquals(deg, decodedDelta.rotationDeg)
        }
    }

    @Test
    fun controlMessages_allVariantsRoundTripAndUnknownTypeTolerated() {
        assertEquals(1, W2wProtocol.CAP_KEYFRAME_REQUEST)
        assertEquals(2, W2wProtocol.CAP_DISPLAY_INFO)
        assertEquals(4, W2wProtocol.CAP_LOW_LATENCY)
        assertEquals(8, W2wProtocol.CAP_UDP_MEDIA)
        assertEquals(16, W2wProtocol.CAP_BINARY_INPUT)
        assertEquals(32, W2wProtocol.CAP_FEC)
        assertEquals(64, W2wProtocol.CAP_GAMING_240HZ)
        assertEquals(128, W2wProtocol.CAP_CODEC_HEVC)
        assertEquals(256, W2wProtocol.CAP_INTRA_REFRESH)
        assertEquals(512, W2wProtocol.CAP_HDR10)
        assertEquals(1024, W2wProtocol.CAP_AUDIO)
        assertEquals(0xFF or W2wProtocol.CAP_AUDIO, W2wProtocol.LOCAL_CAPABILITIES)
        assertEquals(4, VideoCodec.HEVC.code)
        assertEquals(5, VideoCodec.AV1.code)
        assertEquals(0x08, W2wProtocol.FRAME_FLAG_GAMING_MODE)

        val messages = listOf(
            ControlMessage.AuthRequest("MacBook Pro", "macos", "7392", caps = W2wProtocol.LOCAL_CAPABILITIES),
            ControlMessage.AuthDecision(true, null, caps = W2wProtocol.LOCAL_CAPABILITIES),
            ControlMessage.AuthDecision(false, "user_rejected", caps = 0),
            ControlMessage.PointerEvent(PointerAction.DOWN, 0.25f, 0.75f, W2wProtocol.BUTTON_LEFT, 0f),
            ControlMessage.PointerEvent(PointerAction.SCROLL, 0.5f, 0.5f, W2wProtocol.BUTTON_LEFT, -2.5f),
            ControlMessage.KeyEvent(65, true, W2wProtocol.MOD_CTRL),
            ControlMessage.AndroidNavAction(NavActionType.RECENTS),
            ControlMessage.Ping(42L, 1700000001234L),
            ControlMessage.Pong(42L, 1700000001234L),
            ControlMessage.Disconnect("normal"),
            ControlMessage.FrameAck(99L, 1700000009999L),
            ControlMessage.RequestKeyframe,
            ControlMessage.DisplayInfo(1080, 2400, 90, 0.05f, 0.1f, 0.95f, 0.9f),
            ControlMessage.DisplayCapabilities(1264, 2780, 144, supportsHevc = true, supportsHdr10 = true),
            ControlMessage.GamingChannelOffer(51234, "BAECAwQ=", VideoCodec.HEVC, 144, 20000, true),
            ControlMessage.GamingChannelAccept(51235, "BAUGBwg=", VideoCodec.HEVC, 144, true),
            ControlMessage.GamingModeConfig(true, 165, 25000, VideoCodec.HEVC),
            ControlMessage.AudioConfig(true, 48000, 2, AudioCodec.ADPCM, 10),
            ControlMessage.AudioConfig(false, 44100, 1, AudioCodec.PCM16, 20),
            ControlMessage.AudioConfig(true, 48000, 2, AudioCodec.OPUS, 10)
        )

        for (msg in messages) {
            val encoded = msg.toJsonString()
            val decoded = ControlMessage.fromJsonString(encoded)
            assertEquals(msg, decoded)
        }

        // Verify exact Rust serde wire field names for AudioConfig
        val audioJson = ControlMessage.AudioConfig(
            enabled = true,
            sampleRateHz = 48000,
            channels = 2,
            codec = AudioCodec.ADPCM,
            frameDurationMs = 10
        ).toJsonString()
        assertTrue(audioJson.contains("\"type\":\"audio_config\""))
        assertTrue(audioJson.contains("\"sample_rate_hz\":48000"))
        assertTrue(audioJson.contains("\"channels\":2"))
        assertTrue(audioJson.contains("\"codec\":\"Adpcm\""))
        assertTrue(audioJson.contains("\"frame_duration_ms\":10"))

        val offerJson = ControlMessage.GamingChannelOffer(
            50000, "BAAA", VideoCodec.HEVC, 144, 18000, true
        ).toJsonString()
        assertTrue(offerJson.contains("\"type\":\"gaming_channel_offer\""))
        assertTrue(offerJson.contains("\"preferred_codec\":\"Hevc\""))
        assertTrue(offerJson.contains("\"target_bitrate_kbps\":18000"))

        val acceptJson = ControlMessage.GamingChannelAccept(
            50001, "BAAA", VideoCodec.H264, 120, true
        ).toJsonString()
        assertTrue(acceptJson.contains("\"type\":\"gaming_channel_accept\""))
        assertTrue(acceptJson.contains("\"selected_codec\":\"H264\""))

        val configJson = ControlMessage.GamingModeConfig(
            true, 240, 30000, VideoCodec.AV1
        ).toJsonString()
        assertTrue(configJson.contains("\"type\":\"gaming_mode_config\""))
        assertTrue(configJson.contains("\"preferred_codec\":\"Av1\""))

        val legacyAuthReq = ControlMessage.fromJsonString(
            """{"type":"auth_request","controller_name":"WinPC","controller_platform":"windows","sas_code":"1234"}"""
        ) as ControlMessage.AuthRequest
        assertEquals(0, legacyAuthReq.caps)

        val legacyAuthDec = ControlMessage.fromJsonString(
            """{"type":"auth_decision","accepted":true}"""
        ) as ControlMessage.AuthDecision
        assertEquals(0, legacyAuthDec.caps)

        val unknown = ControlMessage.fromJsonString(
            """{"type":"future_v2_feature","foo":123}"""
        )
        assertNull(unknown)

        val pongJson = ControlMessage.Pong(7L, 123456L).toJsonString()
        assertTrue(pongJson.contains("\"echoed_ms\":123456"))

        val clamped = ControlMessage.fromJsonString(
            """{"type":"pointer_event","action":"move","x_norm":1.8,"y_norm":-0.3,"button":0,"delta_y":0}"""
        ) as ControlMessage.PointerEvent
        assertEquals(1.0f, clamped.xNorm, 0.0001f)
        assertEquals(0.0f, clamped.yNorm, 0.0001f)
    }

    @Test
    fun sasDerivation_isOrderIndependentAndMatchesRustFormula() {
        val sasAb = W2wProtocol.computeSasCode("nonce-alpha", "nonce-beta")
        val sasBa = W2wProtocol.computeSasCode("nonce-beta", "nonce-alpha")
        assertEquals(sasAb, sasBa)
        assertEquals(4, sasAb.length)
        assertTrue(sasAb.all(Char::isDigit))
        assertNotNull(W2wNative.backendLabel)
        assertTrue(W2wNative.coreVersion().startsWith("kotlin-"))
    }

    @Test
    fun overlayScanner_classifiesAddressesAndCellularYellowCard() {
        val tailscaleIp = InetAddress.getByName("100.80.12.34")
        assertEquals(ChannelKind.OVERLAY, OverlayScanner.classifyAddress("tun0", tailscaleIp, "100.80.12.34"))

        val lanIp = InetAddress.getByName("192.168.1.88")
        assertEquals(ChannelKind.LAN, OverlayScanner.classifyAddress("wlan0", lanIp, "192.168.1.88"))

        val globalV6 = InetAddress.getByName("2409:8a00:1234::1")
        assertEquals(ChannelKind.IPV6, OverlayScanner.classifyAddress("wlan0", globalV6, "2409:8a00:1234::1"))
        assertEquals(ChannelKind.CELLULAR, OverlayScanner.classifyAddress("rmnet_data0", globalV6, "2409:8a00:1234::1"))

        val tailscaleV6 = InetAddress.getByName("fd7a:115c:a1e0::7")
        assertEquals(ChannelKind.OVERLAY, OverlayScanner.classifyAddress("tun0", tailscaleV6, "fd7a:115c:a1e0::7"))

        val cellOnly = OverlayScanner.buildProfile(
            isWifi = false,
            isCellular = true,
            hasSystemVpnTransport = false,
            scanned = listOf(ScannedInterface("rmnet0", "10.12.34.56", ChannelKind.CELLULAR))
        )
        assertNotNull(cellOnly.yellowCardWarning)
        assertEquals(DiagnosticSeverity.WARNING, cellOnly.yellowCardWarning?.severity)
        assertEquals(ChannelKind.CELLULAR, cellOnly.preferredChannel)

        val cellWithOverlay = OverlayScanner.buildProfile(
            isWifi = false,
            isCellular = true,
            hasSystemVpnTransport = true,
            scanned = listOf(
                ScannedInterface("rmnet0", "10.12.34.56", ChannelKind.CELLULAR),
                ScannedInterface("tun0", "100.80.12.34", ChannelKind.OVERLAY)
            )
        )
        assertNull(cellWithOverlay.yellowCardWarning)
        assertEquals(ChannelKind.OVERLAY, cellWithOverlay.preferredChannel)
    }
}
