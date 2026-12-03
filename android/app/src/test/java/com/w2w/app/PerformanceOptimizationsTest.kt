package com.w2w.app

import android.os.Build
import com.w2w.app.controller.VideoFrameDropQueue
import com.w2w.app.host.HostEncoderFactory
import com.w2w.app.media.AudioWatermarkAction
import com.w2w.app.media.AudioWatermarkTracker
import com.w2w.app.media.HardwareCodecCatalog
import com.w2w.app.network.GamingUdpProtocol
import com.w2w.app.network.SlidingWindowLossTracker
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.MediaFrameHeader
import com.w2w.app.protocol.W2wProtocol
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PerformanceOptimizationsTest {

    private fun dummyFrame(seq: Long, keyframe: Boolean): MediaFrame = MediaFrame(
        header = MediaFrameHeader(
            codec = W2wProtocol.CODEC_H264,
            flags = if (keyframe) W2wProtocol.FLAG_KEYFRAME else 0,
            width = 1920,
            height = 1080,
            seq = seq,
            timestampMs = seq * 16L,
            payloadLen = 16
        ),
        payload = ByteArray(16)
    )

    @Test
    fun videoFrameDropQueue_overflowEntersRecoveryAndBlocksOrphanedPFramesUntilIdr() {
        val queue = VideoFrameDropQueue(maxPendingFrames = 6)

        // Fill queue with 1 IDR + 5 P-frames
        assertTrue(queue.enqueue(dummyFrame(1L, keyframe = true)).shouldDrain)
        for (seq in 2L..6L) {
            val d = queue.enqueue(dummyFrame(seq, keyframe = false))
            assertTrue(d.shouldDrain)
            assertFalse(d.requestKeyframe)
        }
        assertEquals(6, queue.size)
        assertFalse(queue.awaitingRecoveryKeyframe)

        // 7th frame (P-frame) overflows: evicts queued P-frames, preserves IDR, enters recovery, requests IDR
        val overflow = queue.enqueue(dummyFrame(7L, keyframe = false))
        assertFalse(overflow.shouldDrain)
        assertTrue(overflow.requestKeyframe)
        assertTrue(queue.awaitingRecoveryKeyframe)
        assertEquals(1, queue.size) // Only the initial IDR remained intact
        assertTrue(queue.peekFirst()!!.header.isKeyframe)

        // Subsequent P-frames are cleanly dropped while awaitingRecoveryKeyframe is true
        val droppedP = queue.enqueue(dummyFrame(8L, keyframe = false))
        assertFalse(droppedP.shouldDrain)
        assertTrue(droppedP.requestKeyframe)
        assertTrue(queue.awaitingRecoveryKeyframe)

        // Fresh IDR clears recovery state and replaces stale queue cleanly
        val recovered = queue.enqueue(dummyFrame(9L, keyframe = true))
        assertTrue(recovered.shouldDrain)
        assertFalse(recovered.requestKeyframe)
        assertFalse(queue.awaitingRecoveryKeyframe)
        assertEquals(1, queue.size)
        assertEquals(9L, queue.peekFirst()!!.header.seq)

        // Normal P-frame flow resumes cleanly after IDR
        val nextP = queue.enqueue(dummyFrame(10L, keyframe = false))
        assertTrue(nextP.shouldDrain)
        assertFalse(nextP.requestKeyframe)
        assertEquals(2, queue.size)
    }

    @Test
    fun audioWatermarkTracker_boundsLatencyAndHandles32BitWrapAround() {
        val tracker = AudioWatermarkTracker(dropThresholdMs = 60L, flushThresholdMs = 120L)
        val sampleRate = 48_000

        // 30 ms written (1440 frames), head at 0 -> WRITE
        tracker.recordFramesWritten(1_440L)
        assertEquals(30L, tracker.computeQueuedMs(0, sampleRate))
        assertEquals(AudioWatermarkAction.WRITE, tracker.evaluate(0, sampleRate))

        // 70 ms queued (3360 frames) -> DROP_FRAME
        tracker.recordFramesWritten(1_920L)
        assertEquals(70L, tracker.computeQueuedMs(0, sampleRate))
        assertEquals(AudioWatermarkAction.DROP_FRAME, tracker.evaluate(0, sampleRate))

        // Playback head advances by 2400 frames (50ms) -> 20ms remaining -> WRITE
        assertEquals(20L, tracker.computeQueuedMs(2_400, sampleRate))
        assertEquals(AudioWatermarkAction.WRITE, tracker.evaluate(2_400, sampleRate))

        // 150 ms queued (7200 frames ahead of head=2400 -> written=9600) -> FLUSH_AND_WRITE
        tracker.recordFramesWritten(6_240L) // total = 9600
        assertEquals(150L, tracker.computeQueuedMs(2_400, sampleRate))
        assertEquals(AudioWatermarkAction.FLUSH_AND_WRITE, tracker.evaluate(2_400, sampleRate))

        // Reset clears counters
        tracker.reset()
        assertEquals(0L, tracker.totalFramesWritten)

        // Verify 32-bit unsigned playbackHeadPosition wrap-around past 0xFFFF_FFFF -> 0x0000_0100
        val nearMax32 = 0xFFFF_FE00L
        tracker.recordFramesWritten(nearMax32 + 0x400L) // 1024 frames past nearMax32
        assertEquals(21L, tracker.computeQueuedMs(nearMax32.toInt(), sampleRate))
        // Head wraps around to 0x0000_0100 (768 frames played after nearMax32 -> 256 frames = 5ms queued)
        assertEquals(5L, tracker.computeQueuedMs(0x0000_0100, sampleRate))
        assertEquals(AudioWatermarkAction.WRITE, tracker.evaluate(0x0000_0100, sampleRate))
    }

    @Test
    fun slidingWindowLossTracker_recoversToZeroAfterCleanWindow() {
        val tracker = SlidingWindowLossTracker(windowUs = 250_000L)

        // Initial sample initializes window at t=0
        assertEquals(0, tracker.sample(nowUs = 1_000L, totalReceived = 0L, totalMissing = 0L))

        // Burst loss at t=100ms: 80 received, 20 missing -> 200 permille reported immediately
        val duringLoss = tracker.sample(nowUs = 101_000L, totalReceived = 80L, totalMissing = 20L)
        assertEquals(200, duringLoss)

        // Window completes at t=260ms with 180 received, 20 missing -> 100 permille
        val window1 = tracker.sample(nowUs = 261_000L, totalReceived = 180L, totalMissing = 20L)
        assertEquals(100, window1)

        // Next 250ms window has 200 received, 0 additional missing -> recovers cleanly to 0 permille!
        val window2 = tracker.sample(nowUs = 520_000L, totalReceived = 380L, totalMissing = 20L)
        assertEquals(0, window2)
    }

    @Test
    fun adaptiveFec_zeroParityOnCleanPFramesAndBoundedOnKeyframes() {
        // Zero loss: P-frame FEC must be 0; Keyframe FEC <= 10%
        assertEquals(0, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = false, lossPermille = 0, fecEnabled = true))
        assertEquals(2, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = true, lossPermille = 0, fecEnabled = true))

        // Mild loss (15 permille): P-frame ramps to 15% (3 shards), Keyframe 15% (3 shards)
        assertEquals(3, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = false, lossPermille = 15, fecEnabled = true))
        assertEquals(3, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = true, lossPermille = 15, fecEnabled = true))

        // Heavy loss (40 permille): ramps to 25% (5 shards)
        assertEquals(5, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = false, lossPermille = 40, fecEnabled = true))
        assertEquals(5, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = true, lossPermille = 40, fecEnabled = true))

        // Disabled FEC always returns 0
        assertEquals(0, GamingUdpProtocol.computeParityCount(dataShards = 20, isKeyframe = true, lossPermille = 50, fecEnabled = false))
    }

    @Test
    fun legacyHisiliconHevcPolicyAndHostEncodeLongEdge() {
        // Android 10 (API 29) + HiSilicon HEVC decoder prefers H.264 in non-Gaming mode
        assertTrue(HardwareCodecCatalog.shouldPreferH264ForDecoder(Build.VERSION_CODES.Q, "OMX.hisi.video.decoder.hevc"))
        // Android 11 (API 30) or Qualcomm decoder does not force downgrade
        assertFalse(HardwareCodecCatalog.shouldPreferH264ForDecoder(Build.VERSION_CODES.R, "OMX.hisi.video.decoder.hevc"))
        assertFalse(HardwareCodecCatalog.shouldPreferH264ForDecoder(Build.VERSION_CODES.Q, "c2.qti.hevc.decoder"))

        // Non-Gaming high-res peer boosts long edge from 1280 to min(1920, peerMaxLongEdge)
        assertEquals(1280, HostEncoderFactory.computeMaxEncodeLongEdge(gamingModeEnabled = false, peerMaxLongEdge = 0, targetFps = 60))
        assertEquals(1280, HostEncoderFactory.computeMaxEncodeLongEdge(gamingModeEnabled = false, peerMaxLongEdge = 1280, targetFps = 60))
        assertEquals(1920, HostEncoderFactory.computeMaxEncodeLongEdge(gamingModeEnabled = false, peerMaxLongEdge = 1920, targetFps = 60))
        assertEquals(1920, HostEncoderFactory.computeMaxEncodeLongEdge(gamingModeEnabled = false, peerMaxLongEdge = 2560, targetFps = 60))

        // Gaming mode supports 1080p+ high fps
        assertEquals(1920, HostEncoderFactory.computeMaxEncodeLongEdge(gamingModeEnabled = true, peerMaxLongEdge = 2560, targetFps = 144))
        assertEquals(2160, HostEncoderFactory.computeMaxEncodeLongEdge(gamingModeEnabled = true, peerMaxLongEdge = 2560, targetFps = 60))

        // iOS platform identifier constant
        assertEquals("ios", W2wProtocol.PLATFORM_IOS)
    }
}
