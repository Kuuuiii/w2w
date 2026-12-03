import Foundation

// MARK: - Gaming UDP Wire Constants (aligned with crates/w2w-proto/src/gaming/mod.rs)

public enum GamingUdpConstants {
    public static let envelopeHeaderLen: Int = 12
    public static let gcmTagLen: Int = 16
    public static let maxDatagramLen: Int = 1200
    public static let maxPlaintextLen: Int = maxDatagramLen - envelopeHeaderLen - gcmTagLen // 1172
    public static let mediaDataHeaderLen: Int = 26
    public static let maxShardPayload: Int = maxPlaintextLen - mediaDataHeaderLen // 1146
    public static let fecHeaderLen: Int = 14
    public static let inputPayloadLen: Int = 24
    public static let nackMaxMissing: Int = 32
    public static let feedbackLen: Int = 24
    public static let probeLen: Int = 16
    public static let feedbackFlagRequestIdr: UInt16 = 0x0001

    public static let reassemblerSlots: Int = 4
    public static let maxShardsPerFrame: Int = 1024
    public static let maxParityShards: Int = 128
    public static let retransmitRingSlots: Int = 8
    public static let nackRttThresholdUs: UInt64 = 4_000
}

// MARK: - "W2U" Packet Types & 12-Byte Envelope Header

public enum UdpPacketType: UInt8, Equatable, Hashable, Sendable {
    case mediaData = 0x01
    case fecParity = 0x02
    case nack = 0x03
    case feedback = 0x04
    case probePing = 0x05
    case probePong = 0x06
    case audioData = 0x07

    public static func fromWireByte(_ value: UInt8) throws -> UdpPacketType {
        guard let t = UdpPacketType(rawValue: value) else {
            throw W2wProtoError.invalidField(String(format: "unknown udp packet type: 0x%02x", value))
        }
        return t
    }
}

public struct UdpEnvelopeHeader: Equatable, Sendable {
    public var magic: [UInt8] // 3 bytes: "W2U" or "W2I"
    public var packetType: UInt8
    public var packetSeq: UInt64

    public init(magic: [UInt8], packetType: UInt8, packetSeq: UInt64) {
        self.magic = magic
        self.packetType = packetType
        self.packetSeq = packetSeq
    }

    public var isInputEnvelope: Bool {
        magic == W2wProtocol.udpInputMagic
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        guard dst.count - offset >= GamingUdpConstants.envelopeHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.envelopeHeaderLen, actual: dst.count - offset)
        }
        guard magic.count == 3 else {
            throw W2wProtoError.invalidMagic("UDP envelope magic must be 3 bytes")
        }
        dst[offset] = magic[0]
        dst[offset + 1] = magic[1]
        dst[offset + 2] = magic[2]
        dst[offset + 3] = packetType
        BigEndianIO.writeU64(packetSeq, to: &dst, at: offset + 4)
        return GamingUdpConstants.envelopeHeaderLen
    }

    public func encode() throws -> Data {
        var buf = [UInt8](repeating: 0, count: GamingUdpConstants.envelopeHeaderLen)
        _ = try encodeInto(&buf)
        return Data(buf)
    }

    public static func decode(_ src: [UInt8], offset: Int = 0) throws -> UdpEnvelopeHeader {
        guard src.count - offset >= GamingUdpConstants.envelopeHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.envelopeHeaderLen, actual: src.count - offset)
        }
        let magic = [src[offset], src[offset + 1], src[offset + 2]]
        guard magic == W2wProtocol.udpMediaMagic || magic == W2wProtocol.udpInputMagic else {
            throw W2wProtoError.invalidMagic("Invalid UDP envelope magic: \(magic)")
        }
        let packetType = src[offset + 3]
        let packetSeq = BigEndianIO.readU64(src, at: offset + 4)
        return UdpEnvelopeHeader(magic: magic, packetType: packetType, packetSeq: packetSeq)
    }

    public static func decode(_ data: Data) throws -> UdpEnvelopeHeader {
        try decode(Array(data.prefix(GamingUdpConstants.envelopeHeaderLen)))
    }
}

