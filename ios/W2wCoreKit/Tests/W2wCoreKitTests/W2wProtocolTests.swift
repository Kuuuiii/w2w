import Foundation
import XCTest
@testable import W2wCoreKit

final class W2wProtocolTests: XCTestCase {

    func testCapabilityBitmasksMatchRustExactly() {
        XCTAssertEqual(W2wProtocol.capKeyframeRequest, 1 << 0)
        XCTAssertEqual(W2wProtocol.capDisplayInfo, 1 << 1)
        XCTAssertEqual(W2wProtocol.capLowLatency, 1 << 2)
        XCTAssertEqual(W2wProtocol.capUdpMedia, 1 << 3)
        XCTAssertEqual(W2wProtocol.capBinaryInput, 1 << 4)
        XCTAssertEqual(W2wProtocol.capFec, 1 << 5)
        XCTAssertEqual(W2wProtocol.capGaming240Hz, 1 << 6)
        XCTAssertEqual(W2wProtocol.capCodecHevc, 1 << 7)
        XCTAssertEqual(W2wProtocol.capIntraRefresh, 1 << 8)
        XCTAssertEqual(W2wProtocol.capHdr10, 1 << 9)
        XCTAssertEqual(W2wProtocol.capAudio, 1 << 10)
        XCTAssertEqual(W2wProtocol.localCapabilities, 0x7FF)
    }

    func testPlatformJsonRoundtripIncludingIosAndDarwinAlias() throws {
        for platform in Platform.allCases {
            let encoded = try JSONEncoder().encode(platform)
            let decoded = try JSONDecoder().decode(Platform.self, from: encoded)
            XCTAssertEqual(decoded, platform)
        }
        let iosJson = try JSONEncoder().encode(Platform.ios)
        XCTAssertEqual(String(data: iosJson, encoding: .utf8), "\"ios\"")

        let darwinDecoded = try JSONDecoder().decode(Platform.self, from: Data("\"darwin\"".utf8))
        XCTAssertEqual(darwinDecoded, .macos)
    }

    func testMediaFrameHeaderExact24ByteBigEndianLayout() throws {
        let payload = Data([0x00, 0x00, 0x00, 0x01, 0x67, 0x42])
        let frame = try MediaFrame(
            codec: .h264,
            keyframe: true,
            width: 1920,
            height: 1080,
            seq: 0x0102_0304,
            timestampMs: 0x0000_0001_0203_0405,
            payload: payload
        )

        let bytes = try frame.encode()
        XCTAssertEqual(bytes.count, 24 + payload.count)
        XCTAssertEqual(Array(bytes[0..<2]), [0x57, 0x32]) // "W2"
        XCTAssertEqual(bytes[2], 1) // H264
        XCTAssertEqual(bytes[3], 1) // keyframe bit0
        XCTAssertEqual(Array(bytes[4..<6]), [0x07, 0x80]) // 1920 BE
        XCTAssertEqual(Array(bytes[6..<8]), [0x04, 0x38]) // 1080 BE
        XCTAssertEqual(Array(bytes[8..<12]), [0x01, 0x02, 0x03, 0x04])
        XCTAssertEqual(Array(bytes[12..<20]), [0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05])
        XCTAssertEqual(Array(bytes[20..<24]), [0x00, 0x00, 0x00, 0x06])
        XCTAssertEqual(Data(bytes[24...]), payload)

        let decoded = try MediaFrame.decode(bytes)
        XCTAssertEqual(decoded, frame)
        XCTAssertTrue(decoded.header.isKeyframe)
        XCTAssertEqual(decoded.header.rotationDeg, 0)
    }

