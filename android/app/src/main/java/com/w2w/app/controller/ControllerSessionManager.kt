package com.w2w.app.controller

import android.content.Context
import android.os.SystemClock
import android.view.Surface
import androidx.annotation.StringRes
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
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
import com.w2w.app.ui.DisplayMode
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.util.concurrent.atomic.AtomicLong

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
    val effectiveCaps: Int = 0,
    val displayInfo: ControlMessage.DisplayInfo? = null,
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

    @Volatile
    private var currentSurface: Surface? = null

    @Volatile
    private var effectiveCaps: Int = 0

    // Single-consumer ordered control event queue: coalesces consecutive PointerEvent(MOVE)
    // while strictly preserving order of DOWN / UP / SCROLL / KeyEvent / AndroidNavAction.
    private val controlQueueLock = Any()
    private val controlQueue = ArrayDeque<ControlMessage>(64)
    private val controlQueueSignal = Channel<Unit>(Channel.CONFLATED)
    private var controlSenderJob: Job? = null

    private val lastKeyframeReqMs = AtomicLong(0L)
    private var frameCountWindow = 0
    private var windowStartMs = System.currentTimeMillis()

    init {
        renderer.onVideoSizeChanged = { width, height ->
            val current = _snapshot.value
            if (width > 0 && height > 0 && (current.videoWidth != width || current.videoHeight != height)) {
                _snapshot.value = current.copy(videoWidth = width, videoHeight = height)
            }
        }
        renderer.onKeyframeNeeded = {
            requestKeyframeIfNegotiated()
        }
        startControlSenderLoop()
    }

    private fun startControlSenderLoop() {
        controlSenderJob?.cancel()
        controlSenderJob = scope.launch(Dispatchers.IO) {
            while (isActive) {
                controlQueueSignal.receive()
                while (isActive) {
                    val nextMsg = synchronized(controlQueueLock) {
                        if (controlQueue.isNotEmpty()) controlQueue.removeFirst() else null
                    } ?: break
                    val session = activeSession
                    if (session != null && !session.isClosed) {
                        session.sendControl(nextMsg)
                    }
                }
            }
        }
    }

    private fun enqueueControl(message: ControlMessage) {
        synchronized(controlQueueLock) {
            if (message is ControlMessage.PointerEvent && message.action == W2wProtocol.PointerAction.MOVE) {
                val tail = controlQueue.lastOrNull()
                if (tail is ControlMessage.PointerEvent &&
                    tail.action == W2wProtocol.PointerAction.MOVE &&
                    tail.button == message.button
                ) {
                    controlQueue.removeLast()
                }
            }
            if (controlQueue.size >= MAX_CONTROL_QUEUE_SIZE) {
                // Only ever evict an older MOVE if queue is severely backed up
                val iter = controlQueue.iterator()
                while (iter.hasNext()) {
                    val item = iter.next()
                    if (item is ControlMessage.PointerEvent && item.action == W2wProtocol.PointerAction.MOVE) {
                        iter.remove()
                        break
                    }
                }
            }
            controlQueue.addLast(message)
        }
        controlQueueSignal.trySend(Unit)
    }

    private fun clearControlQueue() {
        synchronized(controlQueueLock) {
            controlQueue.clear()
        }
    }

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

    fun setDisplayMode(mode: DisplayMode) {
        renderer.setDisplayMode(mode)
    }

    fun attachSurface(surface: Surface?) {
        currentSurface = surface
        renderer.attachSurface(surface)
        if (surface != null && _snapshot.value.state == ControllerConnState.CONNECTED) {
            requestKeyframeIfNegotiated(force = true)
        }
    }

    fun requestKeyframeIfNegotiated(force: Boolean = false) {
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return
        if ((effectiveCaps and W2wProtocol.CAP_KEYFRAME_REQUEST) == 0) return
        val now = SystemClock.uptimeMillis()
        val prev = lastKeyframeReqMs.get()
        if (!force && now - prev < KEYFRAME_REQ_COOLDOWN_MS) return
        if (force || lastKeyframeReqMs.compareAndSet(prev, now)) {
            if (force) lastKeyframeReqMs.set(now)
            enqueueControl(ControlMessage.RequestKeyframe)
        }
    }

    fun connectToPeer(peer: DiscoveredPeer, localProfile: LocalNetworkProfile) {
        AppLogger.i("Controller", "Connecting to discovered peer '${peer.deviceName}' (${peer.primaryIp}:${peer.signalPort})")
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

    fun connectDirectAddress(
        host: String,
        port: Int,
        kind: String,
        localProfile: LocalNetworkProfile
    ) {
        val displayEndpoint = P2pTransport.formatEndpoint(host, port)
        val sas = W2wProtocol.deriveSas4(localDeviceName, displayEndpoint, System.currentTimeMillis().toString())
        AppLogger.i("Controller", "Connecting direct target $displayEndpoint (kind=$kind, sas=$sas)")
        val candidate = W2wProtocol.IceCandidateInfo(
            ip = host,
            port = port,
            kind = kind,
            transport = "tcp"
        )
        connectInternal(
            remoteName = displayEndpoint,
            remotePlatform = "direct",
            candidates = listOf(candidate),
            sasCode = sas,
            localProfile = localProfile
        )
    }

    fun connectWithOfflineCode(code: String, localProfile: LocalNetworkProfile) {
        val signal = runCatching { W2wProtocol.decodeOfflineCode(code) }.getOrElse { err ->
            AppLogger.w("Controller", "Offline code parse failed: ${err.message}")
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
        AppLogger.i(
            "Controller",
            "Decoded offline code for '${signal.deviceName}' (${signal.platform}), ${signal.sdpMin.candidates.size} candidates, sas=$sas"
        )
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
        effectiveCaps = 0
        frameCountWindow = 0
        windowStartMs = System.currentTimeMillis()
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
                AppLogger.e("Controller", "Connection to '$remoteName' failed: ${err.message}")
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
                AppLogger.i("Controller", "TCP connected to ${session.remoteAddress} [${session.channelKind.wireName}]; awaiting host approval (SAS=$sasCode)")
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
                            AppLogger.w("Controller", "Session with '$remoteName' disconnected: $reason")
                            clearControlQueue()
                            effectiveCaps = 0
                            _snapshot.value = _snapshot.value.copy(
                                state = ControllerConnState.DISCONNECTED,
                                statusText = s(R.string.ctrl_status_session_ended, reason),
                                fps = 0,
                                rttMs = -1L,
                                effectiveCaps = 0
                            )
                            activeSession = null
                        }
                    }
                )

                session.sendControl(
                    ControlMessage.AuthRequest(
                        controllerName = localDeviceName,
                        controllerPlatform = W2wProtocol.PLATFORM_ANDROID,
                        sasCode = sasCode,
                        caps = W2wProtocol.LOCAL_CAPABILITIES
                    )
                )
            }
        }
    }

    private fun handleHostControl(message: ControlMessage, localProfile: LocalNetworkProfile) {
        when (message) {
            is ControlMessage.AuthDecision -> {
                if (message.accepted) {
                    val negotiated = message.caps and W2wProtocol.LOCAL_CAPABILITIES
                    effectiveCaps = negotiated
                    AppLogger.i("Controller", "Host approved session (SAS=${_snapshot.value.sasCode}, caps=$negotiated)")
                    _snapshot.value = _snapshot.value.copy(
                        state = ControllerConnState.CONNECTED,
                        effectiveCaps = negotiated,
                        statusText = s(R.string.ctrl_status_connected, _snapshot.value.sasCode),
                        lastDiagnostic = null
                    )
                    // Send immediate Ping so RTT pill populates right away
                    enqueueControl(ControlMessage.Ping(seq = 0L, sentMs = System.currentTimeMillis()))
                    if (currentSurface != null) {
                        requestKeyframeIfNegotiated(force = true)
                    }
                } else {
                    val reason = message.reason ?: s(R.string.ctrl_status_rejected_default)
                    AppLogger.w("Controller", "Host rejected session: $reason")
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

            is ControlMessage.DisplayInfo -> {
                val current = _snapshot.value
                _snapshot.value = current.copy(
                    displayInfo = message,
                    videoWidth = if (message.width > 0) message.width else current.videoWidth,
                    videoHeight = if (message.height > 0) message.height else current.videoHeight
                )
            }

            is ControlMessage.Disconnect -> {
                AppLogger.i("Controller", "Received remote Disconnect: ${message.reason}")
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
            val current = _snapshot.value
            val effectiveW = if (current.videoWidth > 0) current.videoWidth else width
            val effectiveH = if (current.videoHeight > 0) current.videoHeight else height
            _snapshot.value = current.copy(
                fps = fps,
                videoWidth = if (width > 0) width else effectiveW,
                videoHeight = if (height > 0) height else effectiveH
            )
        } else if (width > 0 && height > 0 &&
            (_snapshot.value.videoWidth == 0 || _snapshot.value.videoHeight == 0)
        ) {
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
        if (activeSession == null || _snapshot.value.state != ControllerConnState.CONNECTED) return
        enqueueControl(
            ControlMessage.PointerEvent(
                action = action,
                xNorm = xNorm.coerceIn(0f, 1f),
                yNorm = yNorm.coerceIn(0f, 1f),
                button = button,
                deltaY = deltaY
            )
        )
    }

    fun sendKey(keyCode: Int, pressed: Boolean, modifiers: Int = 0) {
        if (activeSession == null || _snapshot.value.state != ControllerConnState.CONNECTED) return
        enqueueControl(ControlMessage.KeyEvent(keyCode, pressed, modifiers))
    }

    fun sendKeyTap(keyCode: Int, modifiers: Int = 0) {
        if (activeSession == null || _snapshot.value.state != ControllerConnState.CONNECTED) return
        enqueueControl(ControlMessage.KeyEvent(keyCode, true, modifiers))
        enqueueControl(ControlMessage.KeyEvent(keyCode, false, modifiers))
    }

    fun sendAndroidNav(action: W2wProtocol.NavActionType) {
        if (activeSession == null || _snapshot.value.state != ControllerConnState.CONNECTED) return
        enqueueControl(ControlMessage.AndroidNavAction(action))
    }

    fun disconnect(reason: String = "controller_disconnected") {
        val session = activeSession
        if (session != null) {
            AppLogger.i("Controller", "Disconnecting session (${session.remoteAddress}): $reason")
        }
        activeSession = null
        effectiveCaps = 0
        clearControlQueue()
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
                fps = 0,
                effectiveCaps = 0,
                displayInfo = null
            )
        }
    }

    companion object {
        private const val MAX_CONTROL_QUEUE_SIZE = 128
        private const val KEYFRAME_REQ_COOLDOWN_MS = 500L
    }
}
