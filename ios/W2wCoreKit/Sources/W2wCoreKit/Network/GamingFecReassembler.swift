import Foundation

// MARK: - Striped XOR FEC Builder (aligned with crates/w2w-core/src/gaming_udp/fec.rs)

public enum FecStripeBuilder {
    /// Compute parity shard count `P` for `dataShards` given `fecRatio` (`0.0` disables FEC).
    public static func computeParityCount(dataShards: Int, fecRatio: Float) -> Int {
        guard dataShards > 0, fecRatio.isFinite, fecRatio > 0 else { return 0 }
        let raw = Int(ceil(Double(dataShards) * Double(fecRatio)))
        return min(max(raw, 1), min(dataShards, GamingUdpConstants.maxParityShards))
    }

    /// Build striped XOR parity shard `parityIdx` (`0..<parityShards`) for `frameData`.
    /// Parity `p` XORs all data shards `i` where `i % parityShards == p`, zero-padding the final shard.
    public static func buildParity(
        frameSeq: UInt32,
        frameData: Data,
        strideLen: Int = GamingUdpConstants.maxShardPayload,
        parityShards: Int,
        parityIdx: Int
    ) throws -> (header: FecParityHeader, payload: Data) {
        guard !frameData.isEmpty else {
            throw W2wProtoError.invalidField("Cannot build FEC for empty frame")
        }
        guard strideLen > 0 && strideLen <= GamingUdpConstants.maxShardPayload else {
            throw W2wProtoError.invalidField("Invalid FEC strideLen \(strideLen)")
        }
        let dataShards = (frameData.count + strideLen - 1) / strideLen
        guard dataShards <= GamingUdpConstants.maxShardsPerFrame else {
            throw W2wProtoError.invalidField("Frame requires \(dataShards) shards, exceeding max \(GamingUdpConstants.maxShardsPerFrame)")
        }
        guard parityShards > 0 && parityIdx >= 0 && parityIdx < parityShards && parityShards <= GamingUdpConstants.maxParityShards else {
            throw W2wProtoError.invalidField("Invalid parityIdx \(parityIdx)/\(parityShards)")
        }

        let parityLen = (dataShards == 1) ? frameData.count : strideLen
        let lastShardLen = frameData.count - (dataShards - 1) * strideLen
        var parity = [UInt8](repeating: 0, count: parityLen)

        let bytes = Array(frameData)
        var shardIdx = parityIdx
        while shardIdx < dataShards {
            let start = shardIdx * strideLen
            let end = min(start + strideLen, bytes.count)
            let count = end - start
            for b in 0..<count {
                parity[b] ^= bytes[start + b]
            }
            shardIdx += parityShards
        }

        let header = FecParityHeader(
            frameSeq: frameSeq,
            parityIdx: UInt16(parityIdx),
            dataShards: UInt16(dataShards),
            parityShards: UInt16(parityShards),
            parityLen: UInt16(parityLen),
            lastShardLen: UInt16(lastShardLen)
        )
        return (header, Data(parity))
    }
}

// MARK: - 8-Slot Sender-Side O(1) Retransmit Ring

public struct RetransmitFrameMeta: Equatable, Sendable {
    public var frameSeq: UInt32
    public var codec: UInt8
    public var flags: UInt8
    public var width: UInt16
    public var height: UInt16
    public var timestampUs: UInt64
    public var strideLen: UInt16
    public var parityShards: UInt16

    public init(
        frameSeq: UInt32,
        codec: UInt8,
        flags: UInt8,
        width: UInt16,
        height: UInt16,
        timestampUs: UInt64,
        strideLen: UInt16 = UInt16(GamingUdpConstants.maxShardPayload),
        parityShards: UInt16 = 0
    ) {
        self.frameSeq = frameSeq
        self.codec = codec
        self.flags = flags
        self.width = width
        self.height = height
        self.timestampUs = timestampUs
        self.strideLen = strideLen
        self.parityShards = parityShards
    }
}

public final class UdpRetransmitRing: @unchecked Sendable {
    private struct Slot {
        var valid: Bool = false
        var meta: RetransmitFrameMeta = RetransmitFrameMeta(frameSeq: 0, codec: 0, flags: 0, width: 0, height: 0, timestampUs: 0)
        var dataShards: UInt16 = 0
        var data: Data = Data()
    }

    private var slots: [Slot] = Array(repeating: Slot(), count: GamingUdpConstants.retransmitRingSlots)

    public init() {}