// MARK: - 26-Byte MediaDataHeader

public struct MediaDataHeader: Equatable, Sendable {
    public var frameSeq: UInt32
    public var shardIdx: UInt16
    public var dataShards: UInt16
    public var parityShards: UInt16
    public var codec: UInt8
    public var flags: UInt8
    public var width: UInt16
    public var height: UInt16
    public var timestampUs: UInt64
    public var shardLen: UInt16

    public init(
        frameSeq: UInt32,
        shardIdx: UInt16,
        dataShards: UInt16,
        parityShards: UInt16,
        codec: UInt8,
        flags: UInt8,
        width: UInt16,
        height: UInt16,
        timestampUs: UInt64,
        shardLen: UInt16
    ) {
        self.frameSeq = frameSeq
        self.shardIdx = shardIdx
        self.dataShards = dataShards
        self.parityShards = parityShards
        self.codec = codec
        self.flags = flags
        self.width = width
        self.height = height
        self.timestampUs = timestampUs
        self.shardLen = shardLen
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        guard dst.count - offset >= GamingUdpConstants.mediaDataHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.mediaDataHeaderLen, actual: dst.count - offset)
        }
        guard dataShards > 0 && shardIdx < dataShards else {
            throw W2wProtoError.invalidField("invalid media shard index \(shardIdx)/\(dataShards)")
        }
        guard Int(shardLen) <= GamingUdpConstants.maxShardPayload else {
            throw W2wProtoError.invalidField("shard_len \(shardLen) exceeds max \(GamingUdpConstants.maxShardPayload)")
        }
        BigEndianIO.writeU32(frameSeq, to: &dst, at: offset)
        BigEndianIO.writeU16(shardIdx, to: &dst, at: offset + 4)
        BigEndianIO.writeU16(dataShards, to: &dst, at: offset + 6)
        BigEndianIO.writeU16(parityShards, to: &dst, at: offset + 8)
        dst[offset + 10] = codec
        dst[offset + 11] = flags
        BigEndianIO.writeU16(width, to: &dst, at: offset + 12)
        BigEndianIO.writeU16(height, to: &dst, at: offset + 14)
        BigEndianIO.writeU64(timestampUs, to: &dst, at: offset + 16)
        BigEndianIO.writeU16(shardLen, to: &dst, at: offset + 24)
        return GamingUdpConstants.mediaDataHeaderLen
    }

    public static func decode(_ src: [UInt8], offset: Int = 0) throws -> MediaDataHeader {
        guard src.count - offset >= GamingUdpConstants.mediaDataHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.mediaDataHeaderLen, actual: src.count - offset)
        }
        let frameSeq = BigEndianIO.readU32(src, at: offset)
        let shardIdx = BigEndianIO.readU16(src, at: offset + 4)
        let dataShards = BigEndianIO.readU16(src, at: offset + 6)
        let parityShards = BigEndianIO.readU16(src, at: offset + 8)
        let codec = src[offset + 10]
        let flags = src[offset + 11]
        let width = BigEndianIO.readU16(src, at: offset + 12)
        let height = BigEndianIO.readU16(src, at: offset + 14)
        let timestampUs = BigEndianIO.readU64(src, at: offset + 16)
        let shardLen = BigEndianIO.readU16(src, at: offset + 24)

        guard dataShards > 0 && shardIdx < dataShards else {
            throw W2wProtoError.invalidField("invalid media shard index \(shardIdx)/\(dataShards)")
        }
        guard Int(shardLen) <= GamingUdpConstants.maxShardPayload else {
            throw W2wProtoError.invalidField("shard_len \(shardLen) exceeds max \(GamingUdpConstants.maxShardPayload)")
        }
        return MediaDataHeader(
            frameSeq: frameSeq,
            shardIdx: shardIdx,
            dataShards: dataShards,
            parityShards: parityShards,
            codec: codec,
            flags: flags,
            width: width,
            height: height,
            timestampUs: timestampUs,
            shardLen: shardLen
        )
    }
}

