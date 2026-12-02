package com.w2w.app.controller

import android.content.Context
import android.view.Surface
import androidx.annotation.StringRes
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.P2pDiagnosticException
import com.w2w.app.network.P2pSession
import com.w2w.app.network.P2pTransport
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.protocol.W2wProtocol.ControlMessage
import com.w2w.app.protocol.W2wProtocol.DiagnosticSeverity
import com.w2w.app.protocol.W2wProtocol.DiagnosticTriplet
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

enum class ControllerConnState {
    DISCONNECTED,
    CONNECTING,
    AWAITING_HOST_APPROVAL,
    CONNECTED
}

data class ControllerSessionSnapshot(
    val state: ControllerConnState = ControllerConnState.DISCONNECTED,
    val remoteName: String = "",
    val remotePlatform: String = "",
    val remoteAddress: String = "",
    val channelKind: ChannelKind = ChannelKind.UNKNOWN,
    val sasCode: String = "",
    val rttMs: Long = -1L,
    val fps: Int = 0,
    val videoWidth: Int = 0,
    val videoHeight: Int = 0,
    val statusText: String = "",
    val lastDiagnostic: DiagnosticTriplet? = null
)

class ControllerSessionManager(
    private val appContext: Context,
    private val localDeviceName: String
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val renderer = VideoDecoderRenderer()

    private val _snapshot = MutableStateFlow(
        ControllerSessionSnapshot(
            statusText = LocaleHelper.getString(appContext, R.string.ctrl_status_disconnected)
        )
    )
    val snapshot: StateFlow<ControllerSessionSnapshot> = _snapshot.asStateFlow()

    @Volatile
    private var activeSession: P2pSession? = null

    @Volatile
    private var sessionJobs: Pair<Job, Job>? = null

    private var frameCountWindow = 0
    private var windowStartMs = System.currentTimeMillis()

    private fun s(@StringRes resId: Int, vararg args: Any): String =
        LocaleHelper.getString(appContext, resId, *args)

    fun refreshLocalizedStatus() {
        val current = _snapshot.value
        val msg = when (current.state) {
            ControllerConnState.DISCONNECTED -> s(R.string.ctrl_status_disconnected)
            ControllerConnState.CONNECTING -> s(R.string.ctrl_status_connecting, current.remoteName)
            ControllerConnState.AWAITING_HOST_APPROVAL -> s(
                R.string.ctrl_status_awaiting,
                current.remoteName,
                current.sasCode
            )
            ControllerConnState.CONNECTED -> s(R.string.ctrl_status_connected, current.sasCode)
        }
        _snapshot.value = current.copy(statusText = msg)
    }

    fun attachSurface(surface: Surface?) {
        renderer.attachSurface(surface)
    }

    fun connectToPeer(peer: DiscoveredPeer, localProfile: LocalNetworkProfile) {
        val candidates = buildList {
            peer.overlayIps.forEach { ip ->
                add(W2wProtocol.IceCandidateInfo(ip = ip, port = peer.signalPort, kind = "overlay"))
            }
            add(
                W2wProtocol.IceCandidateInfo(
                    ip = peer.primaryIp,
                    port = peer.signalPort,
                    kind = peer.channelKind.wireName
                )
            )
        }
        val sas = W2wProtocol.deriveSas4(localDeviceName, peer.deviceId, System.currentTimeMillis().toString())
        connectInternal(
            remoteName = peer.deviceName,
            remotePlatform = peer.platform,
            candidates = candidates,
            sasCode = sas,
            localProfile = localProfile
        )
    }

    fun connectWithOfflineCode(code: String, localProfile: LocalNetworkProfile) {
        val signal = runCatching { W2wProtocol.decodeOfflineCode(code) }.getOrElse { err ->
            _snapshot.value = ControllerSessionSnapshot(
                state = ControllerConnState.DISCONNECTED,
                statusText = s(R.string.ctrl_status_code_parse_failed),
                lastDiagnostic = DiagnosticTriplet(
                    localNet = localProfile.summaryLabel,
                    remoteNet = s(R.string.ctrl_diag_remote_offline),
                    failureReason = err.message ?: s(R.string.ctrl_diag_code_invalid),
                    suggestedAction = s(R.string.ctrl_diag_code_action),
                    severity = DiagnosticSeverity.ERROR
                )
            )
            return
        }
        val sas = W2wProtocol.deriveSas4(signal.sessionId, signal.sasNonce)
        connectInternal(
            remoteName = signal.deviceName,
            remotePlatform = signal.platform,
            candidates = signal.sdpMin.candidates,
            sasCode = sas,
            localProfile = localProfile
        )
    }

    private fun connectInternal(
        remoteName: String,
        remotePlatform: String,
        candidates: List<W2wProtocol.IceCandidateInfo>,
        sasCode: String,
        localProfile: LocalNetworkProfile
    ) {
        disconnect("reconnect")
        _snapshot.value = ControllerSessionSnapshot(
            state = ControllerConnState.CONNECTING,
            remoteName = remoteName,
            remotePlatform = remotePlatform,
            sasCode = sasCode,
            statusText = s(R.string.ctrl_status_connecting, remoteName)
        )

        scope.launch {
            val result = P2pTransport.connectToTarget(candidates, localProfile, context = appContext)
            result.onFailure { err ->
                val diag = (err as? P2pDiagnosticException)?.diagnostic ?: DiagnosticTriplet(
                    localNet = localProfile.summaryLabel,
                    remoteNet = remoteName,
                    failureReason = err.message ?: s(R.string.ctrl_status_connect_failed),
                    suggestedAction = s(R.string.ctrl_diag_connect_action),
                    severity = DiagnosticSeverity.ERROR
                )
                _snapshot.value = ControllerSessionSnapshot(
                    state = ControllerConnState.DISCONNECTED,
                    remoteName = remoteName,
                    remotePlatform = remotePlatform,
                    statusText = s(R.string.ctrl_status_connect_failed),
                    lastDiagnostic = diag
                )
            }.onSuccess { session ->
                activeSession = session
                _snapshot.value = ControllerSessionSnapshot(
                    state = ControllerConnState.AWAITING_HOST_APPROVAL,
                    remoteName = remoteName,
                    remotePlatform = remotePlatform,
                    remoteAddress = session.remoteAddress,
                    channelKind = session.channelKind,
                    sasCode = sasCode,
                    statusText = s(R.string.ctrl_status_awaiting, remoteName, sasCode)
                )

                sessionJobs = session.startLoops(
                    scope = scope,
                    onControl = { msg -> handleHostControl(msg, localProfile) },
                    onMediaFrame = { frame ->
                        renderer.renderFrame(frame)
                        updateFpsAndResolution(frame.header.width, frame.header.height)
                    },
                    onRttUpdated = { rtt ->
                        _snapshot.value = _snapshot.value.copy(rttMs = rtt)
                    },
                    onDisconnected = { reason ->
                        if (activeSession === session) {
                            _snapshot.value = _snapshot.value.copy(
                                state = ControllerConnState.DISCONNECTED,
                                statusText = s(R.string.ctrl_status_session_ended, reason)
                            )
                            activeSession = null
                        }
                    }
                )

                session.sendControl(
                    ControlMessage.AuthRequest(
                        controllerName = localDeviceName,
                        controllerPlatform = W2wProtocol.PLATFORM_ANDROID,
                        sasCode = sasCode
                    )
                )
            }
        }
    }

    private fun handleHostControl(message: ControlMessage, localProfile: LocalNetworkProfile) {
        when (message) {
            is ControlMessage.AuthDecision -> {
                if (message.accepted) {
                    _snapshot.value = _snapshot.value.copy(
                        state = ControllerConnState.CONNECTED,
                        statusText = s(R.string.ctrl_status_connected, _snapshot.value.sasCode),
                        lastDiagnostic = null
                    )
                } else {
                    val reason = message.reason ?: s(R.string.ctrl_status_rejected_default)
                    disconnect("host_rejected")
                    _snapshot.value = _snapshot.value.copy(
                        state = ControllerConnState.DISCONNECTED,
                        statusText = reason,
                        lastDiagnostic = DiagnosticTriplet(
                            localNet = localProfile.summaryLabel,
                            remoteNet = _snapshot.value.remoteName,
                            failureReason = reason,
                            suggestedAction = s(R.string.ctrl_diag_rejected_action),
                            severity = DiagnosticSeverity.WARNING
                        )
                    )
                }
            }

            is ControlMessage.Disconnect -> {
                disconnect("remote_disconnect")
                _snapshot.value = _snapshot.value.copy(
                    state = ControllerConnState.DISCONNECTED,
                    statusText = s(R.string.ctrl_status_host_ended, message.reason)
                )
            }

            else -> Unit
        }
    }

    private fun updateFpsAndResolution(width: Int, height: Int) {
        frameCountWindow++
        val now = System.currentTimeMillis()
        if (now - windowStartMs >= 1000L) {
            val fps = frameCountWindow
            frameCountWindow = 0
            windowStartMs = now
            _snapshot.value = _snapshot.value.copy(
                fps = fps,
                videoWidth = width,
                videoHeight = height
            )
        } else if (_snapshot.value.videoWidth != width || _snapshot.value.videoHeight != height) {
            _snapshot.value = _snapshot.value.copy(videoWidth = width, videoHeight = height)
        }
    }

    fun sendPointer(
        action: W2wProtocol.PointerAction,
        xNorm: Float,
        yNorm: Float,
        button: Int = W2wProtocol.BUTTON_LEFT,
        deltaY: Float = 0f
    ) {
        val session = activeSession ?: return
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return
        scope.launch {
            session.sendControl(
                ControlMessage.PointerEvent(
                    action = action,
                    xNorm = xNorm.coerceIn(0f, 1f),
                    yNorm = yNorm.coerceIn(0f, 1f),
                    button = button,
                    deltaY = deltaY
                )
            )
        }
    }

    fun sendKey(keyCode: Int, pressed: Boolean, modifiers: Int = 0) {
        val session = activeSession ?: return
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return
        scope.launch {
            session.sendControl(ControlMessage.KeyEvent(keyCode, pressed, modifiers))
        }
    }

    fun sendKeyTap(keyCode: Int, modifiers: Int = 0) {
        val session = activeSession ?: return
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return
        scope.launch {
            session.sendControl(ControlMessage.KeyEvent(keyCode, true, modifiers))
            session.sendControl(ControlMessage.KeyEvent(keyCode, false, modifiers))
        }
    }

    fun sendAndroidNav(action: W2wProtocol.NavActionType) {
        val session = activeSession ?: return
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return
        scope.launch {
            session.sendControl(ControlMessage.AndroidNavAction(action))
        }
    }

    fun disconnect(reason: String = "controller_disconnected") {
        val session = activeSession
        activeSession = null
        sessionJobs?.first?.cancel()
        sessionJobs?.second?.cancel()
        sessionJobs = null
        if (session != null) {
            scope.launch {
                session.sendControl(ControlMessage.Disconnect(reason))
                session.close()
            }
        }
        renderer.release()
        if (reason != "reconnect") {
            _snapshot.value = _snapshot.value.copy(
                state = ControllerConnState.DISCONNECTED,
                statusText = s(R.string.ctrl_status_disconnected),
                rttMs = -1L,
                fps = 0
            )
        }
    }
}
