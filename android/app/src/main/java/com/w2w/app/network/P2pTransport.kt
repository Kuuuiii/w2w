package com.w2w.app.network

import android.content.Context
import android.os.Process
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.AudioFrameHeader
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.DiagnosticSeverity
import com.w2w.app.protocol.DiagnosticTriplet
import com.w2w.app.protocol.IceCandidateInfo
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.MediaFrameHeader
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.nio.charset.StandardCharsets
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

class P2pSession(
    private val socket: Socket,
    val remoteAddress: String,
    val channelKind: ChannelKind,
    private val prefetchedMagic: ByteArray? = null,
    private val aeadChannel: DirectStreamAead.Channel? = null,
    val transportSasCode: String? = null,
    val negotiatedTransportCaps: Int = 0
) {
    private class PendingControl(
        val jsonBytes: ByteArray,
        val completion: CountDownLatch? = null
    ) {
        @Volatile
        var sent: Boolean = false
    }

    private class PendingVideo(
        val header: MediaFrameHeader,
        val payload: ByteArray,
        val payloadLen: Int
    )

    init {
        P2pTransport.tuneLowLatencySocket(socket)
    }

    val isEncrypted: Boolean
        get() = aeadChannel != null

    val remoteInetAddress: InetAddress?
        get() = runCatching { socket.inetAddress }.getOrNull()

    private val input = DataInputStream(BufferedInputStream(socket.getInputStream(), 64 * 1024))
    private val output = BufferedOutputStream(socket.getOutputStream(), 64 * 1024)
    private val txLock = ReentrantLock()
    private val txAvailable = txLock.newCondition()
    private val closed = AtomicBoolean(false)
    private val pingSeq = AtomicLong(1L)

    // Strict priority outbound queues guarded by txLock: Control > Audio (4) > Video (2)
    private val controlQueue = ArrayDeque<PendingControl>(16)
    private val audioQueue = ArrayDeque<AudioFrame>(MAX_TX_AUDIO_FRAMES + 1)
    private val videoQueue = ArrayDeque<PendingVideo>(MAX_TX_VIDEO_FRAMES + 1)
    private val videoBufferPool = ArrayDeque<ByteArray>(MAX_TX_VIDEO_POOL_ENTRIES)

    // Reusable framing buffers owned exclusively by txThread
    private val txControlPrefix = ByteArray(6).apply {
        this[0] = W2wProtocol.CONTROL_STREAM_MAGIC[0]
        this[1] = W2wProtocol.CONTROL_STREAM_MAGIC[1]
    }
    private val txMediaHeader = ByteArray(W2wProtocol.MEDIA_HEADER_SIZE)
    private val txAudioHeader = ByteArray(W2wProtocol.AUDIO_FRAME_HEADER_SIZE)
    private val txAeadVideoChunk = ByteArray(DirectStreamAead.MAX_RECORD_PLAINTEXT)
    private var txAeadAudioScratch = ByteArray(2048)

    private val txThread: Thread = Thread({
        runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO) }
        txLoop()
    }, "w2w-tcp-tx").apply {
        isDaemon = true
        start()
    }

    @Volatile
    var lastRttMs: Long = -1L
        private set

    val isClosed: Boolean
        get() = closed.get() || socket.isClosed

    fun sendControl(message: ControlMessage, waitForFlush: Boolean = true): Boolean {
        if (isClosed) return false
        val jsonBytes = message.toJsonString().toByteArray(StandardCharsets.UTF_8)
        if (jsonBytes.size > W2wProtocol.MAX_CONTROL_PAYLOAD_BYTES) return false
        val latch = if (waitForFlush && Thread.currentThread() !== txThread) CountDownLatch(1) else null
        val pending = PendingControl(jsonBytes, latch)
        val enqueued = txLock.withLock {
            if (isClosed) return@withLock false
            if (controlQueue.size >= MAX_TX_CONTROL_MESSAGES) {
                val dropped = controlQueue.removeFirst()
                dropped.completion?.countDown()
            }
            controlQueue.addLast(pending)
            txAvailable.signal()
            true
        }
        if (!enqueued) return false
        if (latch == null) return true
        return runCatching {
            if (latch.await(CONTROL_FLUSH_WAIT_MS, TimeUnit.MILLISECONDS)) {
                pending.sent
            } else {
                !isClosed
            }
        }.getOrDefault(false)
    }

    fun sendMediaFrame(frame: MediaFrame): Boolean {
        if (isClosed) return false
        val payloadLen = frame.header.payloadLen.coerceIn(0, frame.payload.size)
        return txLock.withLock {
            if (isClosed) return@withLock false
            if (videoQueue.size >= MAX_TX_VIDEO_FRAMES) {
                if (frame.header.isKeyframe) {
                    while (videoQueue.isNotEmpty()) {
                        recycleVideoBufferLocked(videoQueue.removeFirst().payload)
                    }
                } else {
                    // Preserve in-flight keyframe / existing chain; drop incoming P-frame cleanly
                    return@withLock false
                }
            }
            val copyBuf = acquireVideoBufferLocked(payloadLen)
            if (payloadLen > 0) {
                System.arraycopy(frame.payload, 0, copyBuf, 0, payloadLen)
            }
            videoQueue.addLast(PendingVideo(frame.header, copyBuf, payloadLen))
            txAvailable.signal()
            true
        }
    }

    fun sendAudioFrame(frame: AudioFrame): Boolean {
        if (isClosed) return false
        return txLock.withLock {
            if (isClosed) return@withLock false
            while (audioQueue.size >= MAX_TX_AUDIO_FRAMES) {
                audioQueue.removeFirst()
            }
            audioQueue.addLast(frame)
            txAvailable.signal()
            true
        }
    }

    private fun acquireVideoBufferLocked(minSize: Int): ByteArray {
        val needed = minSize.coerceAtLeast(1)
        val iter = videoBufferPool.iterator()
        while (iter.hasNext()) {
            val candidate = iter.next()
            if (candidate.size >= needed) {
                iter.remove()
                return candidate
            }
        }
        return ByteArray(maxOf(needed, 64 * 1024))
    }

    private fun recycleVideoBufferLocked(buf: ByteArray) {
        if (buf.size <= MAX_POOLED_VIDEO_BYTES && videoBufferPool.size < MAX_TX_VIDEO_POOL_ENTRIES) {
            videoBufferPool.addLast(buf)
        }
    }

    private fun txLoop() {
        var inFlightVideo: PendingVideo? = null
        var inFlightOffset = 0 // logical byte offset into (24B W2 header + payload)

        try {
            while (!closed.get()) {
                var ctrl: PendingControl? = null
                var audio: AudioFrame? = null
                var videoToWritePlain: PendingVideo? = null

                txLock.withLock {
                    while (!closed.get() &&
                        controlQueue.isEmpty() &&
                        audioQueue.isEmpty() &&
                        inFlightVideo == null &&
                        videoQueue.isEmpty()
                    ) {
                        txAvailable.await()
                    }
                    if (closed.get()) return
                    // Control & Audio ALWAYS preempt between 32 KiB encrypted video chunks!
                    when {
                        controlQueue.isNotEmpty() -> ctrl = controlQueue.removeFirst()
                        audioQueue.isNotEmpty() -> audio = audioQueue.removeFirst()
                        inFlightVideo != null -> Unit
                        videoQueue.isNotEmpty() -> {
                            val next = videoQueue.removeFirst()
                            if (aeadChannel != null) {
                                inFlightVideo = next
                                inFlightOffset = 0
                            } else {
                                videoToWritePlain = next
                            }
                        }
                    }
                }

                when {
                    ctrl != null -> {
                        val item = ctrl!!
                        val ok = writeControlNow(item.jsonBytes)
                        item.sent = ok
                        item.completion?.countDown()
                        if (!ok) {
                            close()
                            return
                        }
                    }

                    audio != null -> {
                        if (!writeAudioNow(audio!!)) {
                            close()
                            return
                        }
                    }

                    videoToWritePlain != null -> {
                        val item = videoToWritePlain!!
                        val ok = try {
                            writeVideoPlainNow(item.header, item.payload, item.payloadLen)
                        } finally {
                            txLock.withLock {
                                recycleVideoBufferLocked(item.payload)
                            }
                        }
                        if (!ok) {
                            close()
                            return
                        }
                    }

                    inFlightVideo != null -> {
                        val item = inFlightVideo!!
                        val aead = aeadChannel!!
                        val totalLogicalLen = W2wProtocol.MEDIA_HEADER_SIZE + item.payloadLen
                        val remaining = totalLogicalLen - inFlightOffset
                        val chunkLen = minOf(DirectStreamAead.MAX_RECORD_PLAINTEXT, remaining)
                        val moreFragments = (inFlightOffset + chunkLen) < totalLogicalLen

                        val ok = runCatching {
                            if (inFlightOffset == 0) {
                                item.header.encodeInto(txAeadVideoChunk, 0, overridePayloadLen = item.payloadLen)
                                val firstPayloadBytes = chunkLen - W2wProtocol.MEDIA_HEADER_SIZE
                                if (firstPayloadBytes > 0) {
                                    System.arraycopy(
                                        item.payload,
                                        0,
                                        txAeadVideoChunk,
                                        W2wProtocol.MEDIA_HEADER_SIZE,
                                        firstPayloadBytes
                                    )
                                }
                                aead.writeRecord(
                                    output = output,
                                    recType = DirectStreamAead.REC_TYPE_MEDIA,
                                    moreFragments = moreFragments,
                                    plaintext = txAeadVideoChunk,
                                    offset = 0,
                                    len = chunkLen,
                                    flush = true
                                )
                            } else {
                                val payloadOff = inFlightOffset - W2wProtocol.MEDIA_HEADER_SIZE
                                aead.writeRecord(
                                    output = output,
                                    recType = DirectStreamAead.REC_TYPE_MEDIA,
                                    moreFragments = moreFragments,
                                    plaintext = item.payload,
                                    offset = payloadOff,
                                    len = chunkLen,
                                    flush = true
                                )
                            }
                            true
                        }.getOrDefault(false)

                        inFlightOffset += chunkLen
                        if (!ok || !moreFragments) {
                            inFlightVideo = null
                            inFlightOffset = 0
                            txLock.withLock {
                                recycleVideoBufferLocked(item.payload)
                            }
                        }
                        if (!ok) {
                            close()
                            return
                        }
                    }
                }
            }
        } catch (_: InterruptedException) {
            // Normal exit on close()
        } finally {
            inFlightVideo?.let { leftover ->
                txLock.withLock { recycleVideoBufferLocked(leftover.payload) }
            }
            drainPendingOnClose()
        }
    }

    private fun writeControlNow(jsonBytes: ByteArray): Boolean = runCatching {
        val aead = aeadChannel
        if (aead != null) {
            aead.writeMessage(output, DirectStreamAead.REC_TYPE_CONTROL, jsonBytes, 0, jsonBytes.size)
            return@runCatching true
        }
        val len = jsonBytes.size
        txControlPrefix[2] = ((len ushr 24) and 0xFF).toByte()
        txControlPrefix[3] = ((len ushr 16) and 0xFF).toByte()
        txControlPrefix[4] = ((len ushr 8) and 0xFF).toByte()
        txControlPrefix[5] = (len and 0xFF).toByte()
        output.write(txControlPrefix, 0, 6)
        output.write(jsonBytes, 0, len)
        output.flush()
        true
    }.getOrDefault(false)

    private fun writeAudioNow(frame: AudioFrame): Boolean = runCatching {
        val payloadLen = frame.header.payloadLen.coerceIn(0, frame.payload.size)
        val aead = aeadChannel
        if (aead != null) {
            val totalLen = W2wProtocol.AUDIO_FRAME_HEADER_SIZE + payloadLen
            if (txAeadAudioScratch.size < totalLen) {
                txAeadAudioScratch = ByteArray(maxOf(totalLen, txAeadAudioScratch.size * 2))
            }
            frame.header.encodeInto(txAeadAudioScratch, 0, overridePayloadLen = payloadLen)
            if (payloadLen > 0) {
                System.arraycopy(
                    frame.payload,
                    0,
                    txAeadAudioScratch,
                    W2wProtocol.AUDIO_FRAME_HEADER_SIZE,
                    payloadLen
                )
            }
            aead.writeMessage(output, DirectStreamAead.REC_TYPE_AUDIO, txAeadAudioScratch, 0, totalLen)
            return@runCatching true
        }
        frame.header.encodeInto(txAudioHeader, 0, overridePayloadLen = payloadLen)
        output.write(txAudioHeader, 0, W2wProtocol.AUDIO_FRAME_HEADER_SIZE)
        if (payloadLen > 0) {
            output.write(frame.payload, 0, payloadLen)
        }
        output.flush()
        true
    }.getOrDefault(false)

    private fun writeVideoPlainNow(header: MediaFrameHeader, payload: ByteArray, payloadLen: Int): Boolean = runCatching {
        header.encodeInto(txMediaHeader, 0, overridePayloadLen = payloadLen)
        output.write(txMediaHeader, 0, W2wProtocol.MEDIA_HEADER_SIZE)
        if (payloadLen > 0) {
            output.write(payload, 0, payloadLen)
        }
        output.flush()
        true
    }.getOrDefault(false)

    private fun drainPendingOnClose() {
        txLock.withLock {
            while (controlQueue.isNotEmpty()) {
                controlQueue.removeFirst().completion?.countDown()
            }
            audioQueue.clear()
            videoQueue.clear()
            videoBufferPool.clear()
        }
    }

    fun startLoops(
        scope: CoroutineScope,
        onControl: (ControlMessage) -> Unit,
        onMediaFrame: (MediaFrame) -> Unit,
        onRttUpdated: (Long) -> Unit,
        onDisconnected: (String) -> Unit,
        onAudioFrame: ((AudioFrame) -> Unit)? = null
    ): Pair<Job, Job> {
        val readJob = scope.launch(Dispatchers.IO) {
            try {
                val aead = aeadChannel
                if (aead != null) {
                    runEncryptedReadLoop(
                        aead = aead,
                        onControl = onControl,
                        onMediaFrame = onMediaFrame,
                        onRttUpdated = onRttUpdated,
                        onAudioFrame = onAudioFrame
                    )
                } else {
                    runPlaintextReadLoop(
                        onControl = onControl,
                        onMediaFrame = onMediaFrame,
                        onRttUpdated = onRttUpdated,
                        onAudioFrame = onAudioFrame
                    )
                }
                onDisconnected("session_closed")
            } catch (_: EOFException) {
                onDisconnected("peer_closed_connection")
            } catch (t: Throwable) {
                if (!closed.get()) {
                    onDisconnected(t.message ?: t::class.java.simpleName)
                }
            } finally {
                close()
            }
        }

        val heartbeatJob = scope.launch(Dispatchers.IO) {
            while (isActive && !isClosed) {
                delay(2000L)
                if (!sendControl(ControlMessage.Ping(pingSeq.getAndIncrement(), System.currentTimeMillis()))) {
                    break
                }
            }
        }

        return readJob to heartbeatJob
    }

    private fun runEncryptedReadLoop(
        aead: DirectStreamAead.Channel,
        onControl: (ControlMessage) -> Unit,
        onMediaFrame: (MediaFrame) -> Unit,
        onRttUpdated: (Long) -> Unit,
        onAudioFrame: ((AudioFrame) -> Unit)?
    ) {
        while (!isClosed) {
            val msg = aead.readMessage(input)
            when (msg.recordType) {
                DirectStreamAead.REC_TYPE_CONTROL -> {
                    val json = String(msg.payload, StandardCharsets.UTF_8)
                    val parsed = ControlMessage.fromJsonString(json) ?: continue
                    dispatchControlMessage(parsed, onControl, onRttUpdated)
                }

                DirectStreamAead.REC_TYPE_MEDIA -> {
                    val frame = MediaFrame.decode(msg.payload)
                    onMediaFrame(frame)
                }

                DirectStreamAead.REC_TYPE_AUDIO -> {
                    if (onAudioFrame != null) {
                        val audioFrame = AudioFrame.decode(msg.payload)
                        onAudioFrame.invoke(audioFrame)
                    }
                }
            }
        }
    }

    private fun runPlaintextReadLoop(
        onControl: (ControlMessage) -> Unit,
        onMediaFrame: (MediaFrame) -> Unit,
        onRttUpdated: (Long) -> Unit,
        onAudioFrame: ((AudioFrame) -> Unit)?
    ) {
        val magic = ByteArray(2)
        val rxMediaHeader = ByteArray(W2wProtocol.MEDIA_HEADER_SIZE)
        val rxAudioHeader = ByteArray(W2wProtocol.AUDIO_FRAME_HEADER_SIZE)
        var rxControlBuf = ByteArray(4096)
        var initialMagic = prefetchedMagic?.takeIf { it.size == 2 }
        while (!isClosed) {
            if (initialMagic != null) {
                magic[0] = initialMagic[0]
                magic[1] = initialMagic[1]
                initialMagic = null
            } else {
                input.readFully(magic)
            }
            when {
                magic[0] == W2wProtocol.MEDIA_MAGIC[0] && magic[1] == W2wProtocol.MEDIA_MAGIC[1] -> {
                    rxMediaHeader[0] = magic[0]
                    rxMediaHeader[1] = magic[1]
                    input.readFully(rxMediaHeader, 2, W2wProtocol.MEDIA_HEADER_SIZE - 2)
                    val header = MediaFrameHeader.decode(rxMediaHeader, 0)
                    val payload = ByteArray(header.payloadLen)
                    input.readFully(payload)
                    onMediaFrame(MediaFrame(header, payload))
                }

                magic[0] == W2wProtocol.AUDIO_FRAME_MAGIC[0] && magic[1] == W2wProtocol.AUDIO_FRAME_MAGIC[1] -> {
                    rxAudioHeader[0] = magic[0]
                    rxAudioHeader[1] = magic[1]
                    input.readFully(rxAudioHeader, 2, W2wProtocol.AUDIO_FRAME_HEADER_SIZE - 2)
                    val header = AudioFrameHeader.decode(rxAudioHeader, 0)
                    val payload = ByteArray(header.payloadLen)
                    if (header.payloadLen > 0) {
                        input.readFully(payload)
                    }
                    onAudioFrame?.invoke(AudioFrame(header, payload))
                }

                magic[0] == W2wProtocol.CONTROL_STREAM_MAGIC[0] && magic[1] == W2wProtocol.CONTROL_STREAM_MAGIC[1] -> {
                    val len = input.readInt()
                    if (len <= 0 || len > W2wProtocol.MAX_CONTROL_PAYLOAD_BYTES) {
                        throw IllegalStateException("Invalid control frame length: $len")
                    }
                    if (rxControlBuf.size < len) {
                        rxControlBuf = ByteArray(maxOf(len, rxControlBuf.size * 2))
                    }
                    input.readFully(rxControlBuf, 0, len)
                    val json = String(rxControlBuf, 0, len, StandardCharsets.UTF_8)
                    val msg = ControlMessage.fromJsonString(json) ?: continue
                    dispatchControlMessage(msg, onControl, onRttUpdated)
                }

                else -> {
                    throw IllegalStateException(
                        "Unknown frame magic: 0x%02X 0x%02X".format(magic[0], magic[1])
                    )
                }
            }
        }
    }

    private fun dispatchControlMessage(
        msg: ControlMessage,
        onControl: (ControlMessage) -> Unit,
        onRttUpdated: (Long) -> Unit
    ) {
        when (msg) {
            is ControlMessage.Ping -> {
                sendControl(ControlMessage.Pong(msg.seq, msg.sentMs), waitForFlush = false)
            }

            is ControlMessage.Pong -> {
                val rtt = (System.currentTimeMillis() - msg.echoedMs).coerceAtLeast(0L)
                lastRttMs = rtt
                onRttUpdated(rtt)
            }

            else -> onControl(msg)
        }
    }

    fun close() {
        if (closed.compareAndSet(false, true)) {
            txLock.withLock {
                txAvailable.signalAll()
            }
            txThread.interrupt()
            runCatching { socket.close() }
            drainPendingOnClose()
        }
    }

    companion object {
        private const val MAX_TX_CONTROL_MESSAGES = 256
        private const val MAX_TX_AUDIO_FRAMES = 6
        private const val MAX_TX_VIDEO_FRAMES = 2
        private const val MAX_TX_VIDEO_POOL_ENTRIES = 3
        private const val MAX_POOLED_VIDEO_BYTES = 1024 * 1024
        private const val CONTROL_FLUSH_WAIT_MS = 500L
    }
}

