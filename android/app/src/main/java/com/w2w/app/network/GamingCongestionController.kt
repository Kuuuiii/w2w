package com.w2w.app.network

/**
 * Delay-gradient EWMA receiver estimator (controller side) and AIMD bitrate controller (host side)
 * operating in a single consistent per-transport monotonic microsecond clock domain.
 */
class GamingCongestionController(initialBitrateBps: Int = 12_000_000) {

    @Volatile
    var targetBitrateBps: Int = initialBitrateBps.coerceIn(MIN_BITRATE_BPS, MAX_BITRATE_BPS)
        private set

    @Volatile
    var recommendedBitrateBps: Int = targetBitrateBps
        private set

    @Volatile
    var observedLossPermille: Int = 0
        private set

    // Controller-side delay-gradient estimator state
    var lastSenderTsUs: Long = 0L
        private set
    private var lastArrivalUs: Long = 0L
    var delayGradientEwmaUs: Double = 0.0
        private set
    private var bytesReceivedWindow: Long = 0L
    private var rateWindowStartUs: Long = 0L
    var lastRecvRateKbps: Long = 0L
        private set

    fun setTargetBitrateKbps(bitrateKbps: Int) {
        val bps = (bitrateKbps.toLong() * 1000L).coerceIn(MIN_BITRATE_BPS.toLong(), MAX_BITRATE_BPS.toLong()).toInt()
        targetBitrateBps = bps
        recommendedBitrateBps = minOf(recommendedBitrateBps, bps)
    }

    fun resetBitrateKbps(bitrateKbps: Int) {
        val bps = (bitrateKbps.toLong() * 1000L).coerceIn(MIN_BITRATE_BPS.toLong(), MAX_BITRATE_BPS.toLong()).toInt()
        targetBitrateBps = bps
        recommendedBitrateBps = bps
    }

    fun recordReceivedBytes(wireBytes: Int, nowMonotonicUs: Long) {
        bytesReceivedWindow += wireBytes
        if (rateWindowStartUs == 0L) {
            rateWindowStartUs = nowMonotonicUs
            return
        }
        val elapsedUs = nowMonotonicUs - rateWindowStartUs
        if (elapsedUs >= 500_000L) {
            val elapsedMs = (elapsedUs / 1000L).coerceAtLeast(1L)
            lastRecvRateKbps = (bytesReceivedWindow * 8L) / elapsedMs
            bytesReceivedWindow = 0L
            rateWindowStartUs = nowMonotonicUs
        }
    }

    fun onMediaShardReceived(mediaPlaintext: ByteArray, wireBytes: Int, arrivalMonotonicUs: Long) {
        recordReceivedBytes(wireBytes, arrivalMonotonicUs)
        if (mediaPlaintext.size >= 24) {
            val senderTsUs = GamingUdpProtocol.getU64(mediaPlaintext, 16)
            if (lastSenderTsUs > 0L && senderTsUs > lastSenderTsUs) {
                val sendDelta = senderTsUs - lastSenderTsUs
                val recvDelta = arrivalMonotonicUs - lastArrivalUs
                val instantGrad = (recvDelta - sendDelta).coerceIn(-50_000L, 50_000L)
                delayGradientEwmaUs = delayGradientEwmaUs * 0.85 + instantGrad * 0.15
            }
            lastSenderTsUs = senderTsUs
            lastArrivalUs = arrivalMonotonicUs
        }
    }

    /**
     * Processes a controller feedback packet on the host.
     * Returns a newly recommended bitrate (bps) if changed, or `-1` if unchanged.
     * Also outputs RTT estimate in microseconds (`-1L` if unavailable/out-of-bounds).
     */
    fun onHostFeedback(
        fb: GamingUdpProtocol.FeedbackPacket,
        nowMonotonicUs: Long,
        onRttUs: (Long) -> Unit
    ): Int {
        if (fb.echoedTsUs > 0L && nowMonotonicUs >= fb.echoedTsUs) {
            val estRtt = nowMonotonicUs - fb.echoedTsUs
            if (estRtt in 100L..250_000L) {
                onRttUs(estRtt)
            }
        }
        observedLossPermille = fb.lossPermille

        val cur = recommendedBitrateBps
        val next = when {
            fb.recvDeltaUs > 2_500 || fb.lossPermille > 20 -> {
                ((cur.toLong() * 88L) / 100L).toInt().coerceAtLeast(MIN_BITRATE_BPS)
            }

            fb.recvDeltaUs < 500 && fb.lossPermille == 0 -> {
                (cur + 250_000).coerceAtMost(targetBitrateBps)
            }

            else -> cur
        }
        if (next != cur) {
            recommendedBitrateBps = next
            return next
        }
        return -1
    }

    companion object {
        private const val MIN_BITRATE_BPS = 2_000_000
        private const val MAX_BITRATE_BPS = 35_000_000
    }
}
