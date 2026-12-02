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
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.net.ServerSocket
import java.util.concurrent.atomic.AtomicBoolean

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
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _status = MutableStateFlow(HostStatusSnapshot())
    val status: StateFlow<HostStatusSnapshot> = _status.asStateFlow()

    private val remoteInputAuthorized = AtomicBoolean(false)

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
                val clientSocket = runCatching { listener.accept() }.getOrNull() ?: break
                clientSocket.tcpNoDelay = true
                if (activeSession != null && activeSession?.isClosed == false) {
                    AppLogger.w("HostSession", "Rejected concurrent incoming socket while session active")
                    runCatching { clientSocket.close() }
                    continue
                }
                val remoteAddr = clientSocket.remoteSocketAddress?.toString()?.removePrefix("/") ?: "unknown"
                val lowerRemote = remoteAddr.lowercase()
                val kind = when {
                    lowerRemote.startsWith("100.") || lowerRemote.contains("fd7a:115c:a1e0:") -> ChannelKind.OVERLAY
                    remoteAddr.count { it == ':' } >= 2 -> ChannelKind.IPV6
                    else -> ChannelKind.LAN
                }
                AppLogger.i("HostSession", "Accepted incoming TCP connection from $remoteAddr [${kind.wireName}]")
                val session = P2pSession(clientSocket, remoteAddr, kind)
                attachIncomingSession(session)
            }
        }
        return port
    }

    private fun attachIncomingSession(session: P2pSession) {
        activeSession = session
        remoteInputAuthorized.set(false)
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
                AppLogger.i(
                    "HostSession",
                    "Incoming SAS auth request from '${message.controllerName}' (${message.controllerPlatform}) @ ${session.remoteAddress} SAS=${message.sasCode}"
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
                    val sent = session.sendControl(ControlMessage.AuthDecision(accepted = true))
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
        val sessionToReject = activeSession
        stopActiveSessionOnly(effectiveReason, closeSessionNow = false)
        if (sessionToReject != null) {
            scope.launch(Dispatchers.IO) {
                sessionToReject.sendControl(ControlMessage.AuthDecision(accepted = false, reason = effectiveReason))
                sessionToReject.close()
            }
        }
    }

    fun publishEncodedFrame(frame: MediaFrame) {
        if (!isRemoteInputAuthorized()) return
        val session = activeSession ?: return
        if (session.sendMediaFrame(frame)) {
            val current = _status.value
            _status.value = current.copy(framesSent = current.framesSent + 1L)
        }
    }

    fun stopAllSharingAndListening(reason: String? = null) {
        val effectiveReason = reason?.takeIf { it.isNotBlank() }
            ?: s(R.string.host_status_stopped_default)
        AppLogger.i("HostSession", "Stopping all sharing & listener: $effectiveReason")
        remoteInputAuthorized.set(false)
        appContext?.let { ScreenCaptureService.stopSharing(it) }
        val sessionToClose = activeSession
        activeSession = null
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
        appContext?.let { ScreenCaptureService.stopSharing(it) }
        val sessionToClose = activeSession
        activeSession = null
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