object P2pTransport {
    private const val SOCKET_BUFFER_BYTES = 131_072 // 128 KiB to curb TCP Bufferbloat
    private const val IPTOS_LOWDELAY = 0x10
    const val WE_HANDSHAKE_TIMEOUT_MS = 3000
    const val USB_FORWARD_TIMEOUT_MS = 2500
    const val USB_REVERSE_DIAL_TIMEOUT_MS = 3500

    fun tuneLowLatencySocket(socket: Socket) {
        runCatching { socket.tcpNoDelay = true }
        runCatching { socket.trafficClass = IPTOS_LOWDELAY }
        runCatching { socket.sendBufferSize = SOCKET_BUFFER_BYTES }
        runCatching { socket.receiveBufferSize = SOCKET_BUFFER_BYTES }
    }

    fun formatEndpoint(host: String, port: Int): String =
        if (host.contains(':') && !host.startsWith("[")) "[$host]:$port" else "$host:$port"

    fun openHostListener(preferredPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT): ServerSocket {
        val listener = runCatching {
            ServerSocket().apply {
                reuseAddress = true
                bind(InetSocketAddress(preferredPort))
            }
        }.getOrElse { err ->
            AppLogger.w("P2pTransport", "Preferred port $preferredPort unavailable (${err.message}); falling back to ephemeral port")
            ServerSocket().apply {
                reuseAddress = true
                bind(InetSocketAddress(0))
            }
        }
        AppLogger.i("P2pTransport", "Host TCP dual-stack listener bound on ${listener.localSocketAddress} (port=${listener.localPort})")
        return listener
    }