    func testMediaFrameHeaderRotationBitsPreserveKeyframeAndGamingFlags() throws {
        let baseKf = MediaFrameHeader(
            codec: .hevc,
            flags: W2wProtocol.frameFlagKeyframe | W2wProtocol.frameFlagGamingMode | 0xA0,
            width: 1080,
            height: 1920,
            seq: 10,
            timestampMs: 555,
            payloadLen: 128
        )

        for deg: UInt16 in [0, 90, 180, 270] {
            let rotated = baseKf.withRotationDeg(deg)
            XCTAssertTrue(rotated.isKeyframe)
            XCTAssertTrue(rotated.isGamingMode)
            XCTAssertEqual(rotated.rotationDeg, deg)
            XCTAssertEqual(rotated.flags & 0xF8, 0xA0 | W2wProtocol.frameFlagGamingMode)

            let decoded = try MediaFrameHeader.decode(rotated.encode())
            XCTAssertEqual(decoded, rotated)
        }
    }

    func testControlStreamWkFramingExact6ByteHeader() throws {
        let msg = ControlMessage.ping(seq: 77, sentMs: 1_700_000_000_123)
        let framed = try ControlStreamFraming.encode(msg)
        XCTAssertEqual(Array(framed[0..<2]), [0x57, 0x4B]) // "WK"
        let jsonLen = try ControlStreamFraming.decodeHeader(framed)
        XCTAssertEqual(framed.count, 6 + jsonLen)
        let decoded = try ControlStreamFraming.decode(framed)
        XCTAssertEqual(decoded, msg)
    }

    func testAudioFrameHeaderExact20ByteBigEndianLayout() throws {
        let payload = Data([0x11, 0x22, 0x33, 0x44, 0x55])
        let frame = try AudioFrame(
            codec: .adpcm,
            channels: 2,
            sampleRateHz: 48_000,
            samplesPerChannel: 480,
            seq: 0x1122_3344,
            timestampMsLow: 0x5566_7788,
            payload: payload
        )
        let wire = try frame.encode()
        XCTAssertEqual(wire.count, 20 + payload.count)
        XCTAssertEqual(Array(wire[0..<2]), [0x57, 0x41]) // "WA"
        XCTAssertEqual(wire[2], 2) // Adpcm
        XCTAssertEqual(wire[3], 2) // Stereo
        XCTAssertEqual(Array(wire[4..<6]), [0xBB, 0x80]) // 48000 BE
        XCTAssertEqual(Array(wire[6..<8]), [0x01, 0xE0]) // 480 BE
        XCTAssertEqual(Array(wire[8..<12]), [0x11, 0x22, 0x33, 0x44])
        XCTAssertEqual(Array(wire[12..<16]), [0x55, 0x66, 0x77, 0x88])
        XCTAssertEqual(Array(wire[16..<20]), [0x00, 0x00, 0x00, 0x05])

        let decoded = try AudioFrame.decode(wire)
        XCTAssertEqual(decoded, frame)

        var bad = wire
        bad[0] = 0x58
        XCTAssertThrowsError(try AudioFrame.decode(bad))
    }

