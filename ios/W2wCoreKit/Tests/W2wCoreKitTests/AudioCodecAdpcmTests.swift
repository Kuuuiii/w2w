import Foundation
import XCTest
@testable import W2wCoreKit

final class AudioCodecAdpcmTests: XCTestCase {

    private func toHex(_ data: Data) -> String {
        data.map { String(format: "%02x", $0) }.joined()
    }

    private func computeSnrDb(original: [Int16], decoded: [Int16]) -> Double {
        var sigPow = 0.0
        var errPow = 0.0
        for (o, d) in zip(original, decoded) {
            let s = Double(o)
            let e = s - Double(d)
            sigPow += s * s
            errPow += e * e
        }
        return 10.0 * log10(sigPow / max(errPow, 1.0))
    }

    func testDeterministicStereo16SampleCrossPlatformVectorMatchesRustAndAndroid() throws {
        let inputPcm: [Int16] = [
            0, 1000, 120, 800, 350, 400, 900, -100,
            2100, -900, 4500, -2500, 8000, -5200, 12000, -9000,
            15000, -12000, 11000, -8000, 6000, -3000, 1000, 500,
            -2000, 3500, -6000, 7500, -3000, 4000, -500, 1000,
        ]
        let expectedHex = "00000000e8030000f7f7f7f7f7f7f7f7c65b2b1a3ba2b3"
        let expectedDecoded: [Int16] = [
            0, 1000, 11, 989, 41, 959, 104, 896,
            240, 760, 533, 467, 1164, -164, 2521, -1521,
            5431, -4431, 10836, -8173, 5680, -2638, 993, 1045,
            -2050, 3053, -5924, 7313, -3408, 4546, -206, 1024,
        ]

        var encoder = try ImaAdpcmEncoder(channels: 2)
        let encoded = try encoder.encodeBlock(inputPcm)
        XCTAssertEqual(encoded.count, 23)
        XCTAssertEqual(toHex(encoded), expectedHex)

        let decoder = ImaAdpcmDecoder()
        let decoded = try decoder.decodeBlock(channels: 2, samplesPerChannel: 16, src: encoded)
        XCTAssertEqual(decoded, expectedDecoded)
    }

    func testStereo480SamplesFitsSingleUdpDatagramAndSelfSyncsAfterLoss() throws {
        let blockLen = try AudioCodecAdpcm.encodedLength(channels: 2, samplesPerChannel: 480)
        XCTAssertEqual(blockLen, 487)
        XCTAssertLessThanOrEqual(W2wProtocol.audioFrameHeaderLen + blockLen, GamingUdpConstants.maxPlaintextLen)

        var encoder = try ImaAdpcmEncoder(channels: 2)
        let decoder = ImaAdpcmDecoder()

        var blocksPcm: [[Int16]] = []
        var blocksAdpcm: [Data] = []
        for blk in 0..<3 {
            var pcm = [Int16](repeating: 0, count: 480 * 2)
            for i in 0..<480 {
                let t = Double(blk * 480 + i) / 48_000.0
                pcm[i * 2] = Int16(16_000.0 * sin(2.0 * .pi * 440.0 * t))
                pcm[i * 2 + 1] = Int16(12_000.0 * sin(2.0 * .pi * 880.0 * t))
            }
            let enc = try encoder.encodeBlock(pcm)
            XCTAssertEqual(enc.count, 487)
            blocksPcm.append(pcm)
            blocksAdpcm.append(enc)
        }

        // Simulate UDP drop of block 1; decode block 0 and block 2 independently
        for idx in [0, 2] {
            let dec = try decoder.decodeBlock(channels: 2, samplesPerChannel: 480, src: blocksAdpcm[idx])
            XCTAssertEqual(dec.count, 960)
            XCTAssertEqual(dec[0], blocksPcm[idx][0])
            XCTAssertEqual(dec[1], blocksPcm[idx][1])
            let snr = computeSnrDb(original: blocksPcm[idx], decoded: dec)
            XCTAssertGreaterThan(snr, idx == 0 ? 24.0 : 38.0)
        }
    }

    func testMonoOddEvenAndSingleSampleBlocks() throws {
        let decoder = ImaAdpcmDecoder()
        for n in [1, 2, 3, 15, 16, 480] {
            var encoder = try ImaAdpcmEncoder(channels: 1)
            let pcm = (0..<n).map { i in Int16(10_000.0 * sin(Double(i) * 0.15)) }
            let encoded = try encoder.encodeBlock(pcm)
            XCTAssertEqual(encoded.count, try AudioCodecAdpcm.encodedLength(channels: 1, samplesPerChannel: n))
            let decoded = try decoder.decodeBlock(channels: 1, samplesPerChannel: n, src: encoded)
            XCTAssertEqual(decoded.count, n)
            XCTAssertEqual(decoded[0], pcm[0])
        }
        XCTAssertEqual(try AudioCodecAdpcm.encodedLength(channels: 1, samplesPerChannel: 480), 244)
    }
}