    /**
     * Completes a role-preserving `"WE"` 1-RTT AEAD handshake on a newly accepted reverse-dial socket
     * where the **Controller** opened the temporary TCP listener (to escape Windows Public firewall on USB RNDIS)
     * and the **Host** dialed outbound.
     *
     * Role flags remain strictly preserved (`Host=1, Controller=0`) and the Transcript-derived 4-digit SAS
     * MUST still be confirmed on the Host — never bypassed!
     */
    fun acceptReverseDialAsController(
        listener: ServerSocket,
        localCaps: Int = W2wProtocol.localCapabilities(),
        timeoutMs: Int = USB_REVERSE_DIAL_TIMEOUT_MS
    ): Result<P2pSession> = runCatching {
        listener.soTimeout = timeoutMs
        val incoming = listener.accept()
        try {
            tuneLowLatencySocket(incoming)
            incoming.soTimeout = WE_HANDSHAKE_TIMEOUT_MS
            val hs = DirectStreamAead.performHandshake(
                input = incoming.getInputStream(),
                output = incoming.getOutputStream(),
                isHost = false, // Strictly preserve Controller role!
                localCaps = localCaps
            )
            incoming.soTimeout = 0
            val remote = incoming.remoteSocketAddress?.toString()?.removePrefix("/") ?: "usb-reverse"
            AppLogger.i("P2pTransport", "USB reverse-dial accepted from $remote (WE AEAD SAS=${hs.sas4})")
            P2pSession(
                socket = incoming,
                remoteAddress = remote,
                channelKind = ChannelKind.WIRED_USB,
                aeadChannel = hs.channel,
                transportSasCode = hs.sas4,
                negotiatedTransportCaps = hs.negotiatedCaps
            )
        } catch (t: Throwable) {
            runCatching { incoming.close() }
            throw t
        }
    }

