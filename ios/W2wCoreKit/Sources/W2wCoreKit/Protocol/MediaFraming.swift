import Foundation

// MARK: - Big-Endian Binary Helpers

internal enum BigEndianIO {
    @inline(__always)
    static func writeU16(_ value: UInt16, to dst: inout [UInt8], at offset: Int) {
        dst[offset] = UInt8((value >> 8) & 0xFF)
        dst[offset + 1] = UInt8(value & 0xFF)
    }

    @inline(__always)
    static func writeI16(_ value: Int16, to dst: inout [UInt8], at offset: Int) {
        writeU16(UInt16(bitPattern: value), to: &dst, at: offset)
    }

    @inline(__always)
    static func writeU32(_ value: UInt32, to dst: inout [UInt8], at offset: Int) {
        dst[offset] = UInt8((value >> 24) & 0xFF)
        dst[offset + 1] = UInt8((value >> 16) & 0xFF)
        dst[offset + 2] = UInt8((value >> 8) & 0xFF)
        dst[offset + 3] = UInt8(value & 0xFF)
    }

    @inline(__always)
    static func writeI32(_ value: Int32, to dst: inout [UInt8], at offset: Int) {
        writeU32(UInt32(bitPattern: value), to: &dst, at: offset)
    }

    @inline(__always)
    static func writeU64(_ value: UInt64, to dst: inout [UInt8], at offset: Int) {
        dst[offset] = UInt8((value >> 56) & 0xFF)
        dst[offset + 1] = UInt8((value >> 48) & 0xFF)
        dst[offset + 2] = UInt8((value >> 40) & 0xFF)
        dst[offset + 3] = UInt8((value >> 32) & 0xFF)
        dst[offset + 4] = UInt8((value >> 24) & 0xFF)
        dst[offset + 5] = UInt8((value >> 16) & 0xFF)
        dst[offset + 6] = UInt8((value >> 8) & 0xFF)
        dst[offset + 7] = UInt8(value & 0xFF)
    }

    @inline(__always)
    static func readU16(_ src: [UInt8], at offset: Int) -> UInt16 {
        (UInt16(src[offset]) << 8) | UInt16(src[offset + 1])
    }

    @inline(__always)
    static func readI16(_ src: [UInt8], at offset: Int) -> Int16 {
        Int16(bitPattern: readU16(src, at: offset))
    }

    @inline(__always)
    static func readU32(_ src: [UInt8], at offset: Int) -> UInt32 {
        (UInt32(src[offset]) << 24)
            | (UInt32(src[offset + 1]) << 16)
            | (UInt32(src[offset + 2]) << 8)
            | UInt32(src[offset + 3])
    }

    @inline(__always)
    static func readI32(_ src: [UInt8], at offset: Int) -> Int32 {
        Int32(bitPattern: readU32(src, at: offset))
    }

    @inline(__always)
    static func readU64(_ src: [UInt8], at offset: Int) -> UInt64 {
        (UInt64(src[offset]) << 56)
            | (UInt64(src[offset + 1]) << 48)
            | (UInt64(src[offset + 2]) << 40)
            | (UInt64(src[offset + 3]) << 32)
            | (UInt64(src[offset + 4]) << 24)
            | (UInt64(src[offset + 5]) << 16)
            | (UInt64(src[offset + 6]) << 8)
            | UInt64(src[offset + 7])
    }

    @inline(__always)
    static func readU16(_ src: Data, at offset: Int) -> UInt16 {
        let base = src.startIndex + offset
        return (UInt16(src[base]) << 8) | UInt16(src[base + 1])
    }

    @inline(__always)
    static func readU32(_ src: Data, at offset: Int) -> UInt32 {
        let base = src.startIndex + offset
        return (UInt32(src[base]) << 24)
            | (UInt32(src[base + 1]) << 16)
            | (UInt32(src[base + 2]) << 8)
            | UInt32(src[base + 3])
    }

