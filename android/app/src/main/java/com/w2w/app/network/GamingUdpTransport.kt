package com.w2w.app.network

import android.os.Process
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.SocketTimeoutException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.LockSupport

/**
 * 250 ms sliding-window differential packet loss estimator (permille `0..1000`).
 * Recovers back to 0 as soon as a 250 ms window completes with zero lost shards.
 */
internal class SlidingWindowLossTracker(
    private val windowUs: Long = 250_000L
) {
    private var windowStartUs: Long = 0L
    private var baseReceived: Long = 0L
    private var baseMissing: Long = 0L
    private var lastCompletedLossPm: Int = 0

    fun sample(nowUs: Long, totalReceived: Long, totalMissing: Long): Int {
        if (windowStartUs == 0L) {
            windowStartUs = nowUs
            baseReceived = totalReceived
            baseMissing = totalMissing
            return 0
        }
        val deltaRecv = (totalReceived - baseReceived).coerceAtLeast(0L)
        val deltaMiss = (totalMissing - baseMissing).coerceAtLeast(0L)
        val deltaTotal = deltaRecv + deltaMiss
        val livePm = if (deltaTotal > 0L) {
            ((deltaMiss * 1000L) / deltaTotal).toInt().coerceIn(0, 1000)
        } else {
            0
        }

        if (nowUs - windowStartUs >= windowUs) {
            lastCompletedLossPm = livePm
            windowStartUs = nowUs
            baseReceived = totalReceived
            baseMissing = totalMissing
            return lastCompletedLossPm
        }
        return if (deltaMiss > 0L) maxOf(lastCompletedLossPm, livePm) else lastCompletedLossPm
    }
}

/**
 * Full-duplex encrypted UDP Gaming Mode transport (Host & Controller roles).
 *
 * - Per-transport monotonic microsecond clock (`nowMonotonicUs()`) eliminates clock-domain skew
 *   between media timestamps, RTT probes, and delay-gradient congestion feedback.
 * - Zero-allocation primitive input methods (`sendMouseRel`, `sendMouseAbs`, `sendKeyScan`).
 * - Supports `W2U` `0x07` (`PKT_AUDIO_DATA`) real-time encrypted audio datagrams.
 */
