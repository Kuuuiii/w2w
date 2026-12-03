package com.w2w.app.host

import com.w2w.app.log.AppLogger
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.DirectStreamAead
import com.w2w.app.network.P2pSession
import com.w2w.app.network.P2pTransport
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.io.IOException
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger

/**
 * Hardened dual-stack TCP listener & DirectStream `"WE"` 1-RTT AEAD handshake acceptor.
 *
 * Security invariants:
 * - 3 s unauthenticated read timeout (`soTimeout = 3000ms`) covering both magic peek & 89B WE Hello.
 * - At most 4 concurrent unauthenticated connections in flight.
 * - 3 consecutive failures from a source IP trigger a 30 s per-IP cooldown.
 * - Strict Fail-Closed by default (`allowLegacyPlaintext = false`): rejects plaintext `"WK"`/`"W2"`/`"WA"`
 *   unless explicitly opted in by user/caller for legacy v1.3.x interop.
 */
internal class HostTcpAcceptor(
    private val scope: CoroutineScope,
    private val localCapsProvider: () -> Int = { W2wProtocol.localCapabilities() },
    private val onValidatedSession: (P2pSession) -> Boolean
) {
    private data class IpFailureRecord(
        val failCount: Int,
        val cooldownUntilMs: Long
    )

    @Volatile
    var allowLegacyPlaintext: Boolean = false

    @Volatile
    private var serverSocket: ServerSocket? = null

    @Volatile
    private var acceptJob: Job? = null

    private val activeUnauthCount = AtomicInteger(0)
    private val ipFailures = ConcurrentHashMap<String, IpFailureRecord>()

    val localPort: Int
        get() = serverSocket?.takeIf { !it.isClosed }?.localPort ?: 0

    fun start(preferredPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT): Int {
        val existingPort = localPort
        if (existingPort > 0 && acceptJob?.isActive == true) {
            return existingPort
        }
        val listener = P2pTransport.openHostListener(preferredPort)
        serverSocket = listener
        val port = listener.localPort
        AppLogger.i("HostAcceptor", "Host listener started on port $port (failClosed=${!allowLegacyPlaintext})")

        acceptJob = scope.launch(Dispatchers.IO) {
            while (isActive && !listener.isClosed) {
                val clientSocket = try {
                    listener.accept()
                } catch (e: IOException) {
                    if (!isActive || listener.isClosed) break
                    AppLogger.w("HostAcceptor", "Transient accept() IOException: ${e.message}")
                    delay(150L)
                    continue
                } catch (t: Throwable) {
                    if (!isActive || listener.isClosed) break
                    AppLogger.w("HostAcceptor", "Transient accept() error: ${t.message}")
                    delay(150L)
                    continue
                }

                val ipKey = extractIpKey(clientSocket)
                if (isIpCoolingDown(ipKey)) {
                    AppLogger.w("HostAcceptor", "Dropped connection from $ipKey during 30s failure cooldown")
                    runCatching { clientSocket.close() }
                    continue
                }

                if (activeUnauthCount.incrementAndGet() > MAX_CONCURRENT_UNAUTH) {
                    activeUnauthCount.decrementAndGet()
                    AppLogger.w("HostAcceptor", "Rejected connection from $ipKey: >$MAX_CONCURRENT_UNAUTH concurrent unauth sockets")
                    runCatching { clientSocket.close() }
                    continue
                }

                scope.launch(Dispatchers.IO) {
                    try {
                        probeAndAttach(clientSocket, ipKey)
                    } finally {
                        activeUnauthCount.decrementAndGet()
                    }
                }
            }
        }
        return port
    }

    /**
     * Role-preserving USB-C reverse-dial helper: Host dials outbound to a Controller's temporary port
     * while strictly executing `isHost = true` `"WE"` AEAD handshake and requiring local Host SAS confirmation.
     */
    fun connectReverseDial(targetHost: String, targetPort: Int): Boolean {
        val res = P2pTransport.dialReverseAsHost(
            targetHost = targetHost,
            targetPort = targetPort,
            localCaps = localCapsProvider()
        )
        val session = res.getOrElse { err ->
            AppLogger.w("HostAcceptor", "USB reverse-dial to $targetHost:$targetPort failed: ${err.message}")
            return false
        }
        val accepted = onValidatedSession(session)
        if (!accepted) {
            AppLogger.w("HostAcceptor", "Rejected reverse-dial session to $targetHost:$targetPort while another session is active")
            session.close()
        }
        return accepted
    }

    private fun probeAndAttach(clientSocket: Socket, ipKey: String) {
        P2pTransport.tuneLowLatencySocket(clientSocket)
        val remoteAddr = clientSocket.remoteSocketAddress?.toString()?.removePrefix("/") ?: "unknown"
        val magic = ByteArray(2)
        val readMagicOk = runCatching {
            clientSocket.soTimeout = MAGIC_PROBE_TIMEOUT_MS
            val rawIn = clientSocket.getInputStream()
            var offset = 0
            while (offset < 2) {
                val read = rawIn.read(magic, offset, 2 - offset)
                if (read <= 0) return@runCatching false
                offset += read
            }
            true
        }.getOrDefault(false)

        if (!readMagicOk) {
            recordIpFailure(ipKey)
            AppLogger.i("HostAcceptor", "Ignored timed-out/empty probe socket from $remoteAddr")
            runCatching { clientSocket.close() }
            return
        }

        val kind = classifyRemoteChannel(remoteAddr)

        // Preferred v1.4.0 encrypted DirectStream ("WE") 1-RTT AEAD handshake
        if (magic[0] == DirectStreamAead.MAGIC_0 && magic[1] == DirectStreamAead.MAGIC_1) {
            val hsResult = runCatching {
                clientSocket.soTimeout = MAGIC_PROBE_TIMEOUT_MS
                DirectStreamAead.performHandshake(
                    input = clientSocket.getInputStream(),
                    output = clientSocket.getOutputStream(),
                    isHost = true,
                    localCaps = localCapsProvider(),
                    prefetchedPrefix = magic
                )
            }.onFailure { err ->
                recordIpFailure(ipKey)
                AppLogger.w("HostAcceptor", "WE AEAD handshake failed from $remoteAddr: ${err.message}")
                runCatching { clientSocket.close() }
            }.getOrNull() ?: return

            runCatching { clientSocket.soTimeout = 0 }
            clearIpFailures(ipKey)
            val session = P2pSession(
                socket = clientSocket,
                remoteAddress = remoteAddr,
                channelKind = kind,
                aeadChannel = hsResult.channel,
                transportSasCode = hsResult.sas4,
                negotiatedTransportCaps = hsResult.negotiatedCaps
            )
            val accepted = onValidatedSession(session)
            if (!accepted) {
                AppLogger.w("HostAcceptor", "Rejected concurrent WE session from $remoteAddr while session active")
                session.close()
            } else {
                AppLogger.i(
                    "HostAcceptor",
                    "Accepted WE AEAD TCP connection from $remoteAddr [${kind.wireName}] SAS=${hsResult.sas4}"
                )
            }
            return
        }

        val isLegacyPlain =
            (magic[0] == W2wProtocol.CONTROL_STREAM_MAGIC[0] && magic[1] == W2wProtocol.CONTROL_STREAM_MAGIC[1]) ||
                (magic[0] == W2wProtocol.MEDIA_MAGIC[0] && magic[1] == W2wProtocol.MEDIA_MAGIC[1]) ||
                (magic[0] == W2wProtocol.AUDIO_FRAME_MAGIC[0] && magic[1] == W2wProtocol.AUDIO_FRAME_MAGIC[1])

        if (!isLegacyPlain) {
            recordIpFailure(ipKey)
            AppLogger.i("HostAcceptor", "Ignored non-w2w probe socket from $remoteAddr")
            runCatching { clientSocket.close() }
            return
        }

        if (!allowLegacyPlaintext) {
            recordIpFailure(ipKey)
            AppLogger.w(
                "HostAcceptor",
                "Fail-Closed: rejected legacy plaintext connection from $remoteAddr (allowLegacyPlaintext=false)"
            )
            runCatching { clientSocket.close() }
            return
        }

        runCatching { clientSocket.soTimeout = 0 }
        clearIpFailures(ipKey)
        val session = P2pSession(clientSocket, remoteAddr, kind, prefetchedMagic = magic)
        val accepted = onValidatedSession(session)
        if (!accepted) {
            AppLogger.w("HostAcceptor", "Rejected concurrent legacy socket from $remoteAddr while session active")
            session.close()
        } else {
            AppLogger.w("HostAcceptor", "Accepted LEGACY UNENCRYPTED TCP connection from $remoteAddr [${kind.wireName}]")
        }
    }

    private fun classifyRemoteChannel(remoteAddr: String): ChannelKind {
        val lowerRemote = remoteAddr.lowercase()
        return when {
            lowerRemote.startsWith("100.") || lowerRemote.contains("fd7a:115c:a1e0:") -> ChannelKind.OVERLAY
            remoteAddr.count { it == ':' } >= 2 -> ChannelKind.IPV6
            else -> ChannelKind.LAN
        }
    }

    private fun extractIpKey(socket: Socket): String =
        runCatching { socket.inetAddress?.hostAddress?.substringBefore('%') ?: "unknown" }
            .getOrDefault("unknown")

    private fun isIpCoolingDown(ipKey: String, nowMs: Long = System.currentTimeMillis()): Boolean {
        val rec = ipFailures[ipKey] ?: return false
        if (rec.cooldownUntilMs > nowMs) return true
        if (rec.cooldownUntilMs > 0L) {
            ipFailures.remove(ipKey, rec)
        }
        return false
    }

    private fun recordIpFailure(ipKey: String, nowMs: Long = System.currentTimeMillis()) {
        ipFailures.compute(ipKey) { _, prev ->
            val nextCount = (prev?.failCount ?: 0) + 1
            if (nextCount >= FAIL_COOLDOWN_THRESHOLD) {
                IpFailureRecord(failCount = 0, cooldownUntilMs = nowMs + FAIL_COOLDOWN_MS)
            } else {
                IpFailureRecord(failCount = nextCount, cooldownUntilMs = 0L)
            }
        }
    }

    private fun clearIpFailures(ipKey: String) {
        ipFailures.remove(ipKey)
    }

    fun stop() {
        acceptJob?.cancel()
        acceptJob = null
        val listener = serverSocket
        serverSocket = null
        ipFailures.clear()
        if (listener != null) {
            scope.launch(Dispatchers.IO) {
                runCatching { listener.close() }
            }
        }
    }

    companion object {
        const val MAGIC_PROBE_TIMEOUT_MS = 3000
        const val MAX_CONCURRENT_UNAUTH = 4
        const val FAIL_COOLDOWN_THRESHOLD = 3
        const val FAIL_COOLDOWN_MS = 30_000L
    }
}
