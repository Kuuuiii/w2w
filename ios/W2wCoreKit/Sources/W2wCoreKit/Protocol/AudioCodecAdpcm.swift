import Foundation

/// Pure-Swift, self-synchronizing Intel/DVI IMA-ADPCM codec (mono / stereo)
/// matching `crates/w2w-proto/src/audio.rs` and Android `AudioCodecAdpcm.kt` byte-for-byte.
///
/// 10 ms stereo @ 48 kHz = 480 samples/channel -> `8 + 479 = 487` bytes.
public enum AudioCodecAdpcm {

    /// Standard Intel/DVI IMA-ADPCM 89-entry quantizer step-size table.
    public static let stepTable: [Int32] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
        73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
        494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
        2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
        10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
    ]

    /// Standard Intel/DVI IMA-ADPCM 16-entry step-index adjustment table.
    public static let indexTable: [Int32] = [
        -1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8,
    ]

    /// Compute exact encoded IMA-ADPCM block length in bytes.
    /// - Stereo (`channels == 2`): `8 + (samplesPerChannel - 1)` (`480 -> 487`)
    /// - Mono (`channels == 1`): `4 + (samplesPerChannel - 1 + 1) / 2` (`480 -> 244`)
    public static func encodedLength(channels: UInt8, samplesPerChannel: Int) throws -> Int {
        guard samplesPerChannel >= 1 else {
            throw W2wProtoError.invalidField("IMA-ADPCM samples_per_channel must be >= 1")
        }
        let rem = samplesPerChannel - 1
        switch channels {
        case 1:
            return 4 + (rem + 1) / 2
        case 2:
            return 8 + rem
        default:
            throw W2wProtoError.invalidField("IMA-ADPCM channels must be 1 or 2, got \(channels)")
        }
    }

    @inline(__always)
    internal static func decodeNibble(_ nibble: UInt8, predictor: Int32, stepIndex: inout Int32) -> Int32 {
        let step = stepTable[Int(stepIndex)]
        var vpdiff = step >> 3
        if (nibble & 4) != 0 { vpdiff &+= step }
        if (nibble & 2) != 0 { vpdiff &+= step >> 1 }
        if (nibble & 1) != 0 { vpdiff &+= step >> 2 }
        let updated: Int32 = (nibble & 8) != 0 ? (predictor &- vpdiff) : (predictor &+ vpdiff)
        let nextIdx = stepIndex &+ indexTable[Int(nibble & 0x0F)]
        stepIndex = min(max(nextIdx, 0), 88)
        return min(max(updated, -32768), 32767)
    }

    @inline(__always)
    internal static func encodeNibble(_ sample: Int32, predictor: inout Int32, stepIndex: inout Int32) -> UInt8 {
        let step = stepTable[Int(stepIndex)]
        var diff = sample &- predictor
        var nibble: UInt8 = 0
        if diff < 0 {
            diff = -diff
            nibble = 8
        }
        if diff >= step {
            nibble |= 4
            diff &-= step
        }
        if diff >= (step >> 1) {
            nibble |= 2
            diff &-= (step >> 1)
        }
        if diff >= (step >> 2) {
            nibble |= 1
        }
        predictor = decodeNibble(nibble, predictor: predictor, stepIndex: &stepIndex)
        return nibble
    }
}

/// Self-synchronizing Intel/DVI IMA-ADPCM encoder carrying continuous quantizer step indices across blocks.
public struct ImaAdpcmEncoder: Equatable, Sendable {
    public let channels: UInt8
    private var stepIndex0: Int32 = 0
    private var stepIndex1: Int32 = 0

    public init(channels: UInt8 = 2) throws {
        guard channels == 1 || channels == 2 else {
            throw W2wProtoError.invalidField("IMA-ADPCM channels must be 1 or 2, got \(channels)")
        }
        self.channels = channels
    }

    public var stepIndices: (UInt8, UInt8) {
        (UInt8(stepIndex0), UInt8(stepIndex1))
    }

    public mutating func reset() {
        stepIndex0 = 0
        stepIndex1 = 0
    }

    /// Encode interleaved 16-bit signed PCM (`samplesPerChannel * channels` samples) into `dst`.
    public mutating func encodeBlock(_ pcm: [Int16], into dst: inout [UInt8]) throws -> Int {
        let ch = Int(channels)
        guard pcm.count >= ch && pcm.count % ch == 0 else {
            throw W2wProtoError.invalidField("IMA-ADPCM pcm length \(pcm.count) must be a positive multiple of channels (\(ch))")
        }
        let samplesPerChannel = pcm.count / ch
        let outLen = try AudioCodecAdpcm.encodedLength(channels: channels, samplesPerChannel: samplesPerChannel)
        guard dst.count >= outLen else {
            throw W2wProtoError.bufferTooShort(needed: outLen, actual: dst.count)
        }

        var pred0 = Int32(pcm[0])
        var idx0 = min(max(stepIndex0, 0), 88)
        let first0 = UInt16(bitPattern: pcm[0])
        dst[0] = UInt8(first0 & 0xFF)
        dst[1] = UInt8((first0 >> 8) & 0xFF)
        dst[2] = UInt8(idx0)
        dst[3] = 0

        if ch == 2 {
            var pred1 = Int32(pcm[1])
            var idx1 = min(max(stepIndex1, 0), 88)
            let first1 = UInt16(bitPattern: pcm[1])
            dst[4] = UInt8(first1 & 0xFF)
            dst[5] = UInt8((first1 >> 8) & 0xFF)
            dst[6] = UInt8(idx1)
            dst[7] = 0

            if samplesPerChannel > 1 {
                for i in 1..<samplesPerChannel {
                    let nib0 = AudioCodecAdpcm.encodeNibble(Int32(pcm[i * 2]), predictor: &pred0, stepIndex: &idx0)
                    let nib1 = AudioCodecAdpcm.encodeNibble(Int32(pcm[i * 2 + 1]), predictor: &pred1, stepIndex: &idx1)
                    dst[8 + (i - 1)] = (nib0 & 0x0F) | ((nib1 & 0x0F) << 4)
                }
            }
            stepIndex0 = idx0
            stepIndex1 = idx1
        } else {
            var outPos = 4
            var i = 1
            while i < samplesPerChannel {
                let nibLo = AudioCodecAdpcm.encodeNibble(Int32(pcm[i]), predictor: &pred0, stepIndex: &idx0)
                let nibHi: UInt8 = (i + 1 < samplesPerChannel)
                    ? AudioCodecAdpcm.encodeNibble(Int32(pcm[i + 1]), predictor: &pred0, stepIndex: &idx0)
                    : 0
                dst[outPos] = (nibLo & 0x0F) | ((nibHi & 0x0F) << 4)
                outPos += 1
                i += 2
            }
            stepIndex0 = idx0
        }

        return outLen
    }

