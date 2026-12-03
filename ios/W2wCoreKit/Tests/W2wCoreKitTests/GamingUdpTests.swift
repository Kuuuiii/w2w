import Foundation
import XCTest
@testable import W2wCoreKit

final class GamingUdpTests: XCTestCase {

    private func toHex(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    func testDeterministicP256EcdhAndHkdfVectorMatchesRustAndAndroidByteForByte() throws {
        var hostScalar = Data(repeating: 0, count: 32)
        hostScalar[31] = 1
        var ctrlScalar = Data(repeating: 0, count: 32)
        ctrlScalar[31] = 2

        let hostKp = try GamingKeypair(secretBytes32: hostScalar)
        let ctrlKp = try GamingKeypair(secretBytes32: ctrlScalar)

        XCTAssertEqual(
            toHex(hostKp.publicKeySec1),
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
        )
        XCTAssertEqual(
            toHex(ctrlKp.publicKeySec1),
            "047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc4766997807775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1"
        )

        let sharedHost = try hostKp.diffieHellman(peerPublicKeySec1: ctrlKp.publicKeySec1)
        let sharedCtrl = try ctrlKp.diffieHellman(peerPublicKeySec1: hostKp.publicKeySec1)
        XCTAssertEqual(sharedHost, sharedCtrl)
        XCTAssertEqual(
            toHex(sharedHost),
            "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"
        )

        let keys = try GamingCrypto.deriveSessionKeys(
            sharedSecret32: sharedHost,
            sasCode: "4829",
            hostPubSec1: hostKp.publicKeySec1,
            ctrlPubSec1: ctrlKp.publicKeySec1
        )
        var okm = Data()
        okm.append(keys.hostToCtrlKey)
        okm.append(keys.hostToCtrlSalt)
        okm.append(keys.ctrlToHostKey)
        okm.append(keys.ctrlToHostSalt)
        XCTAssertEqual(
            toHex(okm),
            "8d0484efe5112d66ac13ee30e207c8e6a933384a6dc659cc39c1eece43f0868095eaf4566fa796b7"
        )

        // Changing SAS code must produce completely different keys
        let otherSas = try GamingCrypto.deriveSessionKeys(
            sharedSecret32: sharedHost,
            sasCode: "9999",
            hostPubSec1: hostKp.publicKeySec1,
            ctrlPubSec1: ctrlKp.publicKeySec1
        )
        XCTAssertNotEqual(keys.hostToCtrlKey, otherSas.hostToCtrlKey)
    }

    func testGamingCipherSealOpenTamperAnd64PacketAntiReplay() throws {
        let key = Data(repeating: 0x42, count: 16)
        let salt = Data([0x11, 0x22, 0x33, 0x44])
        let tx = try GamingCipher(key: key, salt: salt)
        let rx = try GamingCipher(key: key, salt: salt)

        let plaintext = Data("hello 240hz gaming mode payload!".utf8)
        let wire = try tx.seal(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.mediaData.rawValue, plaintext: plaintext)
        XCTAssertEqual(wire.count, 12 + plaintext.count + 16)

        // Tamper ciphertext: must fail without advancing replay state
        var tamperedCt = wire
        tamperedCt[12] ^= 0x01
        XCTAssertThrowsError(try rx.open(datagram: tamperedCt))
        XCTAssertNil(rx.currentHighestRxSeq)

        // Tamper AAD header: must fail without advancing replay state
        var tamperedAad = wire
        tamperedAad[3] ^= 0x01
        XCTAssertThrowsError(try rx.open(datagram: tamperedAad))
        XCTAssertNil(rx.currentHighestRxSeq)

        // Valid open succeeds
        let (hdr, pt) = try rx.open(datagram: wire)
        XCTAssertEqual(hdr.magic, W2wProtocol.udpMediaMagic)
        XCTAssertEqual(hdr.packetSeq, 1)
        XCTAssertEqual(pt, plaintext)

        // Exact duplicate replay rejected
        XCTAssertThrowsError(try rx.open(datagram: wire))

        // Out-of-order within 64-packet window accepted; older than 64 rejected
        var packets: [Data] = []
        for _ in 0..<70 {
            packets.append(try tx.seal(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.feedback.rawValue, plaintext: Data("ping".utf8)))
        }
        // Deliver seq 71 first
        _ = try rx.open(datagram: packets[69])
        XCTAssertEqual(rx.currentHighestRxSeq, 71)
        // Seq 10 (diff = 61 < 64) accepted once, then replay rejected
        _ = try rx.open(datagram: packets[8])
        XCTAssertThrowsError(try rx.open(datagram: packets[8]))
        // Seq 2 (diff = 69 >= 64) rejected as stale
        XCTAssertThrowsError(try rx.open(datagram: packets[0]))
    }

    func testGamingWireHeadersAnd24ByteBinaryInputsAnd6Kro() throws {
        var buf = [UInt8](repeating: 0, count: 128)

        let env = UdpEnvelopeHeader(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.mediaData.rawValue, packetSeq: 0x0102_0304_0506_0708)
        XCTAssertEqual(try env.encodeInto(&buf), 12)
        XCTAssertEqual(Array(buf[0..<3]), [0x57, 0x32, 0x55])
        XCTAssertEqual(try UdpEnvelopeHeader.decode(buf), env)

        let md = MediaDataHeader(frameSeq: 99, shardIdx: 3, dataShards: 10, parityShards: 2, codec: VideoCodec.hevc.rawValue, flags: 0x09, width: 1920, height: 1080, timestampUs: 12_345_678, shardLen: 1146)
        XCTAssertEqual(try md.encodeInto(&buf), 26)
        XCTAssertEqual(try MediaDataHeader.decode(buf), md)

        let fec = FecParityHeader(frameSeq: 99, parityIdx: 1, dataShards: 10, parityShards: 2, parityLen: 1146, lastShardLen: 321)
        XCTAssertEqual(try fec.encodeInto(&buf), 14)
        XCTAssertEqual(try FecParityHeader.decode(buf), fec)

        var nack = NackPacket(frameSeq: 99)
        XCTAssertTrue(nack.push(1))
        XCTAssertTrue(nack.push(4))
        XCTAssertTrue(nack.push(9))
        let nackLen = try nack.encodeInto(&buf)
        XCTAssertEqual(nackLen, 12)
        XCTAssertEqual(try NackPacket.decode(buf, length: nackLen), nack)

        let fb = FeedbackPacket(lastFrameSeq: 100, echoedTsUs: 55_666_777, recvDeltaUs: -420, lossPermille: 15, recvBitrateKbps: 42_000, flags: GamingUdpConstants.feedbackFlagRequestIdr)
        XCTAssertEqual(try fb.encodeInto(&buf), 24)
        XCTAssertEqual(try FeedbackPacket.decode(buf), fb)
        XCTAssertTrue(fb.requestsIdr)

        let probe = ProbePacket(nonce: 0xDEAD_BEEF_CAFE_BABE, sentUs: 88_999)
        XCTAssertEqual(try probe.encodeInto(&buf), 16)
        XCTAssertEqual(try ProbePacket.decode(buf), probe)

        let inputs: [GamingInputPacket] = [
            .mouseRel(inputSeq: 1, tsUsLow: 123_456, dx: -17, dy: 42, buttonsMask: 0x05, changedMask: 0x01, wheelV: 120, wheelH: -60),
            .mouseAbs(inputSeq: 2, tsUsLow: 123_999, xU16: 32768, yU16: 65535, action: 1, button: 0, wheelV: -120),
            .keyScan(inputSeq: 3, tsUsLow: 124_500, hidUsage: 0x1A, pressed: true, modifiers: 0x02, activeCount: 3, activeKeys: [0x1A, 0x04, 0x2C, 0, 0, 0]),
            .gamepadState(inputSeq: 4, tsUsLow: 125_000, buttons: 0xA55A, lt: 200, rt: 255, lx: -32000, ly: 16000, rx: 0, ry: -1234),
        ]
        var inBuf = [UInt8](repeating: 0xAA, count: 24)
        for pkt in inputs {
            XCTAssertEqual(try pkt.encodeInto(&inBuf), 24)
            XCTAssertEqual(try GamingInputPacket.decode(opcode: pkt.opcode, src: inBuf), pkt)
        }

        // 6-KRO self-healing test
        var kro = KeyState6Kro()
        let d1 = kro.reconcile(activeCount: 2, activeKeys: [0x1A, 0x04, 0, 0, 0, 0])
        XCTAssertEqual(d1, [KeyChange(hidUsage: 0x1A, pressed: true), KeyChange(hidUsage: 0x04, pressed: true)])
        let d2 = kro.reconcile(activeCount: 2, activeKeys: [0x1A, 0x07, 0, 0, 0, 0])
        XCTAssertEqual(d2, [KeyChange(hidUsage: 0x04, pressed: false), KeyChange(hidUsage: 0x07, pressed: true)])
        XCTAssertTrue(kro.isHeld(0x1A))
        XCTAssertTrue(kro.isHeld(0x07))
        XCTAssertFalse(kro.isHeld(0x04))
        XCTAssertEqual(kro.releaseAll().count, 2)
        XCTAssertTrue(kro.heldKeys.isEmpty)
    }

    func testStripedXorFecRecoversSingleLastAnd3ShardBurstLoss() throws {
        let strideLen = 100
        let frameLen = 11 * strideLen + 37
        let frame = Data((0..<frameLen).map { UInt8(($0 * 73 + 19) % 251) })
        let dataShards: UInt16 = 12
        let parityShards: UInt16 = 3

        func makeShard(_ seq: UInt32, _ idx: UInt16) -> (MediaDataHeader, Data) {
            let s = Int(idx) * strideLen
            let e = min(s + strideLen, frame.count)
            let slice = frame.subdata(in: s..<e)
            return (
                MediaDataHeader(
                    frameSeq: seq,
                    shardIdx: idx,
                    dataShards: dataShards,
                    parityShards: parityShards,
                    codec: VideoCodec.hevc.rawValue,
                    flags: W2wProtocol.frameFlagKeyframe | W2wProtocol.frameFlagGamingMode,
                    width: 1920,
                    height: 1080,
                    timestampUs: 100_000,
                    shardLen: UInt16(slice.count)
                ),
                slice
            )
        }

        // Case: Consecutive 3-shard burst loss (shards 4, 5, 6 dropped) + last shard 11 test
        let reasm = UdpMediaReassembler(defaultStride: strideLen)
        for idx: UInt16 in 0..<dataShards where !(4...6).contains(idx) {
            let (h, s) = makeShard(12, idx)
            XCTAssertEqual(reasm.pushDataShard(header: h, payload: s), .pending)
        }
        var completedSlot: Int?
        for p in 0..<Int(parityShards) {
            let (ph, pb) = try FecStripeBuilder.buildParity(frameSeq: 12, frameData: frame, strideLen: strideLen, parityShards: Int(parityShards), parityIdx: p)
            if case let .completed(slot) = reasm.pushFecParity(header: ph, payload: pb) {
                completedSlot = slot
            }
        }
        let slot = try XCTUnwrap(completedSlot)
        XCTAssertEqual(reasm.frameData(slotIndex: slot), frame)
        XCTAssertEqual(reasm.totalFecRecovered, 3)

        // Low-RTT NACK vs High-RTT IDR
        reasm.rttUs = 1_500
        let (f20h, f20s) = makeShard(20, 0)
        _ = reasm.pushDataShard(header: f20h, payload: f20s)
        let (f21h, f21s) = makeShard(21, 0)
        if case let .sendNack(nack) = reasm.pushDataShard(header: f21h, payload: f21s) {
            XCTAssertEqual(nack.frameSeq, 20)
            XCTAssertFalse(nack.missing.isEmpty)
        } else {
            XCTFail("Expected SendNack at low RTT")
        }

        reasm.rttUs = 8_000
        let (f22h, f22s) = makeShard(22, 0)
        XCTAssertEqual(reasm.pushDataShard(header: f22h, payload: f22s), .requestIdr)
    }

    func testLoopbackGamingUdpProbeMediaAudioAndInputRoundtrip() throws {
        let hostUdp = try GamingUdpClient(isHost: true)
        let ctrlUdp = try GamingUdpClient(isHost: false)
        defer {
            hostUdp.close()
            ctrlUdp.close()
        }

        try hostUdp.configurePeer(host: "127.0.0.1", port: ctrlUdp.localPort, peerPubkeySec1B64: ctrlUdp.localKeypair.publicKeySec1B64, sasCode: "7392")
        try ctrlUdp.configurePeer(host: "127.0.0.1", port: hostUdp.localPort, peerPubkeySec1B64: hostUdp.localKeypair.publicKeySec1B64, sasCode: "7392")

        let frameExp = expectation(description: "Receive encrypted W2U MediaFrame")
        let audioExp = expectation(description: "Receive encrypted W2U 0x07 AudioFrame")
        let inputExp = expectation(description: "Receive encrypted W2I MouseRel")

        var gotFrame: MediaFrame?
        var gotAudio: AudioFrame?
        var gotInput: GamingInputPacket?

        ctrlUdp.onMediaFrame = { frame in
            gotFrame = frame
            frameExp.fulfill()
        }
        ctrlUdp.onAudioFrame = { af in
            gotAudio = af
            audioExp.fulfill()
        }
        hostUdp.onBinaryInput = { pkt in
            gotInput = pkt
            inputExp.fulfill()
        }

        hostUdp.startLoops()
        ctrlUdp.startLoops()

        XCTAssertTrue(ctrlUdp.probeReachability(timeoutMs: 250))
        XCTAssertTrue(hostUdp.isActiveAndVerified)
        XCTAssertTrue(ctrlUdp.isActiveAndVerified)

        let payload = Data((0..<4096).map { UInt8(($0 * 13 + 5) & 0xFF) })
        let mediaFrame = try MediaFrame(codec: .hevc, keyframe: true, width: 1920, height: 1080, seq: 1, timestampMs: 12345, payload: payload, gamingMode: true)
        XCTAssertTrue(hostUdp.sendMediaFrame(mediaFrame))

        let adpcmBytes = Data(repeating: 0x3C, count: 487)
        let audioFrame = try AudioFrame(codec: .adpcm, channels: 2, sampleRateHz: 48_000, samplesPerChannel: 480, seq: 7, timestampMsLow: 500, payload: adpcmBytes)
        XCTAssertTrue(hostUdp.sendAudioFrame(audioFrame))

        XCTAssertTrue(ctrlUdp.sendMouseRel(dx: -25, dy: 14, buttonsMask: 0x01, changedMask: 0x01))

        wait(for: [frameExp, audioExp, inputExp], timeout: 2.0)

        XCTAssertEqual(gotFrame?.payload, payload)
        XCTAssertEqual(gotFrame?.header.codec, .hevc)
        XCTAssertEqual(gotAudio, audioFrame)
        if case let .mouseRel(_, _, dx, dy, buttons, _, _, _) = gotInput {
            XCTAssertEqual(dx, -25)
            XCTAssertEqual(dy, 14)
            XCTAssertEqual(buttons, 0x01)
        } else {
            XCTFail("Expected MouseRel packet")
        }
    }
}