    public func storeFrame(meta: RetransmitFrameMeta, data: Data) {
        guard !data.isEmpty else { return }
        let stride = min(max(Int(meta.strideLen), 1), GamingUdpConstants.maxShardPayload)
        let dataShards = (data.count + stride - 1) / stride
        guard dataShards <= Int(UInt16.max) else { return }

        var cleanMeta = meta
        cleanMeta.strideLen = UInt16(stride)
        let idx = Int(meta.frameSeq) & (GamingUdpConstants.retransmitRingSlots - 1)
        slots[idx] = Slot(valid: true, meta: cleanMeta, dataShards: UInt16(dataShards), data: data)
    }

    public func getShard(frameSeq: UInt32, shardIdx: UInt16) -> (header: MediaDataHeader, payload: Data)? {
        let idx = Int(frameSeq) & (GamingUdpConstants.retransmitRingSlots - 1)
        let slot = slots[idx]
        guard slot.valid, slot.meta.frameSeq == frameSeq, shardIdx < slot.dataShards else {
            return nil
        }
        let stride = Int(slot.meta.strideLen)
        let start = Int(shardIdx) * stride
        guard start < slot.data.count else { return nil }
        let end = min(start + stride, slot.data.count)
        let slice = slot.data.subdata(in: start..<end)
        let header = MediaDataHeader(
            frameSeq: frameSeq,
            shardIdx: shardIdx,
            dataShards: slot.dataShards,
            parityShards: slot.meta.parityShards,
            codec: slot.meta.codec,
            flags: slot.meta.flags,
            width: slot.meta.width,
            height: slot.meta.height,
            timestampUs: slot.meta.timestampUs,
            shardLen: UInt16(slice.count)
        )
        return (header, slice)
    }
}

// MARK: - 4-Slot UDP Frame Reassembler with Striped XOR FEC Recovery & NACK/IDR

public struct CompletedFrameMeta: Equatable, Sendable {
    public let frameSeq: UInt32
    public let codec: UInt8
    public let flags: UInt8
    public let width: UInt16
    public let height: UInt16
    public let timestampUs: UInt64
    public let length: Int
}

public enum ReassemblyAction: Equatable, Sendable {
    case pending
    case completed(slotIndex: Int)
    case sendNack(NackPacket)
    case requestIdr
}

@inline(__always)
private func seqGt(_ a: UInt32, _ b: UInt32) -> Bool {
    Int32(bitPattern: a &- b) > 0
}

@inline(__always)
private func seqLe(_ a: UInt32, _ b: UInt32) -> Bool {
    Int32(bitPattern: a &- b) <= 0
}

/// 4-slot UDP video frame reassembler ring with automatic striped XOR FEC recovery
/// and RTT-adaptive selective NACK (`rtt < 4 ms`) vs IDR (`rtt >= 4 ms`) signaling.
public final class UdpMediaReassembler: @unchecked Sendable {
    private struct FrameSlot {
        var active: Bool = false
        var completed: Bool = false
        var frameSeq: UInt32 = 0
        var codec: UInt8 = 0
        var flags: UInt8 = 0
        var width: UInt16 = 0
        var height: UInt16 = 0
        var timestampUs: UInt64 = 0
        var dataShards: UInt16 = 0
        var parityShards: UInt16 = 0
        var strideLen: Int
        var strideConfirmed: Bool = false
        var lastShardLen: Int? = nil
        var lastShardStaged: Bool = false
        var lastShardStaging: [UInt8] = [UInt8](repeating: 0, count: GamingUdpConstants.maxShardPayload)
        var receivedDataCount: UInt16 = 0
        var receivedDataBits: [UInt64] = [UInt64](repeating: 0, count: GamingUdpConstants.maxShardsPerFrame / 64)
        var receivedParityBits: [UInt64] = [UInt64](repeating: 0, count: GamingUdpConstants.maxParityShards / 64)
        var dataBuf: [UInt8] = []
        var parityBuf: [UInt8] = [UInt8](repeating: 0, count: GamingUdpConstants.maxParityShards * GamingUdpConstants.maxShardPayload)
        var nackSent: Bool = false
        var idrRequested: Bool = false
        var totalFrameLen: Int = 0

        init(defaultStride: Int) {
            self.strideLen = defaultStride
        }

        mutating func reset(frameSeq: UInt32, dataShards: UInt16, parityShards: UInt16, defaultStride: Int) {
            active = true
            completed = false
            self.frameSeq = frameSeq
            codec = 0
            flags = 0
            width = 0
            height = 0
            timestampUs = 0
            self.dataShards = dataShards
            self.parityShards = parityShards
            strideLen = defaultStride
            strideConfirmed = false
            lastShardLen = nil
            lastShardStaged = false
            receivedDataCount = 0
            for i in receivedDataBits.indices { receivedDataBits[i] = 0 }
            for i in receivedParityBits.indices { receivedParityBits[i] = 0 }
            nackSent = false
            idrRequested = false
            totalFrameLen = 0
        }