    public mutating func encodeBlock(_ pcm: [Int16]) throws -> Data {
        let ch = Int(channels)
        guard pcm.count >= ch && pcm.count % ch == 0 else {
            throw W2wProtoError.invalidField("IMA-ADPCM pcm length \(pcm.count) must be a positive multiple of channels (\(ch))")
        }
        let outLen = try AudioCodecAdpcm.encodedLength(channels: channels, samplesPerChannel: pcm.count / ch)
        var out = [UInt8](repeating: 0, count: outLen)
        let written = try encodeBlock(pcm, into: &out)
        return Data(out.prefix(written))
    }
}

/// Stateless, packet-self-synchronizing Intel/DVI IMA-ADPCM decoder (mono / stereo).
public struct ImaAdpcmDecoder: Equatable, Sendable {
    public init() {}

    public func decodeBlock(
        channels: UInt8,
        samplesPerChannel: Int,
        src: Data,
        into dst: inout [Int16]
    ) throws -> Int {
        let expectedSrc = try AudioCodecAdpcm.encodedLength(channels: channels, samplesPerChannel: samplesPerChannel)
        guard src.count >= expectedSrc else {
            throw W2wProtoError.bufferTooShort(needed: expectedSrc, actual: src.count)
        }
        let ch = Int(channels)
        let totalSamples = samplesPerChannel * ch
        guard dst.count >= totalSamples else {
            throw W2wProtoError.bufferTooShort(needed: totalSamples, actual: dst.count)
        }

        let base = src.startIndex
        let raw0 = UInt16(src[base]) | (UInt16(src[base + 1]) << 8)
        let first0 = Int16(bitPattern: raw0)
        let stepIdx0 = src[base + 2]
        guard stepIdx0 <= 88 else {
            throw W2wProtoError.invalidField("IMA-ADPCM header step_index \(stepIdx0) out of 0..=88 range")
        }
        var pred0 = Int32(first0)
        var idx0 = Int32(stepIdx0)
        dst[0] = first0

        if ch == 2 {
            let raw1 = UInt16(src[base + 4]) | (UInt16(src[base + 5]) << 8)
            let first1 = Int16(bitPattern: raw1)
            let stepIdx1 = src[base + 6]
            guard stepIdx1 <= 88 else {
                throw W2wProtoError.invalidField("IMA-ADPCM header step_index \(stepIdx1) out of 0..=88 range")
            }
            var pred1 = Int32(first1)
            var idx1 = Int32(stepIdx1)
            dst[1] = first1

            if samplesPerChannel > 1 {
                for i in 1..<samplesPerChannel {
                    let packed = src[base + 8 + (i - 1)]
                    let nib0 = packed & 0x0F
                    let nib1 = (packed >> 4) & 0x0F
                    pred0 = AudioCodecAdpcm.decodeNibble(nib0, predictor: pred0, stepIndex: &idx0)
                    pred1 = AudioCodecAdpcm.decodeNibble(nib1, predictor: pred1, stepIndex: &idx1)
                    dst[i * 2] = Int16(pred0)
                    dst[i * 2 + 1] = Int16(pred1)
                }
            }
        } else {
            var inPos = 4
            var i = 1
            while i < samplesPerChannel {
                let packed = src[base + inPos]
                let nibLo = packed & 0x0F
                pred0 = AudioCodecAdpcm.decodeNibble(nibLo, predictor: pred0, stepIndex: &idx0)
                dst[i] = Int16(pred0)
                if i + 1 < samplesPerChannel {
                    let nibHi = (packed >> 4) & 0x0F
                    pred0 = AudioCodecAdpcm.decodeNibble(nibHi, predictor: pred0, stepIndex: &idx0)
                    dst[i + 1] = Int16(pred0)
                }
                inPos += 1
                i += 2
            }
        }

        return totalSamples
    }

    public func decodeBlock(channels: UInt8, samplesPerChannel: Int, src: Data) throws -> [Int16] {
        _ = try AudioCodecAdpcm.encodedLength(channels: channels, samplesPerChannel: samplesPerChannel)
        var out = [Int16](repeating: 0, count: samplesPerChannel * Int(channels))
        let count = try decodeBlock(channels: channels, samplesPerChannel: samplesPerChannel, src: src, into: &out)
        if count < out.count {
            out.removeSubrange(count..<out.count)
        }
        return out
    }
}
