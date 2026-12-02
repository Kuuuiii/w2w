package com.w2w.app.host

import android.content.Context
import android.content.Intent
import androidx.annotation.StringRes
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.P2pSession
import com.w2w.app.network.P2pTransport
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.protocol.W2wProtocol.ControlMessage
import com.w2w.app.protocol.W2wProtocol.MediaFrame
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.io.IOException
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

data class PendingAuthRequest(
    val controllerName: String,
    val controllerPlatform: String,
    val remoteAddress: String,
    val sasCode: String
)

enum class HostState {
    IDLE,
    LISTENING,
    AWAITING_CONFIRM,
    SHARING
}

data class HostStatusSnapshot(
    val state: HostState = HostState.IDLE,
    val listenPort: Int = 0,
    val pendingRequest: PendingAuthRequest? = null,
    val activePeerName: String? = null,
    val activePeerPlatform: String? = null,
    val activeSasCode: String? = null,
    val rttMs: Long = -1L,
    val framesSent: Long = 0L,
    val statusMessage: String = ""
)

object HostSessionController {
    private const val MAGIC_PROBE_TIMEOUT_MS = 3000
    private const val FRAMES_SENT_UI_INTERVAL_MS = 500L

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val sessionAttachLock = Any()

    private val _status = MutableStateFlow(HostStatusSnapshot())
    val status: StateFlow<HostStatusSnapshot> = _status.asStateFlow()

    private val remoteInputAuthorized = AtomicBoolean(false)
    private val framesSentCounter = AtomicLong(0L)
    private val lastFramesUiUpdateMs = AtomicLong(0L)

    @Volatile
    private var negotiatedCaps: Int = 0

    @Volatile
    private var serverSocket: ServerSocket? = null

    @Volatile
    private var acceptJob: Job? = null

    @Volatile
    private var activeSession: P2pSession? = null

    @Volatile
    private var sessionJobs: Pair<Job, Job>? = null

    @Volatile
    private var pendingMediaProjectionCallback: ((Boolean) -> Unit)? = null

    @Volatile
    private var onNeedMediaProjectionPermission: (() -> Unit)? = null

    @Volatile
    private var appContext: Context? = null

    private fun s(@StringRes resId: Int, vararg args: Any): String =
        LocaleHelper.getString(appContext, resId, *args)

    fun attachContext(context: Context) {
        appContext = context.applicationContext
        refreshLocalizedStatus()
    }

    fun refreshLocalizedStatus() {
        val current = _status.value
        val msg = when (current.state) {
            HostState.IDLE -> s(R.string.host_status_idle)
            HostState.LISTENING -> s(R.string.host_status_listening, current.listenPort)
            HostState.AWAITING_CONFIRM -> s(
                R.string.host_status_incoming,
                current.pendingRequest?.controllerName ?: s(R.string.host_remote_controller_fallback)
            )
            HostState.SHARING -> s(
                R.string.host_status_sharing,
                current.activePeerName ?: s(R.string.host_remote_controller_fallback),
                current.activeSasCode ?: "----"
            )
        }
        if (msg.isNotBlank()) {
            _status.value = current.copy(statusMessage = msg)
        }
    }

    fun registerMediaProjectionRequester(requester: () -> Unit) {
        onNeedMediaProjectionPermission = requester
    }

    fun isRemoteInputAuthorized(): Boolean =
        remoteInputAuthorized.get() && _status.value.state == HostState.SHARING

