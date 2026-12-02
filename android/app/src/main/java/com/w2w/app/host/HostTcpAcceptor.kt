package com.w2w.app.host

import com.w2w.app.log.AppLogger
import com.w2w.app.network.ChannelKind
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

/**
 * Dual-stack TCP listener & w2w framing magic pre-validator (`"WK"`, `"W2"`, `"WA"`).
 * Rejects non-w2w probes/scanners before touching any active Host session.
 */
internal class HostTcpAcceptor(
    private val scope: CoroutineScope,
    private val onValidatedSession: (P2pSession) -> Boolean
) {
    @Volatile
    private var serverSocket: ServerSocket? = null

    @Volatile
    private var acceptJob: Job? = null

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
        AppLogger.i("HostAcceptor", "Host listener started on port $port")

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

                scope.launch(Dispatchers.IO) {
                    probeAndAttach(clientSocket)
                }
            }
        }
        return port
    }

    private fun probeAndAttach(clientSocket: Socket) {
        P2pTransport.tuneLowLatencySocket(clientSocket)
        val remoteAddr = clientSocket.remoteSocketAddress?.toString()?.removePrefix("/") ?: "unknown"
        val magic = ByteArray(2)
        val isValidW2w = runCatching {
            clientSocket.soTimeout = MAGIC_PROBE_TIMEOUT_MS
            val rawIn = clientSocket.getInputStream()
            var offset = 0
            while (offset < 2) {
                val read = rawIn.read(magic, offset, 2 - offset)
                if (read <= 0) return@runCatching false
                offset += read
            }
            clientSocket.soTimeout = 0
            val isCtrl = magic[0] == W2wProtocol.CONTROL_STREAM_MAGIC[0] &&
                magic[1] == W2wProtocol.CONTROL_STREAM_MAGIC[1]
            val isMedia = magic[0] == W2wProtocol.MEDIA_MAGIC[0] &&
                magic[1] == W2wProtocol.MEDIA_MAGIC[1]
            val isAudio = magic[0] == W2wProtocol.AUDIO_FRAME_MAGIC[0] &&
                magic[1] == W2wProtocol.AUDIO_FRAME_MAGIC[1]
            isCtrl || isMedia || isAudio
        }.getOrDefault(false)

        if (!isValidW2w) {
            AppLogger.i("HostAcceptor", "Ignored non-w2w probe socket from $remoteAddr")
            runCatching { clientSocket.close() }
            return
        }

        val lowerRemote = remoteAddr.lowercase()
        val kind = when {
            lowerRemote.startsWith("100.") || lowerRemote.contains("fd7a:115c:a1e0:") -> ChannelKind.OVERLAY
            remoteAddr.count { it == ':' } >= 2 -> ChannelKind.IPV6
            else -> ChannelKind.LAN
        }
        val session = P2pSession(clientSocket, remoteAddr, kind, prefetchedMagic = magic)
        val accepted = onValidatedSession(session)
        if (!accepted) {
            AppLogger.w("HostAcceptor", "Rejected concurrent validated socket from $remoteAddr while session active")
            session.close()
        } else {
            AppLogger.i("HostAcceptor", "Accepted validated TCP connection from $remoteAddr [${kind.wireName}]")
        }
    }

    fun stop() {
        acceptJob?.cancel()
        acceptJob = null
        val listener = serverSocket
        serverSocket = null
        if (listener != null) {
            scope.launch(Dispatchers.IO) {
                runCatching { listener.close() }
            }
        }
    }

    companion object {
        private const val MAGIC_PROBE_TIMEOUT_MS = 3000
    }
}
