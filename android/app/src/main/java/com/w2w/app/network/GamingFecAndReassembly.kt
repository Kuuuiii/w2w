package com.w2w.app.network

import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.MediaFrameHeader

/**
 * Reusable zero-allocation striped XOR FEC parity shard generator.
 */
class FecStripeEncoder {
    private val parityScratch = ByteArray(GamingUdpProtocol.MAX_SHARD_PAYLOAD)

    /**
     * Generates all [parityShards] striped XOR parity packets for [payload] (`0..payloadLen`)
     * into [outPlaintext] and invokes [onParityReady] with the plaintext byte length for each shard.
     */
    fun generateParityShards(
        frameSeq: Long,
        payload: ByteArray,
        payloadLen: Int,
        dataShards: Int,
        parityShards: Int,
        outPlaintext: ByteArray,
        onParityReady: (plaintextLen: Int) -> Unit
    ) {
        if (parityShards <= 0 || dataShards <= 0) return
        val lastShardLen = payloadLen - (dataShards - 1) * GamingUdpProtocol.MAX_SHARD_PAYLOAD
        for (p in 0 until parityShards) {
            var maxStripeLen = 0
            var i = p
            while (i < dataShards) {
                val start = i * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                val len = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, payloadLen - start)
                if (len > maxStripeLen) maxStripeLen = len
                i += parityShards
            }
            val parityLen = maxOf(maxStripeLen, lastShardLen)
            for (b in 0 until parityLen) parityScratch[b] = 0
            i = p
            while (i < dataShards) {
                val start = i * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                val len = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, payloadLen - start)
                for (b in 0 until len) {
                    parityScratch[b] = (parityScratch[b].toInt() xor payload[start + b].toInt()).toByte()
                }
                i += parityShards
            }
            GamingUdpProtocol.encodeFecParityHeader(
                out = outPlaintext,
                frameSeq = frameSeq,
                parityIdx = p,
                dataShards = dataShards,
                parityShards = parityShards,
                parityLen = parityLen,
                lastShardLen = lastShardLen
            )
            System.arraycopy(
                parityScratch,
                0,
                outPlaintext,
                GamingUdpProtocol.FEC_PARITY_HEADER_SIZE,
                parityLen
            )
            onParityReady(GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + parityLen)
        }
    }
}

/**
 * 4-slot pre-allocated zero-GC frame reassembler with striped XOR FEC recovery.
 * Uses flat fields instead of per-shard `Pair` allocations on the hot receive path.
 */
class GamingFrameReassembler {
    private class FrameSlot {
        var active: Boolean = false
        var frameSeq: Long = -1L
        var dataShards: Int = 0
        var parityShards: Int = 0
        var codec: Int = 0
        var flags: Int = 0
        var width: Int = 0
        var height: Int = 0
        var timestampUs: Long = 0L
        var lastShardLen: Int = 0
        var receivedDataCount: Int = 0
        var hasMetadata: Boolean = false
        var nackSent: Boolean = false

