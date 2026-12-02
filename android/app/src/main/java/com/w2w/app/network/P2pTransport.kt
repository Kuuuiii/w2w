package com.w2w.app.network

import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.protocol.W2wProtocol.ControlMessage
import com.w2w.app.protocol.W2wProtocol.DiagnosticSeverity
import com.w2w.app.protocol.W2wProtocol.DiagnosticTriplet
import com.w2w.app.protocol.W2wProtocol.MediaFrame
import com.w2w.app.protocol.W2wProtocol.MediaFrameHeader
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * 局域网 / Overlay / IPv6 直连点对点会话传输引擎。
 *
 * 线缆复用协议：
 * - 媒体帧：直接使用 SPEC 24B 大端头（魔数 "W2"）+ payload；
 * - 控制帧：魔数 "WC" + 4B 大端 length + UTF-8 JSON ControlMessage。
 */
class P2pSession(
    private val socket: Socket,
    val remoteAddress: String,
    val channelKind: ChannelKind
) {
    private val input = DataInputStream(BufferedInputStream(socket.getInputStream(), 64 * 1024))
    private val output = BufferedOutputStream(socket.getOutputStream(), 64 * 1024)
    private val writeLock = Any()
    private val closed = AtomicBoolean(false)
    private val pingSeq = AtomicLong(1L)

    @Volatile
    var lastRttMs: Long = -1L
        private set

    val isClosed: Boolean
        get() = closed.get() || socket.isClosed

    fun sendControl(message: ControlMessage): Boolean {
        if (isClosed) return false
        val jsonBytes = message.toJsonString().toByteArray(StandardCharsets.UTF_8)
        if (jsonBytes.size > W2wProtocol.MAX_CONTROL_PAYLOAD_BYTES) return false
        val prefix = ByteBuffer.allocate(6).order(ByteOrder.BIG_ENDIAN).apply {
            put(W2wProtocol.CONTROL_STREAM_MAGIC[0])
            put(W2wProtocol.CONTROL_STREAM_MAGIC[1])
            putInt(jsonBytes.size)
        }.array()
        return synchronized(writeLock) {
            runCatching {
                output.write(prefix)
                output.write(jsonBytes)
                output.flush()
                true
            }.getOrElse {
                close()
                false
            }
        }
    }

    fun sendMediaFrame(frame: MediaFrame): Boolean {
        if (isClosed) return false
        val headerBytes = frame.header.copy(payloadLen = frame.payload.size).encode()
        return synchronized(writeLock) {
            runCatching {
                output.write(headerBytes)
                output.write(frame.payload)
                output.flush()
                true
            }.getOrElse {
                close()
                false
            }
        }
    }

    fun startLoops(
        scope: CoroutineScope,
        onControl: (ControlMessage) -> Unit,
        onMediaFrame: (MediaFrame) -> Unit,
        onRttUpdated: (Long) -> Unit,
        onDisconnected: (String) -> Unit
    ): Pair<Job, Job> {
        val readJob = scope.launch(Dispatchers.IO) {
            try {
                val magic = ByteArray(2)
                while (isActive && !isClosed) {
                    input.readFully(magic)
                    when {
                        magic[0] == W2wProtocol.MEDIA_MAGIC[0] && magic[1] == W2wProtocol.MEDIA_MAGIC[1] -> {
                            val headerBuf = ByteArray(W2wProtocol.MEDIA_HEADER_SIZE)
                            headerBuf[0] = magic[0]
                            headerBuf[1] = magic[1]
                            input.readFully(headerBuf, 2, W2wProtocol.MEDIA_HEADER_SIZE - 2)
                            val header = MediaFrameHeader.decode(headerBuf, 0)
                            val payload = ByteArray(header.payloadLen)
                            input.readFully(payload)
                            onMediaFrame(MediaFrame(header, payload))
                        }

                        magic[0] == W2wProtocol.CONTROL_STREAM_MAGIC[0] && magic[1] == W2wProtocol.CONTROL_STREAM_MAGIC[1] -> {
                            val len = input.readInt()
                            if (len <= 0 || len > W2wProtocol.MAX_CONTROL_PAYLOAD_BYTES) {
                                throw IllegalStateException("控制帧长度异常: $len")
                            }
                            val payload = ByteArray(len)
                            input.readFully(payload)
                            val json = String(payload, StandardCharsets.UTF_8)
                            val msg = ControlMessage.fromJsonString(json)
                            when (msg) {
                                is ControlMessage.Ping -> {
                                    sendControl(ControlMessage.Pong(msg.seq, msg.sentMs))
                                }

                                is ControlMessage.Pong -> {
                                    val rtt = (System.currentTimeMillis() - msg.echoedMs).coerceAtLeast(0L)
                                    lastRttMs = rtt
                                    onRttUpdated(rtt)
                                }

                                else -> onControl(msg)
                            }
                        }

                        else -> {
                            throw IllegalStateException(
                                "未知协议帧头魔数: 0x%02X 0x%02X".format(magic[0], magic[1])
                            )
                        }
                    }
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

    fun close() {
        if (closed.compareAndSet(false, true)) {
            runCatching { socket.close() }
        }
    }
}

object P2pTransport {
    /**
     * 按需启动被控端临时监听（遵循安全红线：默认不监听，用户点击开启后才打开，停止后立刻关闭）。
     */
    fun openHostListener(preferredPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT): ServerSocket {
        return runCatching {
            ServerSocket().apply {
                reuseAddress = true
                bind(InetSocketAddress(preferredPort))
            }
        }.getOrElse {
            ServerSocket(0)
        }
    }

    /**
     * 主控端按候选地址优先级直连被控端（Overlay > LAN > IPv6 > 其他），失败时返回结构化诊断三元组。
     */
    fun connectToTarget(
        candidates: List<W2wProtocol.IceCandidateInfo>,
        localProfile: LocalNetworkProfile,
        timeoutMs: Int = 4500
    ): Result<P2pSession> {
        if (candidates.isEmpty()) {
            return Result.failure(
                P2pDiagnosticException(
                    DiagnosticTriplet(
                        localNet = localProfile.summaryLabel,
                        remoteNet = "无候选地址",
                        failureReason = "对端未提供任何可达的 IP/端口候选地址。",
                        suggestedAction = "请确认被控端已点击「开启被控协助」，并重新复制最新连接码或在局域网刷新发现列表。",
                        severity = DiagnosticSeverity.ERROR
                    )
                )
            )
        }

        val sorted = candidates.sortedBy { candidatePriority(it.kind) }
        var lastError: Throwable? = null
        for (cand in sorted) {
            val socket = Socket()
            try {
                socket.tcpNoDelay = true
                socket.connect(InetSocketAddress(cand.ip, cand.port), timeoutMs)
                val kind = when (cand.kind.lowercase()) {
                    "overlay" -> ChannelKind.OVERLAY
                    "ipv6" -> ChannelKind.IPV6
                    "lan" -> ChannelKind.LAN
                    else -> if (cand.ip.contains(':')) ChannelKind.IPV6 else ChannelKind.LAN
                }
                return Result.success(P2pSession(socket, "${cand.ip}:${cand.port}", kind))
            } catch (t: Throwable) {
                lastError = t
                runCatching { socket.close() }
            }
        }

        val remoteSummary = sorted.joinToString(", ") { "${it.ip}:${it.port}(${it.kind})" }
        val suggestion = if (localProfile.isCellular && !localProfile.hasOverlay) {
            "本机当前为蜂窝移动网且无 Overlay，建议切至同一 WiFi，或双端开启 Tailscale / EasyTier 后重试。"
        } else {
            "请确认双方处于同一局域网或同一 Overlay 虚拟网，且被控端已开启协助、防火墙未拦截端口。"
        }

        return Result.failure(
            P2pDiagnosticException(
                DiagnosticTriplet(
                    localNet = localProfile.summaryLabel,
                    remoteNet = remoteSummary,
                    failureReason = "直连所有候选地址超时或被拒：${lastError?.message ?: "Connection failed"}",
                    suggestedAction = suggestion,
                    severity = DiagnosticSeverity.ERROR
                )
            )
        )
    }

    private fun candidatePriority(kind: String): Int = when (kind.lowercase()) {
        "overlay" -> 0
        "lan" -> 1
        "ipv6" -> 2
        else -> 3
    }
}

class P2pDiagnosticException(
    val diagnostic: DiagnosticTriplet
) : Exception(diagnostic.failureReason)