// MARK: - 14-Byte FecParityHeader

public struct FecParityHeader: Equatable, Sendable {
    public var frameSeq: UInt32
    public var parityIdx: UInt16
    public var dataShards: UInt16
    public var parityShards: UInt16
    public var parityLen: UInt16
    public var lastShardLen: UInt16

    public init(
        frameSeq: UInt32,
        parityIdx: UInt16,
        dataShards: UInt16,
        parityShards: UInt16,
        parityLen: UInt16,
        lastShardLen: UInt16
    ) {
        self.frameSeq = frameSeq
        self.parityIdx = parityIdx
        self.dataShards = dataShards
        self.parityShards = parityShards
        self.parityLen = parityLen
        self.lastShardLen = lastShardLen
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        guard dst.count - offset >= GamingUdpConstants.fecHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.fecHeaderLen, actual: dst.count - offset)
        }
        guard dataShards > 0 && parityShards > 0 && parityIdx < parityShards else {
            throw W2wProtoError.invalidField("invalid fec parity index \(parityIdx)/\(parityShards)")
        }
        guard Int(parityLen) <= GamingUdpConstants.maxShardPayload && lastShardLen <= parityLen else {
            throw W2wProtoError.invalidField("invalid fec lengths parity_len=\(parityLen) last_shard_len=\(lastShardLen)")
        }
        BigEndianIO.writeU32(frameSeq, to: &dst, at: offset)
        BigEndianIO.writeU16(parityIdx, to: &dst, at: offset + 4)
        BigEndianIO.writeU16(dataShards, to: &dst, at: offset + 6)
        BigEndianIO.writeU16(parityShards, to: &dst, at: offset + 8)
        BigEndianIO.writeU16(parityLen, to: &dst, at: offset + 10)
        BigEndianIO.writeU16(lastShardLen, to: &dst, at: offset + 12)
        return GamingUdpConstants.fecHeaderLen
    }

    public static func decode(_ src: [UInt8], offset: Int = 0) throws -> FecParityHeader {
        guard src.count - offset >= GamingUdpConstants.fecHeaderLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.fecHeaderLen, actual: src.count - offset)
        }
        let frameSeq = BigEndianIO.readU32(src, at: offset)
        let parityIdx = BigEndianIO.readU16(src, at: offset + 4)
        let dataShards = BigEndianIO.readU16(src, at: offset + 6)
        let parityShards = BigEndianIO.readU16(src, at: offset + 8)
        let parityLen = BigEndianIO.readU16(src, at: offset + 10)
        let lastShardLen = BigEndianIO.readU16(src, at: offset + 12)

        guard dataShards > 0 && parityShards > 0 && parityIdx < parityShards else {
            throw W2wProtoError.invalidField("invalid fec parity index \(parityIdx)/\(parityShards)")
        }
        guard Int(parityLen) <= GamingUdpConstants.maxShardPayload && lastShardLen <= parityLen else {
            throw W2wProtoError.invalidField("invalid fec lengths parity_len=\(parityLen) last_shard_len=\(lastShardLen)")
        }
        return FecParityHeader(
            frameSeq: frameSeq,
            parityIdx: parityIdx,
            dataShards: dataShards,
            parityShards: parityShards,
            parityLen: parityLen,
            lastShardLen: lastShardLen
        )
    }
}

// MARK: - Selective NackPacket (6 + 2*count bytes)

public struct NackPacket: Equatable, Sendable {
    public var frameSeq: UInt32
    public var missing: [UInt16]

    public init(frameSeq: UInt32, missing: [UInt16] = []) {
        self.frameSeq = frameSeq
        self.missing = Array(missing.prefix(GamingUdpConstants.nackMaxMissing))
    }

    @discardableResult
    public mutating func push(_ shardIdx: UInt16) -> Bool {
        guard missing.count < GamingUdpConstants.nackMaxMissing else { return false }
        missing.append(shardIdx)
        return true
    }