    /**
     * Host-side outbound reverse-dial helper for USB-C firewall escape:
     * dials the Controller's temporary local port while strictly executing `isHost = true` `"WE"` handshake.
     */
    fun dialReverseAsHost(
        targetHost: String,
        targetPort: Int,
        localCaps: Int = W2wProtocol.localCapabilities(),
        timeoutMs: Int = USB_FORWARD_TIMEOUT_MS
    ): Result<P2pSession> = runCatching {
        val socket = Socket()
        try {
            tuneLowLatencySocket(socket)
            socket.connect(InetSocketAddress(InetAddress.getByName(targetHost), targetPort), timeoutMs)
            socket.soTimeout = WE_HANDSHAKE_TIMEOUT_MS
            val hs = DirectStreamAead.performHandshake(
                input = socket.getInputStream(),
                output = socket.getOutputStream(),
                isHost = true, // Strictly preserve Host role!
                localCaps = localCaps
            )
            socket.soTimeout = 0
            val endpoint = formatEndpoint(targetHost, targetPort)
            AppLogger.i("P2pTransport", "Host reverse-dial connected to $endpoint (WE AEAD SAS=${hs.sas4})")
            P2pSession(
                socket = socket,
                remoteAddress = endpoint,
                channelKind = ChannelKind.WIRED_USB,
                aeadChannel = hs.channel,
                transportSasCode = hs.sas4,
                negotiatedTransportCaps = hs.negotiatedCaps
            )
        } catch (t: Throwable) {
            runCatching { socket.close() }
            throw t
        }
    }