class GamingUdpTransport(
    val isHost: Boolean,
    val localKeyPair: GamingUdpProtocol.EphemeralKeyPair = GamingCrypto.generateEphemeralKeyPair()
) {
    private val socket: DatagramSocket = DatagramSocket().apply {
        reuseAddress = true
        runCatching { trafficClass = 0xB8 } // DSCP EF (Expedited Forwarding)
        runCatching { sendBufferSize = 1024 * 1024 }
        runCatching { receiveBufferSize = 1024 * 1024 }
        soTimeout = 50
    }

    val localPort: Int
        get() = socket.localPort

    // Per-transport monotonic microsecond clock epoch (always >= 1 us)
    private val clockEpochNs: Long = System.nanoTime()

    fun nowMonotonicUs(): Long = ((System.nanoTime() - clockEpochNs) / 1000L).coerceAtLeast(1L)

    private val closed = AtomicBoolean(false)
    private val peerVerified = AtomicBoolean(false)
    private val rxRunning = AtomicBoolean(false)
    private val txPacketSeq = AtomicLong(1L)
    private val inputSeq = AtomicLong(1L)
    private val txLock = Any()
    private val mediaEncodeLock = Any()
    private val rxLifecycleLock = Any()

    // Reusable send-path buffers: txPlaintextBuf/txWireBuf/txDatagram guarded by txLock;
    // mediaTxPlaintextBuf guarded by mediaEncodeLock so video sharding never blocks audio/input.
    private val txPlaintextBuf = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
    private val mediaTxPlaintextBuf = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
    private val txWireBuf = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
    private val txDatagram = DatagramPacket(txWireBuf, 0)

    private val fecEncoder = FecStripeEncoder()
    private val retransmitRing = GamingRetransmitRing()
    private val reassembler = GamingFrameReassembler()
    private val congestion = GamingCongestionController()

    @Volatile
    private var cipher: GamingEnvelopeCipher? = null

    @Volatile
    private var peerAddress: InetSocketAddress? = null

    @Volatile
    var fecEnabled: Boolean = true

    @Volatile
    var lastRttUs: Long = 2_000L
        private set

    private val pendingIdrFlag = AtomicBoolean(false)
    private val lastUnknownPktLogMs = AtomicLong(0L)

    @Volatile
    private var pendingProbeNonce: Long = 0L

    @Volatile
    private var pendingProbeLatch: CountDownLatch? = null

    private var rxThread: Thread? = null
    private var feedbackJob: Job? = null

    val isActiveAndVerified: Boolean
        get() = !closed.get() && peerVerified.get() && cipher != null && peerAddress != null

    fun configurePeer(
        peerHost: InetAddress,
        peerPort: Int,
        peerPubkeySec1B64: String,
        sasCode: String,
        initialBitrateKbps: Int = 12_000
    ) {
        val keys = GamingCrypto.deriveSessionKeys(
            localKeyPair = localKeyPair,
            peerPubkeySec1B64 = peerPubkeySec1B64,
            sasCode = sasCode,
            isHost = isHost
        )
        cipher = if (isHost) {
            GamingEnvelopeCipher(
                txKeyBytes = keys.hostToCtrlKey,
                txSalt4 = keys.hostToCtrlSalt,
                rxKeyBytes = keys.ctrlToHostKey,
                rxSalt4 = keys.ctrlToHostSalt
            )
        } else {
            GamingEnvelopeCipher(
                txKeyBytes = keys.ctrlToHostKey,
                txSalt4 = keys.ctrlToHostSalt,
                rxKeyBytes = keys.hostToCtrlKey,
                rxSalt4 = keys.hostToCtrlSalt
            )
        }
        peerVerified.set(false)
        peerAddress = InetSocketAddress(peerHost, peerPort)
        congestion.resetBitrateKbps(initialBitrateKbps)
        AppLogger.i("GamingUdp", "Configured UDP peer ${peerHost.hostAddress}:$peerPort (isHost=$isHost, localPort=$localPort)")
    }

    fun startLoops(
        scope: CoroutineScope,
        onMediaFrame: ((MediaFrame) -> Unit)? = null,
        onAudioFrame: ((AudioFrame) -> Unit)? = null,
        onBinaryInput: ((GamingUdpProtocol.BinaryInputEvent) -> Unit)? = null,
        onRttUpdatedMs: ((Long) -> Unit)? = null,
        onKeyframeRequested: (() -> Unit)? = null,
        onBitrateRecommendationBps: ((Int) -> Unit)? = null,
        onFrameTelemetry: ((GamingUdpProtocol.FrameTelemetryPacket) -> Unit)? = null
    ) {
        stopRxThread()
        feedbackJob?.cancel()

        synchronized(rxLifecycleLock) {
            if (closed.get()) return
            rxRunning.set(true)
            rxThread = Thread({
                runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY) }
                runRxLoop(
                    onMediaFrame = onMediaFrame,
                    onAudioFrame = onAudioFrame,
                    onBinaryInput = onBinaryInput,
                    onRttUpdatedMs = onRttUpdatedMs,
                    onKeyframeRequested = onKeyframeRequested,
                    onBitrateRecommendationBps = onBitrateRecommendationBps,
                    onFrameTelemetry = onFrameTelemetry
                )
            }, "w2w-udp-rx").apply {
                isDaemon = true
                start()
            }
        }

        if (!isHost) {
            feedbackJob = scope.launch(Dispatchers.IO) {
                var tick = 0
                val fbBuf = ByteArray(GamingUdpProtocol.FEEDBACK_PLAINTEXT_SIZE)
                val lossTracker = SlidingWindowLossTracker(windowUs = LOSS_WINDOW_US)
                while (isActive && !closed.get()) {
                    delay(20L) // 50 Hz
                    if (!peerVerified.get()) continue
                    tick++
                    val nowUs = nowMonotonicUs()
                    if (tick % 25 == 0) {
                        sendProbePacket(
                            GamingUdpProtocol.PKT_PROBE_PING,
                            tick.toLong(),
                            nowUs
                        )
                    }
                    val lossPm = lossTracker.sample(
                        nowUs = nowUs,
                        totalReceived = reassembler.totalShardsReceived,
                        totalMissing = reassembler.totalShardsMissingOnEvict
                    )
                    val flags = if (pendingIdrFlag.getAndSet(false)) {
                        GamingUdpProtocol.FEEDBACK_FLAG_REQUEST_IDR
                    } else {
                        0
                    }
                    val fb = GamingUdpProtocol.FeedbackPacket(
                        lastFrameSeq = reassembler.highestSeenSeq.coerceAtLeast(0L),
                        echoedTsUs = congestion.lastSenderTsUs,
                        recvDeltaUs = congestion.delayGradientEwmaUs.toInt(),
                        lossPermille = lossPm,
                        recvBitrateKbps = congestion.lastRecvRateKbps,
                        flags = flags
                    )
                    val fbLen = GamingUdpProtocol.encodeFeedback(fbBuf, fb)
                    sendEncryptedPacket(GamingUdpProtocol.MAGIC_MEDIA, GamingUdpProtocol.PKT_FEEDBACK, fbBuf, fbLen)
                }
            }
        }
    }

    private fun stopRxThread() {
        val threadToJoin: Thread?
        synchronized(rxLifecycleLock) {
            rxRunning.set(false)
            threadToJoin = rxThread
            rxThread = null
        }
        threadToJoin?.interrupt()
        if (threadToJoin != null && threadToJoin !== Thread.currentThread()) {
            runCatching { threadToJoin.join(150L) }
        }
    }

    private fun runRxLoop(
        onMediaFrame: ((MediaFrame) -> Unit)?,
        onAudioFrame: ((AudioFrame) -> Unit)?,
        onBinaryInput: ((GamingUdpProtocol.BinaryInputEvent) -> Unit)?,
        onRttUpdatedMs: ((Long) -> Unit)?,
        onKeyframeRequested: (() -> Unit)?,
        onBitrateRecommendationBps: ((Int) -> Unit)?,
        onFrameTelemetry: ((GamingUdpProtocol.FrameTelemetryPacket) -> Unit)?
    ) {
        val rxWire = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
        val rxPlain = ByteArray(GamingUdpProtocol.UDP_BUFFER_SIZE)
        val rxPacket = DatagramPacket(rxWire, rxWire.size)
        val nackBuf = ByteArray(256)

        while (rxRunning.get() && !closed.get()) {
            rxPacket.length = rxWire.size
            try {
                socket.receive(rxPacket)
            } catch (_: SocketTimeoutException) {
                continue
            } catch (_: Throwable) {
                if (closed.get() || !rxRunning.get()) break
                continue
            }

            val activeCipher = cipher ?: continue
            val opened = activeCipher.openInto(rxWire, rxPacket.length, rxPlain) ?: continue

            // Latch authenticated peer source address (handles NAT port mapping)
            val senderSockAddr = rxPacket.socketAddress as? InetSocketAddress
            if (senderSockAddr != null && peerAddress != senderSockAddr) {
                peerAddress = senderSockAddr
            }

            if (opened.isInput) {
                val evt = GamingUdpProtocol.decodeBinaryInput(opened.packetType, rxPlain, opened.plaintextLen)
                if (evt != null) {
                    onBinaryInput?.invoke(evt)
                }
                continue
            }

            when (opened.packetType) {
                GamingUdpProtocol.PKT_PROBE_PING -> {
                    if (opened.plaintextLen >= GamingUdpProtocol.PROBE_PLAINTEXT_SIZE) {
                        val nonce = GamingUdpProtocol.getU64(rxPlain, 0)
                        val tsUs = GamingUdpProtocol.getU64(rxPlain, 8)
                        // Receiving ProbePing only proves peer -> local (one-way) reachability;
                        // do NOT set peerVerified here. Only a verified ProbePong matching our
                        // pendingProbeNonce proves bidirectional UDP reachability.
                        sendProbePacket(GamingUdpProtocol.PKT_PROBE_PONG, nonce, tsUs)
                    }
                }

                GamingUdpProtocol.PKT_PROBE_PONG -> {
                    if (opened.plaintextLen >= GamingUdpProtocol.PROBE_PLAINTEXT_SIZE) {
                        val nonce = GamingUdpProtocol.getU64(rxPlain, 0)
                        val echoedTsUs = GamingUdpProtocol.getU64(rxPlain, 8)
                        val nowUs = nowMonotonicUs()
                        val rtt = (nowUs - echoedTsUs).coerceIn(100L, 500_000L)
                        lastRttUs = rtt
                        onRttUpdatedMs?.invoke((rtt + 500L) / 1000L)
                        val expectedNonce = pendingProbeNonce
                        if (expectedNonce != 0L && nonce == expectedNonce) {
                            peerVerified.set(true)
                            pendingProbeLatch?.countDown()
                        }
                    }
                }

                GamingUdpProtocol.PKT_MEDIA_DATA -> {
                    congestion.onMediaShardReceived(rxPlain, rxPacket.length, nowMonotonicUs())
                    val res = reassembler.pushMediaData(rxPlain, opened.plaintextLen, lastRttUs)
                    handleReassemblerResult(res, nackBuf, onMediaFrame, onKeyframeRequested)
                }

                GamingUdpProtocol.PKT_FEC_PARITY -> {
                    congestion.recordReceivedBytes(rxPacket.length, nowMonotonicUs())
                    val res = reassembler.pushFecParity(rxPlain, opened.plaintextLen, lastRttUs)
                    handleReassemblerResult(res, nackBuf, onMediaFrame, onKeyframeRequested)
                }

                GamingUdpProtocol.PKT_AUDIO_DATA -> {
                    if (onAudioFrame != null && opened.plaintextLen >= W2wProtocol.AUDIO_FRAME_HEADER_SIZE) {
                        runCatching {
                            AudioFrame.decode(rxPlain, 0, opened.plaintextLen)
                        }.getOrNull()?.let { audioFrame ->
                            onAudioFrame.invoke(audioFrame)
                        }
                    }
                }

                GamingUdpProtocol.PKT_NACK -> {
                    if (isHost && opened.plaintextLen >= 6) {
                        val reqFrameSeq = GamingUdpProtocol.getU32Long(rxPlain, 0)
                        val count = GamingUdpProtocol.getU16(rxPlain, 4).coerceAtMost((opened.plaintextLen - 6) / 2)
                        for (i in 0 until count) {
                            val missingIdx = GamingUdpProtocol.getU16(rxPlain, 6 + i * 2)
                            resendShardFromRing(reqFrameSeq, missingIdx)
                        }
                    }
                }

                GamingUdpProtocol.PKT_FEEDBACK -> {
                    if (isHost) {
                        val fb = GamingUdpProtocol.decodeFeedback(rxPlain, opened.plaintextLen)
                        if (fb != null) {
                            val recommended = congestion.onHostFeedback(fb, nowMonotonicUs()) { rttUs ->
                                lastRttUs = rttUs
                                onRttUpdatedMs?.invoke((rttUs + 500L) / 1000L)
                            }
                            if (fb.requestsIdr) {
                                onKeyframeRequested?.invoke()
                            }
                            if (recommended > 0) {
                                onBitrateRecommendationBps?.invoke(recommended)
                            }
                        }
                    }
                }

                GamingUdpProtocol.PKT_FRAME_TELEMETRY -> {
                    if (onFrameTelemetry != null) {
                        GamingUdpProtocol.decodeFrameTelemetry(rxPlain, opened.plaintextLen)?.let { tel ->
                            onFrameTelemetry.invoke(tel)
                        }
                    }
                }

                else -> {
                    // Silently drop unknown or unnegotiated W2U packet types (rate-limited warning, NEVER disconnect)
                    val nowMs = System.currentTimeMillis()
                    val prevMs = lastUnknownPktLogMs.get()
                    if (nowMs - prevMs >= UNKNOWN_PKT_LOG_INTERVAL_MS &&
                        lastUnknownPktLogMs.compareAndSet(prevMs, nowMs)
                    ) {
                        AppLogger.w(
                            "GamingUdp",
                            "Dropping unnegotiated/unknown W2U packet type 0x%02X (len=%d)".format(
                                opened.packetType.toInt() and 0xFF,
                                opened.plaintextLen
                            )
                        )
                    }
                }
            }
        }
    }

    /**
     * Runs an authenticated bidirectional UDP reachability probe on [Dispatchers.IO] (default 1000 ms).
     * Returns `true` only when a matching `PKT_PROBE_PONG` echoes our nonce within [timeoutMs].
     */
    suspend fun probeReachability(timeoutMs: Long = GamingChannelNegotiator.DEFAULT_PROBE_TIMEOUT_MS): Boolean =
        withContext(Dispatchers.IO) {
            if (closed.get() || cipher == null || peerAddress == null) return@withContext false
            val rawNonce = System.nanoTime() xor 0x57325501L
            val nonce = if (rawNonce == 0L) 1L else rawNonce
            val latch = CountDownLatch(1)
            peerVerified.set(false)
            pendingProbeNonce = nonce
            pendingProbeLatch = latch

            try {
                val startMs = System.currentTimeMillis()
                var attempt = 0
                while (!closed.get() && latch.count > 0L) {
                    val remaining = timeoutMs - (System.currentTimeMillis() - startMs)
                    if (remaining <= 0L) break
                    sendProbePacket(GamingUdpProtocol.PKT_PROBE_PING, nonce, nowMonotonicUs())
                    attempt++
                    val sliceMs = if (attempt <= 3) 65L else 150L
                    if (latch.await(minOf(sliceMs, remaining), TimeUnit.MILLISECONDS)) {
                        break
                    }
                }
            } finally {
                pendingProbeLatch = null
                pendingProbeNonce = 0L
            }
            val ok = !closed.get() && latch.count == 0L && peerVerified.get()
            AppLogger.i("GamingUdp", "UDP reachability probe finished: ok=$ok (rtt=${lastRttUs / 1000}ms)")
            ok
        }

    fun sendMediaFrame(frame: MediaFrame): Boolean {
        if (!isActiveAndVerified) return false
        val payloadLen = frame.header.payloadLen.coerceIn(0, frame.payload.size)
        if (payloadLen <= 0) return false

        val dataShards = (payloadLen + GamingUdpProtocol.MAX_SHARD_PAYLOAD - 1) / GamingUdpProtocol.MAX_SHARD_PAYLOAD
        val parityShards = GamingUdpProtocol.computeParityCount(
            dataShards = dataShards,
            isKeyframe = frame.header.isKeyframe,
            lossPermille = congestion.observedLossPermille,
            fecEnabled = fecEnabled
        )
        val timestampUs = nowMonotonicUs()

        retransmitRing.store(
            frameSeq = frame.header.seq,
            codec = frame.header.codec,
            flags = frame.header.flags,
            width = frame.header.width,
            height = frame.header.height,
            timestampUs = timestampUs,
            dataShards = dataShards,
            parityShards = parityShards,
            payload = frame.payload,
            payloadLen = payloadLen
        )

        val paceLargeFrame = dataShards > PACING_SHARD_THRESHOLD
        var packetsSent = 0

        synchronized(mediaEncodeLock) {
            for (shardIdx in 0 until dataShards) {
                if (closed.get()) return false
                val start = shardIdx * GamingUdpProtocol.MAX_SHARD_PAYLOAD
                val shardLen = minOf(GamingUdpProtocol.MAX_SHARD_PAYLOAD, payloadLen - start)
                GamingUdpProtocol.encodeMediaDataHeader(
                    out = mediaTxPlaintextBuf,
                    frameSeq = frame.header.seq,
                    shardIdx = shardIdx,
                    dataShards = dataShards,
                    parityShards = parityShards,
                    codec = frame.header.codec,
                    flags = frame.header.flags,
                    width = frame.header.width,
                    height = frame.header.height,
                    timestampUs = timestampUs,
                    shardLen = shardLen
                )
                System.arraycopy(
                    frame.payload,
                    start,
                    mediaTxPlaintextBuf,
                    GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE,
                    shardLen
                )
                // Acquire txLock per individual packet so audio & input packets interleave immediately
                synchronized(txLock) {
                    sendEncryptedLocked(
                        GamingUdpProtocol.MAGIC_MEDIA,
                        GamingUdpProtocol.PKT_MEDIA_DATA,
                        mediaTxPlaintextBuf,
                        GamingUdpProtocol.MEDIA_DATA_HEADER_SIZE + shardLen
                    )
                }
                packetsSent++
                if (paceLargeFrame && packetsSent % PACING_BURST_PACKETS == 0) {
                    LockSupport.parkNanos(PACING_PAUSE_NS)
                }
            }

            if (parityShards > 0 && !closed.get()) {
                fecEncoder.generateParityShards(
                    frameSeq = frame.header.seq,
                    payload = frame.payload,
                    payloadLen = payloadLen,
                    dataShards = dataShards,
                    parityShards = parityShards,
                    outPlaintext = mediaTxPlaintextBuf
                ) { parityPlainLen ->
                    synchronized(txLock) {
                        sendEncryptedLocked(
                            GamingUdpProtocol.MAGIC_MEDIA,
                            GamingUdpProtocol.PKT_FEC_PARITY,
                            mediaTxPlaintextBuf,
                            parityPlainLen
                        )
                    }
                    packetsSent++
                    if (paceLargeFrame && packetsSent % PACING_BURST_PACKETS == 0) {
                        LockSupport.parkNanos(PACING_PAUSE_NS)
                    }
                }
            }
        }
        return true
    }

    /**
     * Sends an encrypted `W2U` `0x07` (`PKT_AUDIO_DATA`) datagram containing the 20-byte `"WA"`
     * [AudioFrameHeader] followed by the audio payload bytes (zero heap allocations).
     */
    fun sendAudioFrame(frame: AudioFrame): Boolean {
        if (!isActiveAndVerified) return false
        val payloadLen = frame.header.payloadLen.coerceIn(0, frame.payload.size)
        val totalLen = W2wProtocol.AUDIO_FRAME_HEADER_SIZE + payloadLen
        if (totalLen > GamingUdpProtocol.MAX_AUDIO_UDP_PLAINTEXT) return false

        synchronized(txLock) {
            frame.header.encodeInto(txPlaintextBuf, 0, overridePayloadLen = payloadLen)
            if (payloadLen > 0) {
                System.arraycopy(
                    frame.payload,
                    0,
                    txPlaintextBuf,
                    W2wProtocol.AUDIO_FRAME_HEADER_SIZE,
                    payloadLen
                )
            }
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_MEDIA,
                GamingUdpProtocol.PKT_AUDIO_DATA,
                txPlaintextBuf,
                totalLen
            )
        }
    }

    /** Zero-allocation primitive relative mouse input (`W2I MouseRel`). */
    fun sendMouseRel(
        dx: Int,
        dy: Int,
        buttonsMask: Int = 0,
        changedMask: Int = 0,
        wheelV: Int = 0,
        wheelH: Int = 0
    ): Boolean {
        if (!isActiveAndVerified) return false
        val seq = inputSeq.getAndIncrement()
        val tsUsLow = nowMonotonicUs() and 0xFFFFFFFFL
        val wv = wheelV.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
        val wh = wheelH.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
        synchronized(txLock) {
            val pktType = GamingUdpProtocol.encodeMouseRelInto(
                txPlaintextBuf, seq, tsUsLow, dx, dy, buttonsMask, changedMask, wv, wh
            )
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_INPUT,
                pktType,
                txPlaintextBuf,
                GamingUdpProtocol.INPUT_PLAINTEXT_SIZE
            )
        }
    }

    /** Zero-allocation primitive absolute mouse input (`W2I MouseAbs`). */
    fun sendMouseAbs(
        xU16: Int,
        yU16: Int,
        action: Int = 0,
        button: Int = 0,
        wheelV: Short = 0
    ): Boolean {
        if (!isActiveAndVerified) return false
        val seq = inputSeq.getAndIncrement()
        val tsUsLow = nowMonotonicUs() and 0xFFFFFFFFL
        synchronized(txLock) {
            val pktType = GamingUdpProtocol.encodeMouseAbsInto(
                txPlaintextBuf, seq, tsUsLow, xU16, yU16, action, button, wheelV
            )
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_INPUT,
                pktType,
                txPlaintextBuf,
                GamingUdpProtocol.INPUT_PLAINTEXT_SIZE
            )
        }
    }

    /** Zero-allocation primitive HID key scan input (`W2I KeyScan`). */
    fun sendKeyScan(
        hidUsage: Int,
        pressed: Boolean,
        modifiers: Int,
        activeCount: Int,
        activeKeys: ByteArray
    ): Boolean {
        if (!isActiveAndVerified) return false
        val seq = inputSeq.getAndIncrement()
        val tsUsLow = nowMonotonicUs() and 0xFFFFFFFFL
        synchronized(txLock) {
            val pktType = GamingUdpProtocol.encodeKeyScanInto(
                txPlaintextBuf, seq, tsUsLow, hidUsage, pressed, modifiers, activeCount, activeKeys
            )
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_INPUT,
                pktType,
                txPlaintextBuf,
                GamingUdpProtocol.INPUT_PLAINTEXT_SIZE
            )
        }
    }

    fun sendBinaryInput(event: GamingUdpProtocol.BinaryInputEvent): Boolean {
        if (!isActiveAndVerified) return false
        synchronized(txLock) {
            val pktType = GamingUdpProtocol.encodeBinaryInput(txPlaintextBuf, event)
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_INPUT,
                pktType,
                txPlaintextBuf,
                GamingUdpProtocol.INPUT_PLAINTEXT_SIZE
            )
        }
    }

    fun sendFrameTelemetry(telemetry: GamingUdpProtocol.FrameTelemetryPacket): Boolean {
        if (!isActiveAndVerified) return false
        synchronized(txLock) {
            val len = GamingUdpProtocol.encodeFrameTelemetry(txPlaintextBuf, telemetry)
            return sendEncryptedLocked(
                GamingUdpProtocol.MAGIC_MEDIA,
                GamingUdpProtocol.PKT_FRAME_TELEMETRY,
                txPlaintextBuf,
                len
            )
        }
    }

    fun updateTargetBitrateKbps(bitrateKbps: Int) {
        congestion.setTargetBitrateKbps(bitrateKbps)
    }

    private fun handleReassemblerResult(
        res: GamingFrameReassembler.PushResult,
        nackBuf: ByteArray,
        onMediaFrame: ((MediaFrame) -> Unit)?,
        onKeyframeRequested: (() -> Unit)?
    ) {
        if (res.nackFrameSeq >= 0L && res.nackMissingIndices != null && res.nackMissingCount > 0) {
            val nackLen = GamingUdpProtocol.encodeNack(nackBuf, res.nackFrameSeq, res.nackMissingIndices, res.nackMissingCount)
            sendEncryptedPacket(GamingUdpProtocol.MAGIC_MEDIA, GamingUdpProtocol.PKT_NACK, nackBuf, nackLen)
        }
        if (res.needsIdr) {
            pendingIdrFlag.set(true)
            onKeyframeRequested?.invoke()
        }
        res.completedFrame?.let { frame ->
            onMediaFrame?.invoke(frame)
        }
    }

    private fun resendShardFromRing(frameSeq: Long, shardIdx: Int) {
        synchronized(txLock) {
            val len = retransmitRing.writeShardPlaintext(frameSeq, shardIdx, txPlaintextBuf)
            if (len > 0) {
                sendEncryptedLocked(
                    GamingUdpProtocol.MAGIC_MEDIA,
                    GamingUdpProtocol.PKT_MEDIA_DATA,
                    txPlaintextBuf,
                    len
                )
            }
        }
    }

    private fun sendProbePacket(pktType: Byte, nonce: Long, timestampUs: Long) {
        synchronized(txLock) {
            val len = GamingUdpProtocol.encodeProbe(txPlaintextBuf, nonce, timestampUs)
            sendEncryptedLocked(GamingUdpProtocol.MAGIC_MEDIA, pktType, txPlaintextBuf, len)
        }
    }

    private fun sendEncryptedPacket(magic3: ByteArray, pktType: Byte, plaintext: ByteArray, len: Int): Boolean {
        synchronized(txLock) {
            return sendEncryptedLocked(magic3, pktType, plaintext, len)
        }
    }

    private fun sendEncryptedLocked(magic3: ByteArray, pktType: Byte, plaintext: ByteArray, len: Int): Boolean {
        if (closed.get()) return false
        val activeCipher = cipher ?: return false
        val peer = peerAddress ?: return false
        val seq = txPacketSeq.getAndIncrement()
        return runCatching {
            val wireLen = activeCipher.sealInto(magic3, pktType, seq, plaintext, len, txWireBuf)
            txDatagram.setData(txWireBuf, 0, wireLen)
            txDatagram.socketAddress = peer
            socket.send(txDatagram)
            true
        }.getOrDefault(false)
    }

    fun close() {
        if (closed.compareAndSet(false, true)) {
            peerVerified.set(false)
            pendingProbeLatch?.countDown()
            feedbackJob?.cancel()
            runCatching { socket.close() }
            stopRxThread()
        }
    }

    companion object {
        private const val LOSS_WINDOW_US = 250_000L
        private const val PACING_SHARD_THRESHOLD = 12
        private const val PACING_BURST_PACKETS = 6
        private const val PACING_PAUSE_NS = 150_000L
        private const val UNKNOWN_PKT_LOG_INTERVAL_MS = 5_000L
    }
}