    public var encodedLen: Int {
        6 + 2 * min(missing.count, GamingUdpConstants.nackMaxMissing)
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        let count = missing.count
        guard count <= GamingUdpConstants.nackMaxMissing else {
            throw W2wProtoError.invalidField("nack count \(count) exceeds max \(GamingUdpConstants.nackMaxMissing)")
        }
        let needed = 6 + 2 * count
        guard dst.count - offset >= needed else {
            throw W2wProtoError.bufferTooShort(needed: needed, actual: dst.count - offset)
        }
        BigEndianIO.writeU32(frameSeq, to: &dst, at: offset)
        BigEndianIO.writeU16(UInt16(count), to: &dst, at: offset + 4)
        for (i, shard) in missing.enumerated() {
            BigEndianIO.writeU16(shard, to: &dst, at: offset + 6 + i * 2)
        }
        return needed
    }

    public static func decode(_ src: [UInt8], offset: Int = 0, length: Int? = nil) throws -> NackPacket {
        let avail = (length ?? (src.count - offset))
        guard avail >= 6 && offset + avail <= src.count else {
            throw W2wProtoError.bufferTooShort(needed: 6, actual: avail)
        }
        let frameSeq = BigEndianIO.readU32(src, at: offset)
        let count = Int(BigEndianIO.readU16(src, at: offset + 4))
        guard count <= GamingUdpConstants.nackMaxMissing else {
            throw W2wProtoError.invalidField("nack count \(count) exceeds max \(GamingUdpConstants.nackMaxMissing)")
        }
        let needed = 6 + 2 * count
        guard avail >= needed else {
            throw W2wProtoError.bufferTooShort(needed: needed, actual: avail)
        }
        var missing: [UInt16] = []
        missing.reserveCapacity(count)
        for i in 0..<count {
            missing.append(BigEndianIO.readU16(src, at: offset + 6 + i * 2))
        }
        return NackPacket(frameSeq: frameSeq, missing: missing)
    }
}

// MARK: - 24-Byte FeedbackPacket

public struct FeedbackPacket: Equatable, Sendable {
    public var lastFrameSeq: UInt32
    public var echoedTsUs: UInt64
    public var recvDeltaUs: Int32
    public var lossPermille: UInt16
    public var recvBitrateKbps: UInt32
    public var flags: UInt16

    public init(
        lastFrameSeq: UInt32,
        echoedTsUs: UInt64,
        recvDeltaUs: Int32,
        lossPermille: UInt16,
        recvBitrateKbps: UInt32,
        flags: UInt16 = 0
    ) {
        self.lastFrameSeq = lastFrameSeq
        self.echoedTsUs = echoedTsUs
        self.recvDeltaUs = recvDeltaUs
        self.lossPermille = lossPermille
        self.recvBitrateKbps = recvBitrateKbps
        self.flags = flags
    }

    public var requestsIdr: Bool {
        (flags & GamingUdpConstants.feedbackFlagRequestIdr) != 0
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        guard dst.count - offset >= GamingUdpConstants.feedbackLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.feedbackLen, actual: dst.count - offset)
        }
        BigEndianIO.writeU32(lastFrameSeq, to: &dst, at: offset)
        BigEndianIO.writeU64(echoedTsUs, to: &dst, at: offset + 4)
        BigEndianIO.writeI32(recvDeltaUs, to: &dst, at: offset + 12)
        BigEndianIO.writeU16(lossPermille, to: &dst, at: offset + 16)
        BigEndianIO.writeU32(recvBitrateKbps, to: &dst, at: offset + 18)
        BigEndianIO.writeU16(flags, to: &dst, at: offset + 22)
        return GamingUdpConstants.feedbackLen
    }

    public static func decode(_ src: [UInt8], offset: Int = 0) throws -> FeedbackPacket {
        guard src.count - offset >= GamingUdpConstants.feedbackLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.feedbackLen, actual: src.count - offset)
        }
        return FeedbackPacket(
            lastFrameSeq: BigEndianIO.readU32(src, at: offset),
            echoedTsUs: BigEndianIO.readU64(src, at: offset + 4),
            recvDeltaUs: BigEndianIO.readI32(src, at: offset + 12),
            lossPermille: BigEndianIO.readU16(src, at: offset + 16),
            recvBitrateKbps: BigEndianIO.readU32(src, at: offset + 18),
            flags: BigEndianIO.readU16(src, at: offset + 22)
        )
    }
}