        @inline(__always)
        func hasData(_ idx: Int) -> Bool {
            guard idx >= 0 && idx < GamingUdpConstants.maxShardsPerFrame else { return false }
            return (receivedDataBits[idx / 64] & (UInt64(1) << (idx % 64))) != 0
        }

        @inline(__always)
        mutating func markData(_ idx: Int) {
            guard idx >= 0 && idx < GamingUdpConstants.maxShardsPerFrame else { return }
            if !hasData(idx) {
                receivedDataBits[idx / 64] |= (UInt64(1) << (idx % 64))
                receivedDataCount += 1
            }
        }

        @inline(__always)
        func hasParity(_ p: Int) -> Bool {
            guard p >= 0 && p < GamingUdpConstants.maxParityShards else { return false }
            return (receivedParityBits[p / 64] & (UInt64(1) << (p % 64))) != 0
        }

        @inline(__always)
        mutating func markParity(_ p: Int) {
            guard p >= 0 && p < GamingUdpConstants.maxParityShards else { return }
            receivedParityBits[p / 64] |= (UInt64(1) << (p % 64))
        }

        mutating func ensureDataCapacity(_ required: Int) {
            if dataBuf.count < required {
                dataBuf.append(contentsOf: repeatElement(0, count: required - dataBuf.count))
            }
        }

        mutating func flushStagedLastShard() {
            guard lastShardStaged, strideConfirmed, let lastLen = lastShardLen else { return }
            let lastIdx = max(0, Int(dataShards) - 1)
            let offset = lastIdx * strideLen
            ensureDataCapacity(offset + lastLen)
            for b in 0..<lastLen {
                dataBuf[offset + b] = lastShardStaging[b]
            }
            lastShardStaged = false
        }

        mutating func tryRecoverStripes() -> Int {
            let k = Int(dataShards)
            let pTotal = min(Int(parityShards), GamingUdpConstants.maxParityShards)
            guard k > 0, pTotal > 0, strideConfirmed else { return 0 }
            flushStagedLastShard()

            var recoveredCount = 0
            for p in 0..<pTotal {
                guard hasParity(p) else { continue }
                var missingCount = 0
                var missingIdx = 0
                var i = p
                while i < k {
                    if !hasData(i) {
                        missingCount += 1
                        missingIdx = i
                        if missingCount > 1 { break }
                    }
                    i += pTotal
                }
                guard missingCount == 1 else { continue }

                let recoverLen: Int
                if missingIdx == k - 1 {
                    guard let lastLen = lastShardLen else { continue }
                    recoverLen = lastLen
                } else {
                    recoverLen = strideLen
                }

                let dstOff = missingIdx * strideLen
                ensureDataCapacity(dstOff + recoverLen)

                let parityOff = p * GamingUdpConstants.maxShardPayload
                for b in 0..<recoverLen {
                    dataBuf[dstOff + b] = parityBuf[parityOff + b]
                }

                var j = p
                while j < k {
                    if j != missingIdx {
                        let jLen = (j == k - 1) ? (lastShardLen ?? strideLen) : strideLen
                        let xorLen = min(recoverLen, jLen)
                        let srcOff = j * strideLen
                        for b in 0..<xorLen {
                            dataBuf[dstOff + b] ^= dataBuf[srcOff + b]
                        }
                    }
                    j += pTotal
                }

                markData(missingIdx)
                recoveredCount += 1
            }
            return recoveredCount
        }

        mutating func tryFinalize() -> Bool {
            let k = Int(dataShards)
            guard k > 0, Int(receivedDataCount) >= k, let lastLen = lastShardLen else {
                return false
            }
            if k == 1 {
                strideLen = lastLen
                strideConfirmed = true
            }
            guard strideConfirmed else { return false }
            flushStagedLastShard()
            totalFrameLen = (k - 1) * strideLen + lastLen
            completed = true
            return true
        }

        func buildNack() -> NackPacket {
            var nack = NackPacket(frameSeq: frameSeq)
            let k = Int(dataShards)
            for i in 0..<k {
                if !hasData(i) {
                    if !nack.push(UInt16(i)) { break }
                }
            }
            return nack
        }
    }

    private var slots: [FrameSlot]
    private let defaultStride: Int
    private var lastCompletedSeq: UInt32? = nil
    public var rttUs: UInt64 = 1_000
    public private(set) var totalFecRecovered: Int = 0