    @inline(__always)
    static func readU64(_ src: Data, at offset: Int) -> UInt64 {
        let base = src.startIndex + offset
        return (UInt64(src[base]) << 56)
            | (UInt64(src[base + 1]) << 48)
            | (UInt64(src[base + 2]) << 40)
            | (UInt64(src[base + 3]) << 32)
            | (UInt64(src[base + 4]) << 24)
            | (UInt64(src[base + 5]) << 16)
            | (UInt64(src[base + 6]) << 8)
            | UInt64(src[base + 7])
    }
}

// MARK: - 24-Byte Big-Endian "W2" Video Frame Header

/// Fixed 24-byte big-endian video frame header (`"W2"`), byte-identical with Rust `w2w-proto`.
///
/// Layout:
/// - `[0..2]`   `magic`: `"W2"` (`[0x57, 0x32]`)
/// - `[2]`      `codec`: `1=H264`, `2=JPEG`, `3=RGBA`, `4=HEVC`, `5=AV1`
/// - `[3]`      `flags`: bit 0 = keyframe, bits 1..=2 = rotation, bit 3 = gaming mode
/// - `[4..6]`   `width`: `UInt16` BE
/// - `[6..8]`   `height`: `UInt16` BE
/// - `[8..12]`  `seq`: `UInt32` BE
/// - `[12..20]` `timestampMs`: `UInt64` BE
/// - `[20..24]` `payloadLen`: `UInt32` BE
public struct MediaFrameHeader: Equatable, Sendable {
    public var codec: VideoCodec
    public var flags: UInt8
    public var width: UInt16
    public var height: UInt16
    public var seq: UInt32
    public var timestampMs: UInt64
    public var payloadLen: UInt32

    public init(
        codec: VideoCodec,
        flags: UInt8,
        width: UInt16,
        height: UInt16,
        seq: UInt32,
        timestampMs: UInt64,
        payloadLen: UInt32
    ) {
        self.codec = codec
        self.flags = flags
        self.width = width
        self.height = height
        self.seq = seq
        self.timestampMs = timestampMs
        self.payloadLen = payloadLen
    }

    public var isKeyframe: Bool {
        (flags & W2wProtocol.frameFlagKeyframe) != 0
    }

    public var isGamingMode: Bool {
        (flags & W2wProtocol.frameFlagGamingMode) != 0
    }

    public var rotationDeg: UInt16 {
        W2wProtocol.rotationDeg(fromFlags: flags)
    }

    public func withRotationDeg(_ deg: UInt16) -> MediaFrameHeader {
        var copy = self
        copy.flags = W2wProtocol.flagsWithRotation(baseFlags: copy.flags, rotationDeg: deg)
        return copy
    }

    public func encode() -> Data {
        var buf = [UInt8](repeating: 0, count: W2wProtocol.mediaFrameHeaderLen)
        buf[0] = W2wProtocol.mediaFrameMagic[0]
        buf[1] = W2wProtocol.mediaFrameMagic[1]
        buf[2] = codec.rawValue
        buf[3] = flags
        BigEndianIO.writeU16(width, to: &buf, at: 4)
        BigEndianIO.writeU16(height, to: &buf, at: 6)
        BigEndianIO.writeU32(seq, to: &buf, at: 8)
        BigEndianIO.writeU64(timestampMs, to: &buf, at: 12)
        BigEndianIO.writeU32(payloadLen, to: &buf, at: 20)
        return Data(buf)
    }