    func testControlMessagesAllVariantsRoundtripAndTolerantUnknownSkip() throws {
        let msgs: [ControlMessage] = [
            .authRequest(controllerName: "iPhone 16 Pro", controllerPlatform: .ios, sasCode: "4829", caps: W2wProtocol.localCapabilities),
            .authDecision(accepted: true, reason: nil, caps: W2wProtocol.localCapabilities),
            .authDecision(accepted: false, reason: "user_rejected", caps: 0),
            .pointerEvent(action: .down, xNorm: 0.25, yNorm: 0.75, button: 0, deltaY: 0),
            .pointerEvent(action: .scroll, xNorm: 0.5, yNorm: 0.5, button: 0, deltaY: -2.5),
            .keyEvent(keyCode: 65, pressed: true, modifiers: W2wProtocol.modCtrl),
            .androidNavAction(action: .recents),
            .ping(seq: 42, sentMs: 1_700_000_001_234),
            .pong(seq: 42, echoedMs: 1_700_000_001_234),
            .disconnect(reason: "normal"),
            .frameAck(seq: 99, receivedMs: 1_700_000_009_999),
            .requestKeyframe,
            .displayInfo(width: 1080, height: 2400, rotationDeg: 90, contentLeft: 0.05, contentTop: 0.1, contentRight: 0.95, contentBottom: 0.9),
            .displayCapabilities(maxWidth: 2560, maxHeight: 1440, maxRefreshHz: 120, supportsHevc: true, supportsHdr10: true),
            .gamingChannelOffer(udpPort: 47910, pubkeySec1B64: "BA==", preferredCodec: .hevc, targetFps: 120, targetBitrateKbps: 45_000, gamingMode: true),
            .gamingChannelAccept(udpPort: 47911, pubkeySec1B64: "BA==", selectedCodec: .hevc, acceptedFps: 120, accepted: true),
            .gamingChannelAccept(udpPort: 0, pubkeySec1B64: "", selectedCodec: .h264, acceptedFps: 0, accepted: false),
            .gamingModeConfig(enabled: true, targetFps: 240, targetBitrateKbps: 50_000, preferredCodec: .hevc),
            .audioConfig(enabled: true, sampleRateHz: 48_000, channels: 2, codec: .adpcm, frameDurationMs: 10),
            .audioConfig(enabled: false, sampleRateHz: 0, channels: 0, codec: .adpcm, frameDurationMs: 0),
        ]

        for msg in msgs {
            let data = try msg.toJsonData()
            let strict = try ControlMessage.fromJsonData(data)
            let tolerant = try ControlMessage.fromJsonTolerant(data)
            XCTAssertEqual(strict, msg)
            XCTAssertEqual(tolerant, msg)
        }

        // Verify exact Rust serde PascalCase enum names on wire
        let audioStr = try ControlMessage.audioConfig(enabled: true, sampleRateHz: 48_000, channels: 2, codec: .adpcm, frameDurationMs: 10).toJsonString()
        XCTAssertTrue(audioStr.contains("\"type\":\"audio_config\""))
        XCTAssertTrue(audioStr.contains("\"codec\":\"Adpcm\""))

        let offerStr = try ControlMessage.gamingChannelOffer(udpPort: 50000, pubkeySec1B64: "BAAA", preferredCodec: .hevc, targetFps: 120, targetBitrateKbps: 20_000, gamingMode: true).toJsonString()
        XCTAssertTrue(offerStr.contains("\"preferred_codec\":\"Hevc\""))

        // Backward-compat v1 AuthRequest & DisplayInfo defaults
        let v1Req = Data(#"{"type":"auth_request","controller_name":"OldClient","controller_platform":"windows","sas_code":"4829"}"#.utf8)
        XCTAssertEqual(
            try ControlMessage.fromJsonData(v1Req),
            .authRequest(controllerName: "OldClient", controllerPlatform: .windows, sasCode: "4829", caps: 0)
        )

        let minimalDisplay = Data(#"{"type":"display_info","width":1920,"height":1080,"rotation_deg":0}"#.utf8)
        XCTAssertEqual(
            try ControlMessage.fromJsonTolerant(minimalDisplay),
            .displayInfo(width: 1920, height: 1080, rotationDeg: 0, contentLeft: 0, contentTop: 0, contentRight: 1, contentBottom: 1)
        )

        // Unknown future type skipped gracefully by fromJsonTolerant
        let futureMsg = Data(#"{"type":"future_msg_v9","payload":{"foo":123}}"#.utf8)
        XCTAssertNil(try ControlMessage.fromJsonTolerant(futureMsg))

        // Missing "type" and malformed JSON still throw
        XCTAssertThrowsError(try ControlMessage.fromJsonTolerant(Data(#"{"foo":123}"#.utf8)))
        XCTAssertThrowsError(try ControlMessage.fromJsonTolerant(Data("{not-json".utf8)))

        // Invalid pointer bounds rejected
        let badPtr = ControlMessage.pointerEvent(action: .move, xNorm: 1.05, yNorm: 0.2, button: 0, deltaY: 0)
        XCTAssertThrowsError(try badPtr.toJsonData())
    }

    func testOfflineSignalRoundtripWhitespaceAndSdpCandidates() throws {
        let rustSdp = """
        v=0
        a=ice-ufrag:rustufrag
        a=ice-pwd:rustpassword123456
        a=fingerprint:sha-256 AA:BB:CC
        a=candidate:1 1 udp 2122260223 100.90.1.10 51234 typ host
        a=candidate:2 1 tcp 2122194687 192.168.50.8 47821 typ host
        """
        let signal = CompactSignal(
            role: .offer,
            sessionId: "sess-ios-99",
            deviceName: "iPad Pro",
            platform: .ios,
            sasNonce: "nonce-alpha-99",
            sdpOrOffer: rustSdp
        )

        let code = try OfflineSignalCodec.encodeSignal(signal)
        XCTAssertTrue(code.hasPrefix("w2w1:"))
        XCTAssertFalse(code.contains("="))

        // Chat app wrapping with whitespace & newlines
        let wrapped = "  \(code.prefix(18))\n  \(code.dropFirst(18))  "
        let decoded = try OfflineSignalCodec.decodeSignal(wrapped)
        XCTAssertEqual(decoded, signal)

        let sdpMin = decoded.parsedSdpMin
        XCTAssertEqual(sdpMin.iceUfrag, "rustufrag")
        XCTAssertEqual(sdpMin.candidates.count, 2)
        XCTAssertEqual(sdpMin.candidates[0].kind, "overlay")
        XCTAssertEqual(sdpMin.candidates[0].ip, "100.90.1.10")
        XCTAssertEqual(sdpMin.candidates[0].port, 51234)
        XCTAssertEqual(sdpMin.candidates[1].kind, "lan")

        XCTAssertThrowsError(try OfflineSignalCodec.decodeSignal("badprefix:abc"))
    }

    func testSasCodeIsOrderIndependentAnd4AsciiDigits() {
        let c1 = OfflineSignalCodec.computeSasCode("offer-nonce-1", "answer-nonce-2")
        let c2 = OfflineSignalCodec.computeSasCode("answer-nonce-2", "offer-nonce-1")
        XCTAssertEqual(c1, c2)
        XCTAssertEqual(c1.count, 4)
        XCTAssertTrue(c1.allSatisfy(\.isNumber))
    }

    func testLanBeaconRoundtripAndListenPortLegacyAlias() throws {
        let beacon = LanBeacon(
            deviceId: "dev-ios-01",
            deviceName: "iPhone 16",
            platform: .ios,
            signalPort: 47825,
            hostReady: true,
            overlayIps: ["100.64.0.12"],
            pubkeyFp: "deadbeef"
        )
        let data = try JSONEncoder().encode(beacon)
        let decoded = try JSONDecoder().decode(LanBeacon.self, from: data)
        XCTAssertEqual(decoded, beacon)

        let legacyJson = Data(#"{"v":1,"device_id":"win-1","device_name":"Workstation","platform":"windows","listen_port":49000,"host_ready":true,"overlay_ips":["100.64.0.9"]}"#.utf8)
        let legacy = try JSONDecoder().decode(LanBeacon.self, from: legacyJson)
        XCTAssertEqual(legacy.signalPort, 49000)
        XCTAssertEqual(legacy.platform, .windows)
    }

    func testPrivacyMaskRedaction() {
        XCTAssertEqual(PrivacyMaskUtils.maskIp("192.168.1.25"), "•••.•••.•••.•••")
        XCTAssertEqual(PrivacyMaskUtils.maskIp("192.168.1.25:47821"), "•••.•••.•••.•••:•••••")
        XCTAssertEqual(PrivacyMaskUtils.maskIp("240e:390:abcd::1"), "••••:••••")
        XCTAssertEqual(PrivacyMaskUtils.maskIp("[240e:390::1]:47821"), "[••••:••••]:•••••")
        XCTAssertEqual(PrivacyMaskUtils.maskCode("w2w1:abc123"), "w2w1:••••••••••••")
        XCTAssertEqual(PrivacyMaskUtils.maskAddressesInText("Wi-Fi LAN (192.168.50.10)"), "Wi-Fi LAN (•••.•••.•••.•••)")
        XCTAssertTrue(PrivacyMaskUtils.looksLikeIpOrEndpoint("192.168.1.5:47821"))
        XCTAssertFalse(PrivacyMaskUtils.looksLikeIpOrEndpoint("iPad Pro"))
    }
}