// MARK: - 16-Byte ProbePacket

public struct ProbePacket: Equatable, Sendable {
    public var nonce: UInt64
    public var sentUs: UInt64

    public init(nonce: UInt64, sentUs: UInt64) {
        self.nonce = nonce
        self.sentUs = sentUs
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        guard dst.count - offset >= GamingUdpConstants.probeLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.probeLen, actual: dst.count - offset)
        }
        BigEndianIO.writeU64(nonce, to: &dst, at: offset)
        BigEndianIO.writeU64(sentUs, to: &dst, at: offset + 8)
        return GamingUdpConstants.probeLen
    }

    public static func decode(_ src: [UInt8], offset: Int = 0) throws -> ProbePacket {
        guard src.count - offset >= GamingUdpConstants.probeLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.probeLen, actual: src.count - offset)
        }
        return ProbePacket(
            nonce: BigEndianIO.readU64(src, at: offset),
            sentUs: BigEndianIO.readU64(src, at: offset + 8)
        )
    }
}

// MARK: - "W2I" 24-Byte Binary Gaming Input Packets

public enum GamingInputOpcode: UInt8, Equatable, Hashable, Sendable {
    case mouseRel = 0x01
    case mouseAbs = 0x02
    case keyScan = 0x03
    case gamepadState = 0x04

    public static func fromWireByte(_ value: UInt8) throws -> GamingInputOpcode {
        guard let op = GamingInputOpcode(rawValue: value) else {
            throw W2wProtoError.invalidField(String(format: "unknown gaming input opcode: 0x%02x", value))
        }
        return op
    }
}

public enum GamingInputPacket: Equatable, Sendable {
    case mouseRel(
        inputSeq: UInt32,
        tsUsLow: UInt32,
        dx: Int32,
        dy: Int32,
        buttonsMask: UInt8,
        changedMask: UInt8,
        wheelV: Int16,
        wheelH: Int16
    )
    case mouseAbs(
        inputSeq: UInt32,
        tsUsLow: UInt32,
        xU16: UInt16,
        yU16: UInt16,
        action: UInt8,
        button: UInt8,
        wheelV: Int16
    )
    case keyScan(
        inputSeq: UInt32,
        tsUsLow: UInt32,
        hidUsage: UInt8,
        pressed: Bool,
        modifiers: UInt8,
        activeCount: UInt8,
        activeKeys: [UInt8] // 6 bytes
    )
    case gamepadState(
        inputSeq: UInt32,
        tsUsLow: UInt32,
        buttons: UInt16,
        lt: UInt8,
        rt: UInt8,
        lx: Int16,
        ly: Int16,
        rx: Int16,
        ry: Int16
    )

    public var opcode: GamingInputOpcode {
        switch self {
        case .mouseRel: return .mouseRel
        case .mouseAbs: return .mouseAbs
        case .keyScan: return .keyScan
        case .gamepadState: return .gamepadState
        }
    }