    public static func decode(_ data: Data) throws -> MediaFrameHeader {
        guard data.count >= W2wProtocol.mediaFrameHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: W2wProtocol.mediaFrameHeaderLen, actual: data.count)
        }
        let b0 = data[data.startIndex]
        let b1 = data[data.startIndex + 1]
        guard b0 == W2wProtocol.mediaFrameMagic[0] && b1 == W2wProtocol.mediaFrameMagic[1] else {
            throw W2wProtoError.invalidMagic(String(format: "0x%02X 0x%02X (expected W2)", b0, b1))
        }
        let codec = try VideoCodec.fromWireByte(data[data.startIndex + 2])
        let flags = data[data.startIndex + 3]
        let width = BigEndianIO.readU16(data, at: 4)
        let height = BigEndianIO.readU16(data, at: 6)
        let seq = BigEndianIO.readU32(data, at: 8)
        let timestampMs = BigEndianIO.readU64(data, at: 12)
        let payloadLen = BigEndianIO.readU32(data, at: 20)
        guard Int(payloadLen) <= W2wProtocol.maxMediaFramePayload else {
            throw W2wProtoError.payloadTooLarge(limit: W2wProtocol.maxMediaFramePayload)
        }
        return MediaFrameHeader(
            codec: codec,
            flags: flags,
            width: width,
            height: height,
            seq: seq,
            timestampMs: timestampMs,
            payloadLen: payloadLen
        )
    }
}

public struct MediaFrame: Equatable, Sendable {
    public var header: MediaFrameHeader
    public var payload: Data

    public init(header: MediaFrameHeader, payload: Data) {
        self.header = header
        self.payload = payload
    }

    public init(
        codec: VideoCodec,
        keyframe: Bool,
        width: UInt16,
        height: UInt16,
        seq: UInt32,
        timestampMs: UInt64,
        payload: Data,
        rotationDeg: UInt16 = 0,
        gamingMode: Bool = false
    ) throws {
        guard payload.count <= W2wProtocol.maxMediaFramePayload else {
            throw W2wProtoError.payloadTooLarge(limit: W2wProtocol.maxMediaFramePayload)
        }
        self.header = MediaFrameHeader(
            codec: codec,
            flags: W2wProtocol.makeFlags(keyframe: keyframe, rotationDeg: rotationDeg, gamingMode: gamingMode),
            width: width,
            height: height,
            seq: seq,
            timestampMs: timestampMs,
            payloadLen: UInt32(payload.count)
        )
        self.payload = payload
    }

    public func encode() throws -> Data {
        guard payload.count == Int(header.payloadLen) else {
            throw W2wProtoError.payloadLengthMismatch(declared: Int(header.payloadLen), actual: payload.count)
        }
        var out = Data(capacity: W2wProtocol.mediaFrameHeaderLen + payload.count)
        out.append(header.encode())
        out.append(payload)
        return out
    }

    public static func decode(_ data: Data) throws -> MediaFrame {
        let header = try MediaFrameHeader.decode(data)
        let expected = W2wProtocol.mediaFrameHeaderLen + Int(header.payloadLen)
        guard data.count >= expected else {
            throw W2wProtoError.payloadLengthMismatch(
                declared: Int(header.payloadLen),
                actual: max(0, data.count - W2wProtocol.mediaFrameHeaderLen)
            )
        }
        let start = data.startIndex + W2wProtocol.mediaFrameHeaderLen
        let end = start + Int(header.payloadLen)
        return MediaFrame(header: header, payload: Data(data[start..<end]))
    }
}

// MARK: - 6-Byte Big-Endian "WK" Control Frame Framing

/// Fixed 6-byte big-endian control stream framing (`"WK"` + `UInt32` payload length).
public enum ControlStreamFraming {
    public static func encodeHeader(payloadLength: Int) throws -> Data {
        guard payloadLength > 0 && payloadLength <= W2wProtocol.maxControlPayload else {
            throw W2wProtoError.payloadTooLarge(limit: W2wProtocol.maxControlPayload)
        }
        var buf = [UInt8](repeating: 0, count: W2wProtocol.controlStreamHeaderLen)
        buf[0] = W2wProtocol.controlStreamMagic[0]
        buf[1] = W2wProtocol.controlStreamMagic[1]
        BigEndianIO.writeU32(UInt32(payloadLength), to: &buf, at: 2)
        return Data(buf)
    }

    public static func encode(_ message: ControlMessage) throws -> Data {
        let jsonData = try message.toJsonData()
        let header = try encodeHeader(payloadLength: jsonData.count)
        var out = Data(capacity: header.count + jsonData.count)
        out.append(header)
        out.append(jsonData)
        return out
    }