    fun startListening(preferredPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT): Int {
        if (_status.value.state != HostState.IDLE) {
            return _status.value.listenPort
        }
        val listener = P2pTransport.openHostListener(preferredPort)
        serverSocket = listener
        val port = listener.localPort
        AppLogger.i("HostSession", "Host listener started on port $port")
        _status.value = HostStatusSnapshot(
            state = HostState.LISTENING,
            listenPort = port,
            statusMessage = s(R.string.host_status_listening, port)
        )

        acceptJob = scope.launch {
            while (isActive && !listener.isClosed) {
                val clientSocket = try {
                    listener.accept()
                } catch (e: IOException) {
                    if (!isActive || listener.isClosed) break
                    AppLogger.w("HostSession", "Transient accept() IOException: ${e.message}")
                    delay(150L)
                    continue
                } catch (t: Throwable) {
                    if (!isActive || listener.isClosed) break
                    AppLogger.w("HostSession", "Transient accept() error: ${t.message}")
                    delay(150L)
                    continue
                }

                // Pre-validate w2w magic ("WK" or "W2") before checking/touching activeSession
                // so desktop Auto WebRTC / port probes never poison or race an active session.
                scope.launch {
                    probeAndAttachIncomingSocket(clientSocket)
                }
            }
        }
        return port
    }

    private fun probeAndAttachIncomingSocket(clientSocket: Socket) {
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
            isCtrl || isMedia
        }.getOrDefault(false)

        if (!isValidW2w) {
            AppLogger.i("HostSession", "Ignored non-w2w probe socket from $remoteAddr")
            runCatching { clientSocket.close() }
            return
        }

        val attached = synchronized(sessionAttachLock) {
            val existing = activeSession
            if (existing != null && !existing.isClosed) {
                false
            } else {
                val lowerRemote = remoteAddr.lowercase()
                val kind = when {
                    lowerRemote.startsWith("100.") || lowerRemote.contains("fd7a:115c:a1e0:") -> ChannelKind.OVERLAY
                    remoteAddr.count { it == ':' } >= 2 -> ChannelKind.IPV6
                    else -> ChannelKind.LAN
                }
                AppLogger.i("HostSession", "Accepted validated TCP connection from $remoteAddr [${kind.wireName}]")
                val session = P2pSession(clientSocket, remoteAddr, kind, prefetchedMagic = magic)
                attachIncomingSessionLocked(session)
                true
            }
        }