    public func encodeInto(_ dst: inout [UInt8], offset: Int = 0) throws -> Int {
        guard dst.count - offset >= GamingUdpConstants.inputPayloadLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.inputPayloadLen, actual: dst.count - offset)
        }
        for i in 0..<GamingUdpConstants.inputPayloadLen {
            dst[offset + i] = 0
        }
        switch self {
        case let .mouseRel(inputSeq, tsUsLow, dx, dy, buttonsMask, changedMask, wheelV, wheelH):
            BigEndianIO.writeU32(inputSeq, to: &dst, at: offset)
            BigEndianIO.writeU32(tsUsLow, to: &dst, at: offset + 4)
            BigEndianIO.writeI32(dx, to: &dst, at: offset + 8)
            BigEndianIO.writeI32(dy, to: &dst, at: offset + 12)
            dst[offset + 16] = buttonsMask
            dst[offset + 17] = changedMask
            BigEndianIO.writeI16(wheelV, to: &dst, at: offset + 18)
            BigEndianIO.writeI16(wheelH, to: &dst, at: offset + 20)

        case let .mouseAbs(inputSeq, tsUsLow, xU16, yU16, action, button, wheelV):
            BigEndianIO.writeU32(inputSeq, to: &dst, at: offset)
            BigEndianIO.writeU32(tsUsLow, to: &dst, at: offset + 4)
            BigEndianIO.writeU16(xU16, to: &dst, at: offset + 8)
            BigEndianIO.writeU16(yU16, to: &dst, at: offset + 10)
            dst[offset + 12] = action
            dst[offset + 13] = button
            BigEndianIO.writeI16(wheelV, to: &dst, at: offset + 14)

        case let .keyScan(inputSeq, tsUsLow, hidUsage, pressed, modifiers, activeCount, activeKeys):
            guard activeCount <= 6 else {
                throw W2wProtoError.invalidField("key_scan active_count \(activeCount) exceeds 6")
            }
            BigEndianIO.writeU32(inputSeq, to: &dst, at: offset)
            BigEndianIO.writeU32(tsUsLow, to: &dst, at: offset + 4)
            dst[offset + 8] = hidUsage
            dst[offset + 9] = pressed ? 1 : 0
            dst[offset + 10] = modifiers
            dst[offset + 11] = activeCount
            for i in 0..<min(6, activeKeys.count) {
                dst[offset + 12 + i] = activeKeys[i]
            }

        case let .gamepadState(inputSeq, tsUsLow, buttons, lt, rt, lx, ly, rx, ry):
            BigEndianIO.writeU32(inputSeq, to: &dst, at: offset)
            BigEndianIO.writeU32(tsUsLow, to: &dst, at: offset + 4)
            BigEndianIO.writeU16(buttons, to: &dst, at: offset + 8)
            dst[offset + 10] = lt
            dst[offset + 11] = rt
            BigEndianIO.writeI16(lx, to: &dst, at: offset + 12)
            BigEndianIO.writeI16(ly, to: &dst, at: offset + 14)
            BigEndianIO.writeI16(rx, to: &dst, at: offset + 16)
            BigEndianIO.writeI16(ry, to: &dst, at: offset + 18)
        }
        return GamingUdpConstants.inputPayloadLen
    }

    public static func decode(opcode: GamingInputOpcode, src: [UInt8], offset: Int = 0) throws -> GamingInputPacket {
        guard src.count - offset >= GamingUdpConstants.inputPayloadLen else {
            throw W2wProtoError.bufferTooShort(needed: GamingUdpConstants.inputPayloadLen, actual: src.count - offset)
        }
        let inputSeq = BigEndianIO.readU32(src, at: offset)
        let tsUsLow = BigEndianIO.readU32(src, at: offset + 4)
        switch opcode {
        case .mouseRel:
            return .mouseRel(
                inputSeq: inputSeq,
                tsUsLow: tsUsLow,
                dx: BigEndianIO.readI32(src, at: offset + 8),
                dy: BigEndianIO.readI32(src, at: offset + 12),
                buttonsMask: src[offset + 16],
                changedMask: src[offset + 17],
                wheelV: BigEndianIO.readI16(src, at: offset + 18),
                wheelH: BigEndianIO.readI16(src, at: offset + 20)
            )
        case .mouseAbs:
            return .mouseAbs(
                inputSeq: inputSeq,
                tsUsLow: tsUsLow,
                xU16: BigEndianIO.readU16(src, at: offset + 8),
                yU16: BigEndianIO.readU16(src, at: offset + 10),
                action: src[offset + 12],
                button: src[offset + 13],
                wheelV: BigEndianIO.readI16(src, at: offset + 14)
            )
        case .keyScan:
            let activeCount = src[offset + 11]
            guard activeCount <= 6 else {
                throw W2wProtoError.invalidField("key_scan active_count \(activeCount) exceeds 6")
            }
            let keys = Array(src[(offset + 12)..<(offset + 18)])
            return .keyScan(
                inputSeq: inputSeq,
                tsUsLow: tsUsLow,
                hidUsage: src[offset + 8],
                pressed: src[offset + 9] != 0,
                modifiers: src[offset + 10],
                activeCount: activeCount,
                activeKeys: keys
            )
        case .gamepadState:
            return .gamepadState(
                inputSeq: inputSeq,
                tsUsLow: tsUsLow,
                buttons: BigEndianIO.readU16(src, at: offset + 8),
                lt: src[offset + 10],
                rt: src[offset + 11],
                lx: BigEndianIO.readI16(src, at: offset + 12),
                ly: BigEndianIO.readI16(src, at: offset + 14),
                rx: BigEndianIO.readI16(src, at: offset + 16),
                ry: BigEndianIO.readI16(src, at: offset + 18)
            )
        }
    }
}