    fun connectToTarget(
        candidates: List<IceCandidateInfo>,
        localProfile: LocalNetworkProfile,
        timeoutMs: Int = 4500,
        context: Context? = null,
        allowLegacyPlaintext: Boolean = false,
        localCaps: Int = W2wProtocol.localCapabilities(),
        enableUsbReverseDial: Boolean = true
    ): Result<P2pSession> {
        val localized = context?.let { LocaleHelper.localizedContext(it) }
        if (candidates.isEmpty()) {
            AppLogger.w("P2pTransport", "connectToTarget aborted: empty candidate list")
            return Result.failure(
                P2pDiagnosticException(
                    DiagnosticTriplet(
                        localNet = localProfile.summaryLabel,
                        remoteNet = localized?.getString(R.string.p2p_no_candidates_remote) ?: "No candidates",
                        failureReason = localized?.getString(R.string.p2p_no_candidates_reason)
                            ?: "Peer did not provide any reachable IP/port candidates.",
                        suggestedAction = localized?.getString(R.string.p2p_no_candidates_action)
                            ?: "Ensure Hosting is enabled on the target device, then copy a fresh offline code or refresh LAN discovery.",
                        severity = DiagnosticSeverity.ERROR
                    )
                )
            )
        }

        val sorted = candidates.sortedBy { candidatePriority(it.kind) }
        var lastError: Throwable? = null
        var sawAeadRejection = false
        var usbFirewallSuspected = false

        for (cand in sorted) {
            val cleanIp = cand.ip.trim().removePrefix("[").removeSuffix("]")
            val endpoint = formatEndpoint(cleanIp, cand.port)
            val kind = resolveCandidateKind(cand.kind, cleanIp, localProfile)
            val effectiveTimeout = if (kind == ChannelKind.WIRED_USB) {
                minOf(timeoutMs, USB_FORWARD_TIMEOUT_MS)
            } else {
                timeoutMs
            }

            AppLogger.i("P2pTransport", "Trying candidate $endpoint (kind=${kind.wireName}, timeout=${effectiveTimeout}ms)")
            val socket = Socket()
            try {
                tuneLowLatencySocket(socket)
                val resolvedAddr = InetAddress.getByName(cleanIp)
                socket.connect(InetSocketAddress(resolvedAddr, cand.port), effectiveTimeout)

                // Attempt mandatory 1-RTT WE AEAD handshake
                socket.soTimeout = WE_HANDSHAKE_TIMEOUT_MS
                val hs = try {
                    DirectStreamAead.performHandshake(
                        input = socket.getInputStream(),
                        output = socket.getOutputStream(),
                        isHost = false,
                        localCaps = localCaps
                    )
                } catch (aeadErr: DirectStreamAeadException) {
                    runCatching { socket.close() }
                    if (!allowLegacyPlaintext) {
                        sawAeadRejection = true
                        lastError = aeadErr
                        AppLogger.w(
                            "P2pTransport",
                            "Fail-Closed: peer at $endpoint did not complete WE AEAD handshake (${aeadErr.message})"
                        )
                        continue
                    }
                    // Explicit legacy opt-in: open a fresh plaintext socket
                    AppLogger.w(
                        "P2pTransport",
                        "WE handshake failed (${aeadErr.message}); retrying legacy plaintext because allowLegacyPlaintext=true"
                    )
                    val legacySock = Socket()
                    tuneLowLatencySocket(legacySock)
                    legacySock.connect(InetSocketAddress(resolvedAddr, cand.port), effectiveTimeout)
                    return Result.success(P2pSession(legacySock, endpoint, kind))
                }

                socket.soTimeout = 0
                AppLogger.i(
                    "P2pTransport",
                    "Connected to $endpoint via ${kind.wireName} [WE AEAD encrypted, SAS=${hs.sas4}, caps=0x${hs.negotiatedCaps.toString(16)}]"
                )
                return Result.success(
                    P2pSession(
                        socket = socket,
                        remoteAddress = endpoint,
                        channelKind = kind,
                        aeadChannel = hs.channel,
                        transportSasCode = hs.sas4,
                        negotiatedTransportCaps = hs.negotiatedCaps
                    )
                )
            } catch (t: Throwable) {
                lastError = t
                AppLogger.w("P2pTransport", "Candidate $endpoint failed: ${t::class.java.simpleName}: ${t.message}")
                runCatching { socket.close() }

                // USB-C Reverse-Dial Firewall Escape: if forward connect on WIRED_USB timed out,
                // advertise a short-lived local listen port so Host can dial outbound (preserving WE roles & SAS!)
                if (kind == ChannelKind.WIRED_USB && enableUsbReverseDial && t is SocketTimeoutException) {
                    usbFirewallSuspected = true
                    val reverseRes = attemptUsbReverseDial(
                        targetIp = cleanIp,
                        localProfile = localProfile,
                        localCaps = localCaps,
                        timeoutMs = USB_REVERSE_DIAL_TIMEOUT_MS
                    )
                    if (reverseRes.isSuccess) {
                        return reverseRes
                    }
                }
            }
        }

        val remoteSummary = sorted.joinToString(", ") { "${formatEndpoint(it.ip, it.port)}(${it.kind})" }
        val errMsg = lastError?.message ?: "Connection failed"
        AppLogger.e("P2pTransport", "All candidates failed ($remoteSummary): $errMsg")

        val failureReason = if (sawAeadRejection) {
            localized?.getString(R.string.p2p_aead_rejected_reason, errMsg)
                ?: "Peer did not complete encrypted WE handshake (fail-closed): $errMsg"
        } else {
            localized?.getString(R.string.p2p_connect_failed_reason, errMsg)
                ?: "All direct candidates timed out or were refused: $errMsg"
        }

        val suggestion = when {
            sawAeadRejection ->
                localized?.getString(R.string.p2p_aead_rejected_action)
                    ?: "Upgrade the remote w2w app to v1.4.0+, or explicitly enable Legacy Plaintext compatibility."
            usbFirewallSuspected ->
                localized?.getString(R.string.p2p_usb_firewall_action)
                    ?: "USB direct connect & reverse-dial timed out. Set Windows USB RNDIS adapter to Private network or allow TCP 47821."
            localProfile.isCellular && !localProfile.hasOverlay && localProfile.wiredUsbIps.isEmpty() ->
                localized?.getString(R.string.p2p_connect_failed_cell_action)
                    ?: "This device is on cellular without Overlay. Switch to the same Wi-Fi, or enable Tailscale / EasyTier on both devices."
            else ->
                localized?.getString(R.string.p2p_connect_failed_lan_action)
                    ?: "Ensure both devices share a LAN or Overlay network, Hosting is active, and the firewall allows the port."
        }

        return Result.failure(
            P2pDiagnosticException(
                DiagnosticTriplet(
                    localNet = localProfile.summaryLabel,
                    remoteNet = remoteSummary,
                    failureReason = failureReason,
                    suggestedAction = suggestion,
                    severity = DiagnosticSeverity.ERROR
                )
            )
        )
    }