    public init(defaultStride: Int = GamingUdpConstants.maxShardPayload) {
        let clamped = min(max(defaultStride, 1), GamingUdpConstants.maxShardPayload)
        self.defaultStride = clamped
        self.slots = (0..<GamingUdpConstants.reassemblerSlots).map { _ in FrameSlot(defaultStride: clamped) }
    }

    public func frameData(slotIndex: Int) -> Data? {
        guard slotIndex >= 0 && slotIndex < slots.count else { return nil }
        let slot = slots[slotIndex]
        guard slot.active && slot.completed else { return nil }
        return Data(slot.dataBuf.prefix(slot.totalFrameLen))
    }

    public func frameMeta(slotIndex: Int) -> CompletedFrameMeta? {
        guard slotIndex >= 0 && slotIndex < slots.count else { return nil }
        let slot = slots[slotIndex]
        guard slot.active && slot.completed else { return nil }
        return CompletedFrameMeta(
            frameSeq: slot.frameSeq,
            codec: slot.codec,
            flags: slot.flags,
            width: slot.width,
            height: slot.height,
            timestampUs: slot.timestampUs,
            length: slot.totalFrameLen
        )
    }

    public func completedMediaFrame(slotIndex: Int) -> MediaFrame? {
        guard let meta = frameMeta(slotIndex: slotIndex),
              let data = frameData(slotIndex: slotIndex),
              let codec = VideoCodec(rawValue: meta.codec) else {
            return nil
        }
        let header = MediaFrameHeader(
            codec: codec,
            flags: meta.flags,
            width: meta.width,
            height: meta.height,
            seq: meta.frameSeq,
            timestampMs: meta.timestampUs / 1_000,
            payloadLen: UInt32(data.count)
        )
        return MediaFrame(header: header, payload: data)
    }

    public func releaseSlot(_ slotIndex: Int) {
        guard slotIndex >= 0 && slotIndex < slots.count else { return }
        slots[slotIndex].active = false
        slots[slotIndex].completed = false
    }

    public func pushDataShard(header: MediaDataHeader, payload: Data) -> ReassemblyAction {
        let k = Int(header.dataShards)
        let idx = Int(header.shardIdx)
        let shardLen = Int(header.shardLen)
        guard k > 0, k <= GamingUdpConstants.maxShardsPerFrame, idx < k, payload.count >= shardLen else {
            return .pending
        }
        if let lastDone = lastCompletedSeq, seqLe(header.frameSeq, lastDone) {
            return .pending
        }

        let (slotIdx, isNewSlot, evictedIncomplete) = findOrAllocateSlot(
            frameSeq: header.frameSeq,
            dataShards: header.dataShards,
            parityShards: header.parityShards
        )

        if slots[slotIdx].completed {
            return .pending
        }

        slots[slotIdx].codec = header.codec
        slots[slotIdx].flags = header.flags
        slots[slotIdx].width = header.width
        slots[slotIdx].height = header.height
        slots[slotIdx].timestampUs = header.timestampUs
        if slots[slotIdx].dataShards == 0 {
            slots[slotIdx].dataShards = header.dataShards
        }
        if header.parityShards > slots[slotIdx].parityShards {
            slots[slotIdx].parityShards = header.parityShards
        }

        let shardBytes = Array(payload.prefix(shardLen))
        if idx == k - 1 {
            slots[slotIdx].lastShardLen = shardLen
            if k == 1 {
                slots[slotIdx].strideLen = shardLen
                slots[slotIdx].strideConfirmed = true
                slots[slotIdx].ensureDataCapacity(shardLen)
                for b in 0..<shardLen { slots[slotIdx].dataBuf[b] = shardBytes[b] }
            } else if slots[slotIdx].strideConfirmed {
                let off = idx * slots[slotIdx].strideLen
                slots[slotIdx].ensureDataCapacity(off + shardLen)
                for b in 0..<shardLen { slots[slotIdx].dataBuf[off + b] = shardBytes[b] }
            } else {
                for b in 0..<shardLen { slots[slotIdx].lastShardStaging[b] = shardBytes[b] }
                slots[slotIdx].lastShardStaged = true
            }
        } else {
            if !slots[slotIdx].strideConfirmed {
                slots[slotIdx].strideLen = shardLen
                slots[slotIdx].strideConfirmed = true
                slots[slotIdx].flushStagedLastShard()
            }
            let off = idx * slots[slotIdx].strideLen
            slots[slotIdx].ensureDataCapacity(off + shardLen)
            for b in 0..<shardLen { slots[slotIdx].dataBuf[off + b] = shardBytes[b] }
        }

        slots[slotIdx].markData(idx)
        totalFecRecovered += slots[slotIdx].tryRecoverStripes()

        if slots[slotIdx].tryFinalize() {
            lastCompletedSeq = slots[slotIdx].frameSeq
            return .completed(slotIndex: slotIdx)
        }

        return evaluateLossRecovery(
            newerFrameSeq: header.frameSeq,
            isNewSlot: isNewSlot,
            evictedIncomplete: evictedIncomplete
        )
    }