// MARK: - 6-KRO HID Key State Tracker & USB HID <-> Win VK Mapping

public struct KeyChange: Equatable, Sendable {
    public let hidUsage: UInt8
    public let pressed: Bool

    public init(hidUsage: UInt8, pressed: Bool) {
        self.hidUsage = hidUsage
        self.pressed = pressed
    }
}

/// 6-Key Rollover (6-KRO) tracker supporting both controller-side active snapshot generation
/// and host-side self-healing reconciliation under UDP packet loss.
public struct KeyState6Kro: Equatable, Sendable {
    private var held: [UInt8] = []

    public init() {}

    public var heldKeys: [UInt8] { held }

    public func isHeld(_ hidUsage: UInt8) -> Bool {
        hidUsage != 0 && held.contains(hidUsage)
    }

    /// Controller-side update: tracks up to 6 active HID usages and returns `(activeCount, activeKeys[6])`.
    public mutating func onKey(hidUsage: UInt8, pressed: Bool) -> (activeCount: UInt8, activeKeys: [UInt8]) {
        if hidUsage != 0 {
            if pressed {
                if !held.contains(hidUsage) {
                    if held.count >= 6 {
                        held.removeFirst()
                    }
                    held.append(hidUsage)
                }
            } else {
                held.removeAll { $0 == hidUsage }
            }
        }
        var padded = [UInt8](repeating: 0, count: 6)
        for i in 0..<min(6, held.count) {
            padded[i] = held[i]
        }
        return (UInt8(held.count), padded)
    }

    /// Host-side self-healing reconciliation against a remote 6-KRO snapshot.
    /// Emits releases first, then presses (matching `crates/w2w-proto/src/gaming/hid_kro.rs`).
    public mutating func reconcile(activeCount: UInt8, activeKeys: [UInt8]) -> [KeyChange] {
        var remote: [UInt8] = []
        let count = min(Int(activeCount), min(6, activeKeys.count))
        for i in 0..<count {
            let k = activeKeys[i]
            if k != 0 && !remote.contains(k) {
                remote.append(k)
            }
        }

        var changes: [KeyChange] = []
        for k in held where !remote.contains(k) {
            changes.append(KeyChange(hidUsage: k, pressed: false))
        }
        for k in remote where !held.contains(k) {
            changes.append(KeyChange(hidUsage: k, pressed: true))
        }

        held = remote
        return changes
    }

    public mutating func releaseAll() -> [KeyChange] {
        reconcile(activeCount: 0, activeKeys: [0, 0, 0, 0, 0, 0])
    }
}