        var dataBuf: ByteArray = ByteArray(INITIAL_DATA_SHARDS * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
        var dataReceived: BooleanArray = BooleanArray(INITIAL_DATA_SHARDS)
        var dataLens: IntArray = IntArray(INITIAL_DATA_SHARDS)

        var parityBuf: ByteArray = ByteArray(INITIAL_PARITY_SHARDS * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
        var parityReceived: BooleanArray = BooleanArray(INITIAL_PARITY_SHARDS)
        var parityLens: IntArray = IntArray(INITIAL_PARITY_SHARDS)

        fun ensureCapacity(d: Int, p: Int) {
            if (dataReceived.size < d) {
                val cap = maxOf(d, dataReceived.size * 2)
                dataReceived = BooleanArray(cap)
                dataLens = IntArray(cap)
                dataBuf = ByteArray(cap * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
            }
            if (p > 0 && parityReceived.size < p) {
                val cap = maxOf(p, parityReceived.size * 2)
                parityReceived = BooleanArray(cap)
                parityLens = IntArray(cap)
                parityBuf = ByteArray(cap * GamingUdpProtocol.MAX_SHARD_PAYLOAD)
            }
        }

        fun reset(seq: Long, d: Int, p: Int) {
            ensureCapacity(d, p)
            active = true
            frameSeq = seq
            dataShards = d
            parityShards = p
            codec = 0
            flags = 0
            width = 0
            height = 0
            timestampUs = 0L
            lastShardLen = 0
            receivedDataCount = 0
            hasMetadata = false
            nackSent = false
            for (i in 0 until d) {
                dataReceived[i] = false
                dataLens[i] = 0
            }
            for (i in 0 until p) {
                parityReceived[i] = false
                parityLens[i] = 0
            }
        }
    }

    data class PushResult(
        val completedFrame: MediaFrame? = null,
        val nackFrameSeq: Long = -1L,
        val nackMissingIndices: IntArray? = null,
        val nackMissingCount: Int = 0,
        val needsIdr: Boolean = false
    )

    private val slots = Array(SLOT_COUNT) { FrameSlot() }
    private val scratchMissing = IntArray(GamingUdpProtocol.UDP_NACK_MAX_MISSING)

    // Flat out-fields eliminating per-shard Pair allocations in acquireSlot() / checkOlderSlotNack()
    private var lastAcquireNeedsIdr: Boolean = false
    private var lastNackFrameSeq: Long = -1L
    private var lastNackCount: Int = 0

    @Volatile
    var lastDeliveredSeq: Long = -1L
        private set
    @Volatile
    var highestSeenSeq: Long = -1L
        private set
    @Volatile
    var totalFecRecovered: Int = 0
        private set
    @Volatile
    var totalDroppedFrames: Int = 0
        private set
    @Volatile
    var totalShardsReceived: Long = 0L
        private set
    @Volatile
    var totalShardsMissingOnEvict: Long = 0L
        private set

    fun pushMediaData(plaintext: ByteArray, len: Int, currentRttUs: Long): PushResult {
        if (len < GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE) return EMPTY_RESULT
        val frameSeq = GamingUdpProtocol.getU32Long(plaintext, 0)
        val shardIdx = GamingUdpProtocol.getU16(plaintext, 4)
        val dataShards = GamingUdpProtocol.getU16(plaintext, 6)
        val parityShards = GamingUdpProtocol.getU16(plaintext, 8)
        val codec = plaintext[10].toInt() and 0xFF
        val flags = plaintext[11].toInt() and 0xFF
        val width = GamingUdpProtocol.getU16(plaintext, 12)
        val height = GamingUdpProtocol.getU16(plaintext, 14)
        val timestampUs = GamingUdpProtocol.getU64(plaintext, 16)
        val shardLen = GamingUdpProtocol.getU16(plaintext, 24)

        if (dataShards <= 0 || dataShards > MAX_SHARDS_PER_FRAME || shardIdx >= dataShards) return EMPTY_RESULT
        if (parityShards > MAX_PARITY_SHARDS) return EMPTY_RESULT
        if (shardLen > GamingUdpProtocol.MAX_SHARD_PAYLOAD ||
            GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen > len
        ) {
            return EMPTY_RESULT
        }
        if (frameSeq <= lastDeliveredSeq) return EMPTY_RESULT

        totalShardsReceived++
        val slot = acquireSlot(frameSeq, dataShards, parityShards, currentRttUs)
        val evictNeedsIdr = lastAcquireNeedsIdr
        slot.codec = codec
        slot.flags = flags
        slot.width = width
        slot.height = height
        slot.timestampUs = timestampUs
        slot.hasMetadata = true

        if (!slot.dataReceived[shardIdx]) {
            val dstOff = shardIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
            System.arraycopy(
                plaintext,
                GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE,
                slot.dataBuf,
                dstOff,
                shardLen
            )
            for (z in shardLen until GamingUdpProtocol.MAX_SHARD_PAYLOAD) {
                slot.dataBuf[dstOff + z] = 0
            }
            slot.dataReceived[shardIdx] = true
            slot.dataLens[shardIdx] = shardLen
            slot.receivedDataCount++
            if (shardIdx == dataShards - 1) {
                slot.lastShardLen = shardLen
            }
        }

        val completed = tryRecoverAndAssemble(slot)
        if (completed != null) {
            return PushResult(completedFrame = completed, needsIdr = evictNeedsIdr)
        }
        findOlderSlotNack(frameSeq, currentRttUs)
        if (lastNackFrameSeq >= 0L) {
            return PushResult(
                nackFrameSeq = lastNackFrameSeq,
                nackMissingIndices = scratchMissing,
                nackMissingCount = lastNackCount,
                needsIdr = evictNeedsIdr
            )
        }
        return if (evictNeedsIdr) NEEDS_IDR_RESULT else EMPTY_RESULT
    }

    fun pushFecParity(plaintext: ByteArray, len: Int, currentRttUs: Long): PushResult {
        if (len < GamingUdpProtocol.FEC_PARITY_HEADER_SIZE) return EMPTY_RESULT
        val frameSeq = GamingUdpProtocol.getU32Long(plaintext, 0)
        val parityIdx = GamingUdpProtocol.getU16(plaintext, 4)
        val dataShards = GamingUdpProtocol.getU16(plaintext, 6)
        val parityShards = GamingUdpProtocol.getU16(plaintext, 8)
        val parityLen = GamingUdpProtocol.getU16(plaintext, 10)
        val lastShardLen = GamingUdpProtocol.getU16(plaintext, 12)

        if (dataShards <= 0 || dataShards > MAX_SHARDS_PER_FRAME) return EMPTY_RESULT
        if (parityShards <= 0 || parityShards > MAX_PARITY_SHARDS || parityIdx >= parityShards) return EMPTY_RESULT
        if (parityLen > GamingUdpProtocol.MAX_SHARD_PAYLOAD ||
            GamingUdpProtocol.FEC_PARITY_HEADER_SIZE + parityLen > len
        ) {
            return EMPTY_RESULT
        }
        if (frameSeq <= lastDeliveredSeq) return EMPTY_RESULT

        val slot = acquireSlot(frameSeq, dataShards, parityShards, currentRttUs)
        val evictNeedsIdr = lastAcquireNeedsIdr
        if (lastShardLen > 0) {
            slot.lastShardLen = lastShardLen
        }
        if (!slot.parityReceived[parityIdx]) {
            val dstOff = parityIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
            System.arraycopy(
                plaintext,
                GamingUdpProtocol.FEC_PARITY_HEADER_SIZE,
                slot.parityBuf,
                dstOff,
                parityLen
            )
            for (z in parityLen until GamingUdpProtocol.MAX_SHARD_PAYLOAD) {
                slot.parityBuf[dstOff + z] = 0
            }
            slot.parityReceived[parityIdx] = true
            slot.parityLens[parityIdx] = parityLen
        }

        val completed = tryRecoverAndAssemble(slot)
        if (completed != null) {
            return PushResult(completedFrame = completed, needsIdr = evictNeedsIdr)
        }
        return if (evictNeedsIdr) NEEDS_IDR_RESULT else EMPTY_RESULT
    }

    private fun acquireSlot(
        frameSeq: Long,
        dataShards: Int,
        parityShards: Int,
        currentRttUs: Long
    ): FrameSlot {
        lastAcquireNeedsIdr = false
        if (frameSeq > highestSeenSeq) highestSeenSeq = frameSeq
        for (slot in slots) {
            if (slot.active && slot.frameSeq == frameSeq) {
                if (slot.dataShards != dataShards || slot.parityShards != parityShards) {
                    slot.reset(frameSeq, dataShards, parityShards)
                }
                return slot
            }
        }
        for (slot in slots) {
            if (!slot.active) {
                slot.reset(frameSeq, dataShards, parityShards)
                return slot
            }
        }
        var oldest = slots[0]
        for (i in 1 until slots.size) {
            if (slots[i].frameSeq < oldest.frameSeq) oldest = slots[i]
        }
        val missing = (oldest.dataShards - oldest.receivedDataCount).coerceAtLeast(0)
        totalShardsMissingOnEvict += missing
        totalDroppedFrames++
        lastAcquireNeedsIdr = missing > 0 && currentRttUs >= NACK_RTT_THRESHOLD_US
        oldest.reset(frameSeq, dataShards, parityShards)
        return oldest
    }

    private fun findOlderSlotNack(newerFrameSeq: Long, currentRttUs: Long) {
        lastNackFrameSeq = -1L
        lastNackCount = 0
        if (currentRttUs >= NACK_RTT_THRESHOLD_US) return
        for (slot in slots) {
            if (slot.active && !slot.nackSent && slot.frameSeq < newerFrameSeq &&
                slot.receivedDataCount < slot.dataShards
            ) {
                var count = 0
                for (i in 0 until slot.dataShards) {
                    if (!slot.dataReceived[i] && count < scratchMissing.size) {
                        scratchMissing[count++] = i
                    }
                }
                if (count > 0) {
                    slot.nackSent = true
                    lastNackFrameSeq = slot.frameSeq
                    lastNackCount = count
                    return
                }
            }
        }
    }

    private fun tryRecoverAndAssemble(slot: FrameSlot): MediaFrame? {
        if (slot.receivedDataCount < slot.dataShards && slot.parityShards > 0) {
            val pCount = slot.parityShards
            for (p in 0 until pCount) {
                if (!slot.parityReceived[p]) continue
                var missingCount = 0
                var missingIdx = -1
                var i = p
                while (i < slot.dataShards) {
                    if (!slot.dataReceived[i]) {
                        missingCount++
                        missingIdx = i
                        if (missingCount > 1) break
                    }
                    i += pCount
                }
                if (missingCount == 1 && missingIdx >= 0) {
                    val parityLen = slot.parityLens[p]
                    val dstOff = missingIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                    val parityOff = p * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                    System.arraycopy(slot.parityBuf, parityOff, slot.dataBuf, dstOff, parityLen)
                    for (z in parityLen until GamingUdpProtocol.MAX_SHARD_PAYLOAD) {
                        slot.dataBuf[dstOff + z] = 0
                    }
                    var j = p
                    while (j < slot.dataShards) {
                        if (j != missingIdx) {
                            val srcOff = j * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                            for (b in 0 until parityLen) {
                                slot.dataBuf[dstOff + b] =
                                    (slot.dataBuf[dstOff + b].toInt() xor slot.dataBuf[srcOff + b].toInt()).toByte()
                            }
                        }
                        j += pCount
                    }
                    val recoveredLen = if (missingIdx == slot.dataShards - 1 && slot.lastShardLen > 0) {
                        slot.lastShardLen
                    } else {
                        parityLen
                    }
                    slot.dataReceived[missingIdx] = true
                    slot.dataLens[missingIdx] = recoveredLen
                    slot.receivedDataCount++
                    totalFecRecovered++
                }
            }
        }

        if (slot.receivedDataCount < slot.dataShards || !slot.hasMetadata) return null

        var totalBytes = 0
        for (i in 0 until slot.dataShards) {
            totalBytes += slot.dataLens[i]
        }
        val payload = ByteArray(totalBytes)
        var cursor = 0
        for (i in 0 until slot.dataShards) {
            val len = slot.dataLens[i]
            System.arraycopy(slot.dataBuf, i * GamingUdpProtocol.MAX_SHARD_PAYLOAD, payload, cursor, len)
            cursor += len
        }

        val header = MediaFrameHeader(
            codec = slot.codec,
            flags = slot.flags,
            width = slot.width,
            height = slot.height,
            seq = slot.frameSeq,
            timestampMs = slot.timestampUs / 1000L,
            payloadLen = totalBytes
        )
        if (slot.frameSeq > lastDeliveredSeq) {
            lastDeliveredSeq = slot.frameSeq
        }
        slot.active = false
        for (other in slots) {
            if (other.active && other.frameSeq < header.seq) {
                other.active = false
            }
        }
        return MediaFrame(header, payload)
    }

    companion object {
        private const val SLOT_COUNT = 4
        private const val INITIAL_DATA_SHARDS = 32
        private const val INITIAL_PARITY_SHARDS = 8
        private const val MAX_SHARDS_PER_FRAME = 1024
        private const val MAX_PARITY_SHARDS = 128
        private const val NACK_RTT_THRESHOLD_US = 4_000L
        private val EMPTY_RESULT = PushResult()
        private val NEEDS_IDR_RESULT = PushResult(needsIdr = true)
    }
}

/**
 * 8-frame retransmit ring storing raw frame bytes for ultra-fast NACK shard resend.
 */
class GamingRetransmitRing {
    private class Entry {
        var frameSeq: Long = -1L
        var codec: Int = 0
        var flags: Int = 0
        var width: Int = 0
        var height: Int = 0
        var timestampUs: Long = 0L
        var dataShards: Int = 0
        var parityShards: Int = 0
        var payloadLen: Int = 0
        var payload: ByteArray = ByteArray(64 * 1024)
    }

    private val entries = Array(RING_SIZE) { Entry() }

    @Synchronized
    fun store(
        frameSeq: Long,
        codec: Int,
        flags: Int,
        width: Int,
        height: Int,
        timestampUs: Long,
        dataShards: Int,
        parityShards: Int,
        payload: ByteArray,
        payloadLen: Int
    ) {
        val e = entries[(frameSeq and (RING_SIZE - 1).toLong()).toInt()]
        if (e.payload.size < payloadLen) {
            e.payload = ByteArray(maxOf(payloadLen, e.payload.size * 2))
        }
        System.arraycopy(payload, 0, e.payload, 0, payloadLen)
        e.frameSeq = frameSeq
        e.codec = codec
        e.flags = flags
        e.width = width
        e.height = height
        e.timestampUs = timestampUs
        e.dataShards = dataShards
        e.parityShards = parityShards
        e.payloadLen = payloadLen
    }

    @Synchronized
    fun writeShardPlaintext(frameSeq: Long, shardIdx: Int, outPlaintext: ByteArray): Int {
        val e = entries[(frameSeq and (RING_SIZE - 1).toLong()).toInt()]
        if (e.frameSeq != frameSeq || shardIdx < 0 || shardIdx >= e.dataShards) return -1
        val start = shardIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
        if (start >= e.payloadLen) return -1
        val shardLen = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, e.payloadLen - start)
        GamingUdpProtocol.encodeMediaDataHeader(
            out = outPlaintext,
            frameSeq = e.frameSeq,
            shardIdx = shardIdx,
            dataShards = e.dataShards,
            parityShards = e.parityShards,
            codec = e.codec,
            flags = e.flags,
            width = e.width,
            height = e.height,
            timestampUs = e.timestampUs,
            shardLen = shardLen
        )
        System.arraycopy(e.payload, start, outPlaintext, GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE, shardLen)
        return GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen
    }

    companion object {
        private const val RING_SIZE = 8
    }
}