    public static func decodeHeader(_ data: Data) throws -> Int {
        guard data.count >= W2wProtocol.controlStreamHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: W2wProtocol.controlStreamHeaderLen, actual: data.count)
        }
        let b0 = data[data.startIndex]
        let b1 = data[data.startIndex + 1]
        guard b0 == W2wProtocol.controlStreamMagic[0] && b1 == W2wProtocol.controlStreamMagic[1] else {
            throw W2wProtoError.invalidMagic(String(format: "0x%02X 0x%02X (expected WK)", b0, b1))
        }
        let len = Int(BigEndianIO.readU32(data, at: 2))
        guard len > 0 && len <= W2wProtocol.maxControlPayload else {
            throw W2wProtoError.payloadTooLarge(limit: W2wProtocol.maxControlPayload)
        }
        return len
    }

    public static func decode(_ data: Data) throws -> ControlMessage? {
        let payloadLen = try decodeHeader(data)
        let needed = W2wProtocol.controlStreamHeaderLen + payloadLen
        guard data.count >= needed else {
            throw W2wProtoError.bufferTooShort(needed: needed, actual: data.count)
        }
        let start = data.startIndex + W2wProtocol.controlStreamHeaderLen
        let payload = Data(data[start..<(start + payloadLen)])
        return try ControlMessage.fromJsonTolerant(payload)
    }
}

// MARK: - 20-Byte Big-Endian "WA" Audio Frame Header

/// Fixed 20-byte big-endian audio frame header (`"WA"`), byte-identical with Rust `w2w-proto`.
///
/// Layout:
/// - `[0..2]`   `magic`: `"WA"` (`[0x57, 0x41]`)
/// - `[2]`      `codec`: `1=Pcm16`, `2=Adpcm`, `3=Opus`
/// - `[3]`      `channels`: `1` or `2`
/// - `[4..6]`   `sampleRateHz`: `UInt16` BE (e.g. 48000)
/// - `[6..8]`   `samplesPerChannel`: `UInt16` BE (e.g. 480)
/// - `[8..12]`  `seq`: `UInt32` BE
/// - `[12..16]` `timestampMsLow`: `UInt32` BE
/// - `[16..20]` `payloadLen`: `UInt32` BE
public struct AudioFrameHeader: Equatable, Sendable {
    public static let defaultSampleRate: UInt16 = 48_000
    public static let defaultChannels: UInt8 = 2
    public static let defaultFrameSamples: UInt16 = 480

    public var codec: AudioCodec
    public var channels: UInt8
    public var sampleRateHz: UInt16
    public var samplesPerChannel: UInt16
    public var seq: UInt32
    public var timestampMsLow: UInt32
    public var payloadLen: UInt32

    public init(
        codec: AudioCodec,
        channels: UInt8,
        sampleRateHz: UInt16,
        samplesPerChannel: UInt16,
        seq: UInt32,
        timestampMsLow: UInt32,
        payloadLen: UInt32
    ) {
        self.codec = codec
        self.channels = channels
        self.sampleRateHz = sampleRateHz
        self.samplesPerChannel = samplesPerChannel
        self.seq = seq
        self.timestampMsLow = timestampMsLow
        self.payloadLen = payloadLen
    }

    public func validate() throws {
        guard channels == 1 || channels == 2 else {
            throw W2wProtoError.invalidField("audio channels must be 1 or 2, got \(channels)")
        }
        guard sampleRateHz > 0 else {
            throw W2wProtoError.invalidField("audio sample_rate_hz must be non-zero")
        }
        guard samplesPerChannel > 0 else {
            throw W2wProtoError.invalidField("audio samples_per_channel must be non-zero")
        }
        guard Int(payloadLen) <= W2wProtocol.maxAudioFramePayload else {
            throw W2wProtoError.payloadTooLarge(limit: W2wProtocol.maxAudioFramePayload)
        }
    }

