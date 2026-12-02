package com.w2w.app.host

import android.content.Context
import android.content.Intent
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
    IDLE,               // 默认状态：按需监听，未开启时不占用端口
    LISTENING,          // 已开启监听，等待主控端发起请求
    AWAITING_CONFIRM,   // 收到主控端请求，等待本机点击「允许」并核对 4 位校验码
    SHARING             // 已批准并正在共享屏幕 + 放行触控注入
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
    val statusMessage: String = "未开启协助（默认关闭监听，保护设备安全）"
)

/**
 * 被控端（Host）全局单实例状态机与会话安全门控。
 *
 * 行为约定：
 * 1. 默认按需开启监听；
 * 2. 任何远端连接均需经本机点击「允许」并核对 4 位 SAS 校验码；
 * 3. 无障碍触控注入仅在 remoteInputAuthorized == true（即 SHARING 状态）时放行；
 * 4. 通知栏一键停止按钮或应用内停止按钮均可立即断开推流与连接。
 */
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

    fun attachContext(context: Context) {
        appContext = context.applicationContext
    }

    fun registerMediaProjectionRequester(requester: () -> Unit) {
        onNeedMediaProjectionPermission = requester
    }

    /**
     * 供 RemoteInputAccessibilityService 实时校验：未批准时 100% 阻断任何注入指令。
     */
    fun isRemoteInputAuthorized(): Boolean =
        remoteInputAuthorized.get() && _status.value.state == HostState.SHARING

    fun startListening(preferredPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT): Int {
        if (_status.value.state != HostState.IDLE) {
            return _status.value.listenPort
        }
        val listener = P2pTransport.openHostListener(preferredPort)
        serverSocket = listener
        val port = listener.localPort
        _status.value = HostStatusSnapshot(
            state = HostState.LISTENING,
            listenPort = port,
            statusMessage = "已开启按需协助监听（端口 $port），等待主控端请求…"
        )

        acceptJob = scope.launch {
            while (isActive && !listener.isClosed) {
                val clientSocket = runCatching { listener.accept() }.getOrNull() ?: break
                clientSocket.tcpNoDelay = true
                // 同一时刻仅允许一个协助会话，避免后台静默抢占
                if (activeSession != null && activeSession?.isClosed == false) {
                    runCatching { clientSocket.close() }
                    continue
                }
                val remoteAddr = clientSocket.remoteSocketAddress?.toString()?.removePrefix("/") ?: "unknown"
                val kind = if (remoteAddr.startsWith("100.")) ChannelKind.OVERLAY else ChannelKind.LAN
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
            onMediaFrame = { /* Host 不接收远端视频流 */ },
            onRttUpdated = { rtt ->
                _status.value = _status.value.copy(rttMs = rtt)
            },
            onDisconnected = { reason ->
                if (activeSession === session) {
                    stopActiveSessionOnly("连接已断开：$reason")
                }
            }
        )
    }

    private fun handleIncomingControl(session: P2pSession, message: ControlMessage) {
        when (message) {
            is ControlMessage.AuthRequest -> {
                // 收到远端请求后，绝不自动放行，强制进入 AWAITING_CONFIRM 等待本机用户物理确认
                remoteInputAuthorized.set(false)
                val pending = PendingAuthRequest(
                    controllerName = message.controllerName,
                    controllerPlatform = message.controllerPlatform,
                    remoteAddress = session.remoteAddress,
                    sasCode = message.sasCode
                )
                _status.value = _status.value.copy(
                    state = HostState.AWAITING_CONFIRM,
                    pendingRequest = pending,
                    statusMessage = "收到来自 ${message.controllerName} 的协助请求，请核对 4 位安全码"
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
                // 基础系统返回键兜底：ESC (27) / Android Back (4)
                if (isRemoteInputAuthorized() && message.pressed && (message.keyCode == 27 || message.keyCode == 4)) {
                    RemoteInputAccessibilityService.dispatchNavAction(W2wProtocol.NavActionType.BACK)
                }
            }

            is ControlMessage.Disconnect -> {
                stopActiveSessionOnly("对方主动结束协助（${message.reason}）")
            }

            else -> Unit
        }
    }

    /**
     * 本机用户点击弹窗「允许本次协助」后调用：弹出系统 MediaProjection 授权（如尚未授权），通过后开始推流。
     */
    fun approvePendingRequest() {
        val pending = _status.value.pendingRequest ?: return
        val session = activeSession ?: return
        pendingMediaProjectionCallback = { granted ->
            if (granted && activeSession === session && !session.isClosed) {
                remoteInputAuthorized.set(true)
                _status.value = _status.value.copy(
                    state = HostState.SHARING,
                    pendingRequest = null,
                    activePeerName = pending.controllerName,
                    activePeerPlatform = pending.controllerPlatform,
                    activeSasCode = pending.sasCode,
                    framesSent = 0L,
                    statusMessage = "正在与 ${pending.controllerName} 共享屏幕（安全码 ${pending.sasCode}）"
                )
                scope.launch(Dispatchers.IO) {
                    val sent = session.sendControl(ControlMessage.AuthDecision(accepted = true))
                    if (!sent && activeSession === session) {
                        stopActiveSessionOnly("发送授权确认失败，连接已断开")
                    }
                }
            } else {
                rejectPendingRequest("本机取消了录屏授权")
            }
        }
        val requester = onNeedMediaProjectionPermission
        if (requester != null) {
            requester.invoke()
        } else {
            rejectPendingRequest("无法调起系统录屏授权界面")
        }
    }

    fun onMediaProjectionResult(context: Context, resultCode: Int, data: Intent?) {
        val callback = pendingMediaProjectionCallback
        pendingMediaProjectionCallback = null
        if (resultCode != android.app.Activity.RESULT_OK || data == null) {
            callback?.invoke(false)
            return
        }
        val peerName = _status.value.pendingRequest?.controllerName ?: "远端主控"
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

    fun rejectPendingRequest(reason: String = "被控端用户拒绝了本次连接请求") {
        remoteInputAuthorized.set(false)
        val sessionToReject = activeSession
        stopActiveSessionOnly(reason, closeSessionNow = false)
        if (sessionToReject != null) {
            scope.launch(Dispatchers.IO) {
                sessionToReject.sendControl(ControlMessage.AuthDecision(accepted = false, reason = reason))
                sessionToReject.close()
            }
        }
    }

    /**
     * 由 ScreenCaptureService 回调，将编码后的 H.264 帧写入当前会话。
     */
    fun publishEncodedFrame(frame: MediaFrame) {
        if (!isRemoteInputAuthorized()) return
        val session = activeSession ?: return
        if (session.sendMediaFrame(frame)) {
            val current = _status.value
            _status.value = current.copy(framesSent = current.framesSent + 1L)
        }
    }

    /**
     * 一键彻底停止协助（关闭共享服务、断开连接、关闭监听端口、吊销无障碍放行）。
     */
    fun stopAllSharingAndListening(reason: String = "已停止被控协助并关闭监听端口") {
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
            statusMessage = reason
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
                statusMessage = "$reason（端口 $port 仍在按需等待中）"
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