    public func pushFecParity(header: FecParityHeader, payload: Data) -> ReassemblyAction {
        let k = Int(header.dataShards)
        let pTotal = Int(header.parityShards)
        let pIdx = Int(header.parityIdx)
        let pLen = Int(header.parityLen)
        guard k > 0, k <= GamingUdpConstants.maxShardsPerFrame,
              pTotal > 0, pIdx < pTotal, pIdx < GamingUdpConstants.maxParityShards,
              pLen <= GamingUdpConstants.maxShardPayload, payload.count >= pLen else {
            return .pending
        }
        if let lastDone = lastCompletedSeq, seqLe(header.frameSeq, lastDone) {
            return .pending
        }

        let (slotIdx, _, evictedIncomplete) = findOrAllocateSlot(
            frameSeq: header.frameSeq,
            dataShards: header.dataShards,
            parityShards: header.parityShards
        )

        if slots[slotIdx].completed {
            return .pending
        }

        if !slots[slotIdx].strideConfirmed {
            slots[slotIdx].strideLen = pLen
            slots[slotIdx].strideConfirmed = true
            slots[slotIdx].flushStagedLastShard()
        }
        slots[slotIdx].lastShardLen = Int(header.lastShardLen)
        if header.parityShards > slots[slotIdx].parityShards {
            slots[slotIdx].parityShards = header.parityShards
        }

        let parityBytes = Array(payload.prefix(pLen))
        let parityOff = pIdx * GamingUdpConstants.maxShardPayload
        for b in 0..<pLen {
            slots[slotIdx].parityBuf[parityOff + b] = parityBytes[b]
        }
        slots[slotIdx].markParity(pIdx)
        totalFecRecovered += slots[slotIdx].tryRecoverStripes()

        if slots[slotIdx].tryFinalize() {
            lastCompletedSeq = slots[slotIdx].frameSeq
            return .completed(slotIndex: slotIdx)
        }

        if evictedIncomplete && rttUs >= GamingUdpConstants.nackRttThresholdUs {
            return .requestIdr
        }
        return .pending
    }

    private func findOrAllocateSlot(frameSeq: UInt32, dataShards: UInt16, parityShards: UInt16) -> (Int, Bool, Bool) {
        for i in slots.indices {
            if slots[i].active && slots[i].frameSeq == frameSeq {
                return (i, false, false)
            }
        }
        for i in slots.indices {
            if !slots[i].active || slots[i].completed {
                slots[i].reset(frameSeq: frameSeq, dataShards: dataShards, parityShards: parityShards, defaultStride: defaultStride)
                return (i, true, false)
            }
        }
        var oldestIdx = 0
        for i in 1..<slots.count {
            if seqGt(slots[oldestIdx].frameSeq, slots[i].frameSeq) {
                oldestIdx = i
            }
        }
        let evictedIncomplete = slots[oldestIdx].active && !slots[oldestIdx].completed
        slots[oldestIdx].reset(frameSeq: frameSeq, dataShards: dataShards, parityShards: parityShards, defaultStride: defaultStride)
        return (oldestIdx, true, evictedIncomplete)
    }

    private func evaluateLossRecovery(newerFrameSeq: UInt32, isNewSlot: Bool, evictedIncomplete: Bool) -> ReassemblyAction {
        if evictedIncomplete && rttUs >= GamingUdpConstants.nackRttThresholdUs {
            return .requestIdr
        }
        guard isNewSlot else { return .pending }

        if rttUs < GamingUdpConstants.nackRttThresholdUs {
            for i in slots.indices {
                if slots[i].active && !slots[i].completed && !slots[i].nackSent && seqGt(newerFrameSeq, slots[i].frameSeq) {
                    let nack = slots[i].buildNack()
                    if !nack.missing.isEmpty {
                        slots[i].nackSent = true
                        return .sendNack(nack)
                    }
                }
            }
        } else {
            for i in slots.indices {
                if slots[i].active && !slots[i].completed && !slots[i].idrRequested && seqGt(newerFrameSeq, slots[i].frameSeq) {
                    slots[i].idrRequested = true
                    return .requestIdr
                }
            }
        }
        return .pending
    }
}