public enum HidKeyMapper {
    public static func winVkToHidUsage(_ vk: UInt16) -> UInt8 {
        switch vk {
        case 0x41...0x5A: return UInt8(vk - 0x41 + 0x04)
        case 0x31...0x39: return UInt8(vk - 0x31 + 0x1E)
        case 0x30: return 0x27
        case 0x0D: return 0x28
        case 0x1B: return 0x29
        case 0x08: return 0x2A
        case 0x09: return 0x2B
        case 0x20: return 0x2C
        case 0xBD: return 0x2D
        case 0xBB: return 0x2E
        case 0xDB: return 0x2F
        case 0xDD: return 0x30
        case 0xDC: return 0x31
        case 0xBA: return 0x33
        case 0xDE: return 0x34
        case 0xC0: return 0x35
        case 0xBC: return 0x36
        case 0xBE: return 0x37
        case 0xBF: return 0x38
        case 0x14: return 0x39
        case 0x70...0x7B: return UInt8(vk - 0x70 + 0x3A)
        case 0x2C: return 0x46
        case 0x91: return 0x47
        case 0x13: return 0x48
        case 0x2D: return 0x49
        case 0x24: return 0x4A
        case 0x21: return 0x4B
        case 0x2E: return 0x4C
        case 0x23: return 0x4D
        case 0x22: return 0x4E
        case 0x27: return 0x4F
        case 0x25: return 0x50
        case 0x28: return 0x51
        case 0x26: return 0x52
        case 0x90: return 0x53
        case 0x6F: return 0x54
        case 0x6A: return 0x55
        case 0x6D: return 0x56
        case 0x6B: return 0x57
        case 0x61...0x69: return UInt8(vk - 0x61 + 0x59)
        case 0x60: return 0x62
        case 0x6E: return 0x63
        case 0x11, 0xA2: return 0xE0
        case 0x10, 0xA0: return 0xE1
        case 0x12, 0xA4: return 0xE2
        case 0x5B: return 0xE3
        case 0xA3: return 0xE4
        case 0xA1: return 0xE5
        case 0xA5: return 0xE6
        case 0x5C: return 0xE7
        default: return 0
        }
    }

    public static func hidUsageToWinVk(_ usage: UInt8) -> UInt16 {
        switch usage {
        case 0x04...0x1D: return UInt16(usage - 0x04) + 0x41
        case 0x1E...0x26: return UInt16(usage - 0x1E) + 0x31
        case 0x27: return 0x30
        case 0x28: return 0x0D
        case 0x29: return 0x1B
        case 0x2A: return 0x08
        case 0x2B: return 0x09
        case 0x2C: return 0x20
        case 0x2D: return 0xBD
        case 0x2E: return 0xBB
        case 0x2F: return 0xDB
        case 0x30: return 0xDD
        case 0x31, 0x32: return 0xDC
        case 0x33: return 0xBA
        case 0x34: return 0xDE
        case 0x35: return 0xC0
        case 0x36: return 0xBC
        case 0x37: return 0xBE
        case 0x38: return 0xBF
        case 0x39: return 0x14
        case 0x3A...0x45: return UInt16(usage - 0x3A) + 0x70
        case 0x46: return 0x2C
        case 0x47: return 0x91
        case 0x48: return 0x13
        case 0x49: return 0x2D
        case 0x4A: return 0x24
        case 0x4B: return 0x21
        case 0x4C: return 0x2E
        case 0x4D: return 0x23
        case 0x4E: return 0x22
        case 0x4F: return 0x27
        case 0x50: return 0x25
        case 0x51: return 0x28
        case 0x52: return 0x26
        case 0x53: return 0x90
        case 0x54: return 0x6F
        case 0x55: return 0x6A
        case 0x56: return 0x6D
        case 0x57: return 0x6B
        case 0x58: return 0x0D
        case 0x59...0x61: return UInt16(usage - 0x59) + 0x61
        case 0x62: return 0x60
        case 0x63: return 0x6E
        case 0xE0: return 0xA2
        case 0xE1: return 0xA0
        case 0xE2: return 0xA4
        case 0xE3: return 0x5B
        case 0xE4: return 0xA3
        case 0xE5: return 0xA1
        case 0xE6: return 0xA5
        case 0xE7: return 0x5C
        default: return 0
        }
    }
}