    public func encode() throws -> Data {
        try validate()
        var buf = [UInt8](repeating: 0, count: W2wProtocol.audioFrameHeaderLen)
        buf[0] = W2wProtocol.audioFrameMagic[0]
        buf[1] = W2wProtocol.audioFrameMagic[1]
        buf[2] = codec.rawValue
        buf[3] = channels
        BigEndianIO.writeU16(sampleRateHz, to: &buf, at: 4)
        BigEndianIO.writeU16(samplesPerChannel, to: &buf, at: 6)
        BigEndianIO.writeU32(seq, to: &buf, at: 8)
        BigEndianIO.writeU32(timestampMsLow, to: &buf, at: 12)
        BigEndianIO.writeU32(payloadLen, to: &buf, at: 16)
        return Data(buf)
    }

    public static func decode(_ data: Data) throws -> AudioFrameHeader {
        guard data.count >= W2wProtocol.audioFrameHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: W2wProtocol.audioFrameHeaderLen, actual: data.count)
        }
        let b0 = data[data.startIndex]
        let b1 = data[data.startIndex + 1]
        guard b0 == W2wProtocol.audioFrameMagic[0] && b1 == W2wProtocol.audioFrameMagic[1] else {
            throw W2wProtoError.invalidMagic(String(format: "0x%02X 0x%02X (expected WA)", b0, b1))
        }
        let codec = try AudioCodec.fromWireByte(data[data.startIndex + 2])
        let channels = data[data.startIndex + 3]
        let sampleRateHz = BigEndianIO.readU16(data, at: 4)
        let samplesPerChannel = BigEndianIO.readU16(data, at: 6)
        let seq = BigEndianIO.readU32(data, at: 8)
        let timestampMsLow = BigEndianIO.readU32(data, at: 12)
        let payloadLen = BigEndianIO.readU32(data, at: 16)

        let header = AudioFrameHeader(
            codec: codec,
            channels: channels,
            sampleRateHz: sampleRateHz,
            samplesPerChannel: samplesPerChannel,
            seq: seq,
            timestampMsLow: timestampMsLow,
            payloadLen: payloadLen
        )
        try header.validate()
        return header
    }
}

public struct AudioFrame: Equatable, Sendable {
    public var header: AudioFrameHeader
    public var payload: Data

    public init(header: AudioFrameHeader, payload: Data) {
        self.header = header
        self.payload = payload
    }

    public init(
        codec: AudioCodec,
        channels: UInt8,
        sampleRateHz: UInt16,
        samplesPerChannel: UInt16,
        seq: UInt32,
        timestampMsLow: UInt32,
        payload: Data
    ) throws {
        guard payload.count <= W2wProtocol.maxAudioFramePayload else {
            throw W2wProtoError.payloadTooLarge(limit: W2wProtocol.maxAudioFramePayload)
        }
        let header = AudioFrameHeader(
            codec: codec,
            channels: channels,
            sampleRateHz: sampleRateHz,
            samplesPerChannel: samplesPerChannel,
            seq: seq,
            timestampMsLow: timestampMsLow,
            payloadLen: UInt32(payload.count)
        )
        try header.validate()
        self.header = header
        self.payload = payload
    }

    public func encode() throws -> Data {
        guard payload.count == Int(header.payloadLen) else {
            throw W2wProtoError.payloadLengthMismatch(declared: Int(header.payloadLen), actual: payload.count)
        }
        var out = Data(capacity: W2wProtocol.audioFrameHeaderLen + payload.count)
        out.append(try header.encode())
        out.append(payload)
        return out
    }

    public static func decode(_ data: Data) throws -> AudioFrame {
        let header = try AudioFrameHeader.decode(data)
        let declared = Int(header.payloadLen)
        let actual = data.count - W2wProtocol.audioFrameHeaderLen
        guard actual == declared else {
            throw W2wProtoError.payloadLengthMismatch(declared: declared, actual: actual)
        }
        let start = data.startIndex + W2wProtocol.audioFrameHeaderLen
        return AudioFrame(header: header, payload: Data(data[start..<(start + declared)]))
    }
}