        if (!attached) {
            AppLogger.w("HostSession", "Rejected concurrent validated socket from $remoteAddr while session active")
            runCatching { clientSocket.close() }
        }
    }

    private fun attachIncomingSessionLocked(session: P2pSession) {
        activeSession = session
        remoteInputAuthorized.set(false)
        negotiatedCaps = 0
        framesSentCounter.set(0L)
        lastFramesUiUpdateMs.set(0L)
        sessionJobs = session.startLoops(
            scope = scope,
            onControl = { msg -> handleIncomingControl(session, msg) },
            onMediaFrame = { /* Host does not receive remote video frames */ },
            onRttUpdated = { rtt ->
                _status.value = _status.value.copy(rttMs = rtt)
            },
            onDisconnected = { reason ->
                if (activeSession === session) {
                    AppLogger.i("HostSession", "Incoming session disconnected: $reason")
                    stopActiveSessionOnly(s(R.string.host_status_disconnected, reason))
                }
            }
        )
    }

    private fun handleIncomingControl(session: P2pSession, message: ControlMessage) {
        when (message) {
            is ControlMessage.AuthRequest -> {
                remoteInputAuthorized.set(false)
                RemoteInputAccessibilityService.cancelActiveGesture()
                negotiatedCaps = message.caps and W2wProtocol.LOCAL_CAPABILITIES

                // Immediately send Ping(seq=0) so desktop liveness probe succeeds in 1-3ms
                scope.launch(Dispatchers.IO) {
                    session.sendControl(ControlMessage.Ping(seq = 0L, sentMs = System.currentTimeMillis()))
                }

                AppLogger.i(
                    "HostSession",
                    "Incoming SAS auth request from '${message.controllerName}' (${message.controllerPlatform}) @ ${session.remoteAddress} SAS=${message.sasCode} caps=${message.caps} (negotiated=$negotiatedCaps)"
                )
                val pending = PendingAuthRequest(
                    controllerName = message.controllerName,
                    controllerPlatform = message.controllerPlatform,
                    remoteAddress = session.remoteAddress,
                    sasCode = message.sasCode
                )
                _status.value = _status.value.copy(
                    state = HostState.AWAITING_CONFIRM,
                    pendingRequest = pending,
                    statusMessage = s(R.string.host_status_incoming, message.controllerName)
                )
            }

            is ControlMessage.PointerEvent -> {
                if (isRemoteInputAuthorized()) {
                    RemoteInputAccessibilityService.dispatchPointerEvent(message)
                }
            }

            is ControlMessage.AndroidNavAction -> {
                if (isRemoteInputAuthorized()) {
                    RemoteInputAccessibilityService.dispatchNavAction(message.action)
                }
            }

            is ControlMessage.KeyEvent -> {
                if (isRemoteInputAuthorized() && message.pressed && (message.keyCode == 27 || message.keyCode == 4)) {
                    RemoteInputAccessibilityService.dispatchNavAction(W2wProtocol.NavActionType.BACK)
                }
            }

            is ControlMessage.RequestKeyframe -> {
                if (isRemoteInputAuthorized()) {
                    ScreenCaptureService.requestKeyFrameNow(appContext)
                }
            }

            is ControlMessage.Disconnect -> {
                stopActiveSessionOnly(s(R.string.host_status_peer_ended, message.reason))
            }

            else -> Unit
        }
    }

    fun approvePendingRequest() {
        val pending = _status.value.pendingRequest ?: return
        val session = activeSession ?: return
        AppLogger.i("HostSession", "User tapped Allow for '${pending.controllerName}' SAS=${pending.sasCode}; requesting MediaProjection")
        pendingMediaProjectionCallback = { granted ->
            if (granted && activeSession === session && !session.isClosed) {
                remoteInputAuthorized.set(true)
                framesSentCounter.set(0L)
                lastFramesUiUpdateMs.set(0L)
                AppLogger.i("HostSession", "MediaProjection granted; session SHARING with '${pending.controllerName}' SAS=${pending.sasCode}")
                _status.value = _status.value.copy(
                    state = HostState.SHARING,
                    pendingRequest = null,
                    activePeerName = pending.controllerName,
                    activePeerPlatform = pending.controllerPlatform,
                    activeSasCode = pending.sasCode,
                    framesSent = 0L,
                    statusMessage = s(R.string.host_status_sharing, pending.controllerName, pending.sasCode)
                )
                scope.launch(Dispatchers.IO) {
                    val sent = session.sendControl(
                        ControlMessage.AuthDecision(
                            accepted = true,
                            caps = W2wProtocol.LOCAL_CAPABILITIES
                        )
                    )
                    if (!sent && activeSession === session) {
                        AppLogger.e("HostSession", "Failed to send AuthDecision(accepted=true)")
                        stopActiveSessionOnly(s(R.string.host_status_auth_send_failed))
                    }
                }
            } else {
                AppLogger.w("HostSession", "MediaProjection denied or session closed before approval completed")
                rejectPendingRequest(s(R.string.host_status_projection_cancelled))
            }
        }
        val requester = onNeedMediaProjectionPermission
        if (requester != null) {
            requester.invoke()
        } else {
            AppLogger.e("HostSession", "MediaProjection requester callback is not registered")
            rejectPendingRequest(s(R.string.host_status_projection_unavailable))
        }
    }

    fun onMediaProjectionResult(context: Context, resultCode: Int, data: Intent?) {
        val callback = pendingMediaProjectionCallback
        pendingMediaProjectionCallback = null
        if (resultCode != android.app.Activity.RESULT_OK || data == null) {
            callback?.invoke(false)
            return
        }
        val peerName = _status.value.pendingRequest?.controllerName
            ?: s(R.string.host_remote_controller_fallback)
        val sasCode = _status.value.pendingRequest?.sasCode ?: "----"
        callback?.invoke(true)
        ScreenCaptureService.startSharing(
            context = context,
            resultCode = resultCode,
            projectionData = data,
            peerName = peerName,
            sasCode = sasCode
        )
    }

    fun rejectPendingRequest(reason: String? = null) {
        val effectiveReason = reason?.takeIf { it.isNotBlank() }
            ?: s(R.string.host_status_rejected_default)
        AppLogger.w("HostSession", "Rejecting pending request: $effectiveReason")
        remoteInputAuthorized.set(false)
        RemoteInputAccessibilityService.cancelActiveGesture()
        val sessionToReject = activeSession
        stopActiveSessionOnly(effectiveReason, closeSessionNow = false)
        if (sessionToReject != null) {
            scope.launch(Dispatchers.IO) {
                sessionToReject.sendControl(
                    ControlMessage.AuthDecision(
                        accepted = false,
                        reason = effectiveReason,
                        caps = W2wProtocol.LOCAL_CAPABILITIES
                    )
                )
                sessionToReject.close()
            }
        }
    }

    fun sendDisplayInfo(width: Int, height: Int, rotationDeg: Int) {
        if (!isRemoteInputAuthorized()) return
        if ((negotiatedCaps and W2wProtocol.CAP_DISPLAY_INFO) == 0) return
        val session = activeSession ?: return
        scope.launch(Dispatchers.IO) {
            session.sendControl(
                ControlMessage.DisplayInfo(
                    width = width,
                    height = height,
                    rotationDeg = rotationDeg
                )
            )
        }
    }

    fun publishEncodedFrame(frame: MediaFrame): Boolean {
        if (!isRemoteInputAuthorized()) return false
        val session = activeSession ?: return false
        val sent = session.sendMediaFrame(frame)
        if (sent) {
            val count = framesSentCounter.incrementAndGet()
            val now = System.currentTimeMillis()
            val prev = lastFramesUiUpdateMs.get()
            if (now - prev >= FRAMES_SENT_UI_INTERVAL_MS && lastFramesUiUpdateMs.compareAndSet(prev, now)) {
                val current = _status.value
                if (current.state == HostState.SHARING) {
                    _status.value = current.copy(framesSent = count)
                }
            }
        }
        return sent
    }

    fun stopAllSharingAndListening(reason: String? = null) {
        val effectiveReason = reason?.takeIf { it.isNotBlank() }
            ?: s(R.string.host_status_stopped_default)
        AppLogger.i("HostSession", "Stopping all sharing & listener: $effectiveReason")
        remoteInputAuthorized.set(false)
        RemoteInputAccessibilityService.cancelActiveGesture()
        negotiatedCaps = 0
        appContext?.let { ScreenCaptureService.stopSharing(it) }
        val sessionToClose = synchronized(sessionAttachLock) {
            val s = activeSession
            activeSession = null
            s
        }
        sessionJobs?.first?.cancel()
        sessionJobs?.second?.cancel()
        sessionJobs = null
        acceptJob?.cancel()
        acceptJob = null
        val listenerToClose = serverSocket
        serverSocket = null
        _status.value = HostStatusSnapshot(
            state = HostState.IDLE,
            listenPort = 0,
            statusMessage = effectiveReason
        )
        scope.launch(Dispatchers.IO) {
            sessionToClose?.sendControl(ControlMessage.Disconnect("host_stopped"))
            sessionToClose?.close()
            runCatching { listenerToClose?.close() }
        }
    }

    private fun stopActiveSessionOnly(reason: String, closeSessionNow: Boolean = true) {
        remoteInputAuthorized.set(false)
        RemoteInputAccessibilityService.cancelActiveGesture()
        negotiatedCaps = 0
        appContext?.let { ScreenCaptureService.stopSharing(it) }
        val sessionToClose = synchronized(sessionAttachLock) {
            val s = activeSession
            activeSession = null
            s
        }
        sessionJobs?.first?.cancel()
        sessionJobs?.second?.cancel()
        sessionJobs = null
        if (closeSessionNow && sessionToClose != null) {
            scope.launch(Dispatchers.IO) {
                sessionToClose.close()
            }
        }
        val port = serverSocket?.takeIf { !it.isClosed }?.localPort ?: 0
        if (port > 0) {
            _status.value = HostStatusSnapshot(
                state = HostState.LISTENING,
                listenPort = port,
                statusMessage = s(R.string.host_status_still_listening, reason, port)
            )
        } else {
            _status.value = HostStatusSnapshot(
                state = HostState.IDLE,
                listenPort = 0,
                statusMessage = reason
            )
        }
    }
}
