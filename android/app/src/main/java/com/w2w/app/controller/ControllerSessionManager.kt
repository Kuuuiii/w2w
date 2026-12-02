package com.w2w.app.controller

import android.view.Surface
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
    val statusText: String = "未连接",
    val lastDiagnostic: DiagnosticTriplet? = null
)

/**
 * 主控端（Controller）会话引擎：负责直连/离线码连接、SAS 握手、视频帧硬解调度与键鼠/导航指令发送。
 */
class ControllerSessionManager(
    private val localDeviceName: String
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val renderer = VideoDecoderRenderer()

    private val _snapshot = MutableStateFlow(ControllerSessionSnapshot())
    val snapshot: StateFlow<ControllerSessionSnapshot> = _snapshot.asStateFlow()

    @Volatile
    private var activeSession: P2pSession? = null

    @Volatile
    private var sessionJobs: Pair<Job, Job>? = null

    private var frameCountWindow = 0
    private var windowStartMs = System.currentTimeMillis()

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
                statusText = "连接码解析失败",
                lastDiagnostic = DiagnosticTriplet(
                    localNet = localProfile.summaryLabel,
                    remoteNet = "离线连接码",
                    failureReason = err.message ?: "连接码格式不正确",
                    suggestedAction = "请完整复制以 w2w1: 开头的离线连接码，不要遗漏首尾字符。",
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
            statusText = "正在连接 $remoteName…"
        )

        scope.launch {
            val result = P2pTransport.connectToTarget(candidates, localProfile)
            result.onFailure { err ->
                val diag = (err as? P2pDiagnosticException)?.diagnostic ?: DiagnosticTriplet(
                    localNet = localProfile.summaryLabel,
                    remoteNet = remoteName,
                    failureReason = err.message ?: "连接失败",
                    suggestedAction = "请检查双方网络是否互通，并确认被控端已开启协助。",
                    severity = DiagnosticSeverity.ERROR
                )
                _snapshot.value = ControllerSessionSnapshot(
                    state = ControllerConnState.DISCONNECTED,
                    remoteName = remoteName,
                    remotePlatform = remotePlatform,
                    statusText = "连接失败",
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
                    statusText = "已连上 $remoteName，等待对方核对安全码 $sasCode 并点击「允许」…"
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
                                statusText = "会话已结束：$reason"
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
                        statusText = "已连接（安全码 ${_snapshot.value.sasCode}）",
                        lastDiagnostic = null
                    )
                } else {
                    val reason = message.reason ?: "被控端拒绝了本次请求"
                    disconnect("host_rejected")
                    _snapshot.value = _snapshot.value.copy(
                        state = ControllerConnState.DISCONNECTED,
                        statusText = reason,
                        lastDiagnostic = DiagnosticTriplet(
                            localNet = localProfile.summaryLabel,
                            remoteNet = _snapshot.value.remoteName,
                            failureReason = reason,
                            suggestedAction = "请与对方核对 4 位安全码后重新发起连接。",
                            severity = DiagnosticSeverity.WARNING
                        )
                    )
                }
            }

            is ControlMessage.Disconnect -> {
                disconnect("remote_disconnect")
                _snapshot.value = _snapshot.value.copy(
                    state = ControllerConnState.DISCONNECTED,
                    statusText = "被控端已结束共享（${message.reason}）"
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
                rttMs = -1L,
                fps = 0
            )
        }
    }
}