    private fun attemptUsbReverseDial(
        targetIp: String,
        localProfile: LocalNetworkProfile,
        localCaps: Int,
        timeoutMs: Int
    ): Result<P2pSession> {
        val listener = runCatching {
            ServerSocket().apply {
                reuseAddress = true
                bind(InetSocketAddress(0))
            }
        }.getOrElse { return Result.failure(it) }

        val localPort = listener.localPort
        AppLogger.i(
            "P2pTransport",
            "USB forward TCP timed out; opening role-preserving reverse-dial listener on port $localPort for $targetIp"
        )

        val notifyThread = Thread({
            val sock = runCatching { DatagramSocket() }.getOrNull() ?: return@Thread
            try {
                val dest = InetAddress.getByName(targetIp)
                val payload = JSONObject().apply {
                    put("type", "usb_reverse_dial")
                    put("ctrl_port", localPort)
                    put("ctrl_ips", JSONArray(localProfile.wiredUsbIps))
                }.toString().toByteArray(StandardCharsets.UTF_8)
                val pkt = DatagramPacket(payload, payload.size, dest, W2wProtocol.UDP_DISCOVERY_PORT)
                val deadline = System.currentTimeMillis() + timeoutMs
                while (!listener.isClosed && System.currentTimeMillis() < deadline) {
                    runCatching { sock.send(pkt) }
                    try {
                        Thread.sleep(400L)
                    } catch (_: InterruptedException) {
                        break
                    }
                }
            } catch (_: Throwable) {
                // Best-effort reverse-dial trigger
            } finally {
                runCatching { sock.close() }
            }
        }, "w2w-usb-revdial-beacon").apply {
            isDaemon = true
            start()
        }

        return try {
            acceptReverseDialAsController(listener, localCaps = localCaps, timeoutMs = timeoutMs)
        } finally {
            runCatching { listener.close() }
            notifyThread.interrupt()
        }
    }

    private fun resolveCandidateKind(
        rawKind: String,
        cleanIp: String,
        localProfile: LocalNetworkProfile
    ): ChannelKind {
        return when (rawKind.lowercase()) {
            "usb", "wired_usb" -> ChannelKind.WIRED_USB
            "overlay" -> ChannelKind.OVERLAY
            "ipv6" -> ChannelKind.IPV6
            "lan" -> {
                if (!cleanIp.contains(':') && localProfile.wiredUsbIps.any { usbIp ->
                        !usbIp.contains(':') &&
                            usbIp.substringBeforeLast('.') == cleanIp.substringBeforeLast('.')
                    }
                ) {
                    ChannelKind.WIRED_USB
                } else {
                    ChannelKind.LAN
                }
            }
            else -> if (cleanIp.contains(':')) ChannelKind.IPV6 else ChannelKind.LAN
        }
    }

    private fun candidatePriority(kind: String): Int = when (kind.lowercase()) {
        "usb", "wired_usb" -> 0
        "overlay" -> 1
        "lan" -> 2
        "ipv6" -> 3
        else -> 4
    }
}

class P2pDiagnosticException(
    val diagnostic: DiagnosticTriplet
) : Exception(diagnostic.failureReason)
