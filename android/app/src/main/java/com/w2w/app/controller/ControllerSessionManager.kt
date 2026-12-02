package com.w2w.app.controller

import android.content.Context
import android.os.SystemClock
import android.view.Surface
import androidx.annotation.StringRes
import com.w2w.app.R
import com.w2w.app.host.ScreenCaptureService
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.GamingUdpProtocol
import com.w2w.app.network.GamingUdpTransport
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.P2pDiagnosticException
import com.w2w.app.network.P2pSession
import com.w2w.app.network.P2pTransport
import com.w2w.app.network.SixKroKeyTracker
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
import kotlin.math.roundToInt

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
    val gamingModeEnabled: Boolean = false,
    val udpActive: Boolean = false,
    val activeCodec: W2wProtocol.VideoCodec = W2wProtocol.VideoCodec.H264,
    val pointerCaptured: Boolean = false,
    val displayInfo: ControlMessage.DisplayInfo? = null,
    val peerDisplayCapabilities: ControlMessage.DisplayCapabilities? = null,
    val statusText: String = "",
    val lastDiagnostic: DiagnosticTriplet? = null
)

class ControllerSessionManager(
    private val appContext: Context,
    private val localDeviceName: String
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val renderer = VideoDecoderRenderer()
    private val keyTracker = SixKroKeyTracker()

    private val _snapshot = MutableStateFlow(
        ControllerSessionSnapshot(
            statusText = LocaleHelper.getString(appContext, R.string.ctrl_status_disconnected)
        )
    )
    val snapshot: StateFlow<ControllerSessionSnapshot> = _snapshot.asStateFlow()

    @Volatile
    private var activeSession: P2pSession? = null

    @Volatile
    private var activeUdp: GamingUdpTransport? = null

    @Volatile
    private var udpProbeJob: Job? = null

    @Volatile
    private var sessionJobs: Pair<Job, Job>? = null

    @Volatile
    private var currentSurface: Surface? = null

    @Volatile
    private var effectiveCaps: Int = 0

    private val udpInputSeq = AtomicLong(1L)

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
        renderer.onActiveCodecChanged = { codec ->
            val current = _snapshot.value
            if (current.activeCodec != codec) {
                _snapshot.value = current.copy(activeCodec = codec)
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

    fun setPointerCaptured(captured: Boolean) {
        if (_snapshot.value.pointerCaptured != captured) {
            _snapshot.value = _snapshot.value.copy(pointerCaptured = captured)
        }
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

    fun toggleGamingMode() {
        val current = _snapshot.value
        if (current.state != ControllerConnState.CONNECTED) return
        val nextEnabled = !current.gamingModeEnabled
        val localCaps = ScreenCaptureService.queryLocalDisplayCapabilities(appContext)
        val peerCaps = current.peerDisplayCapabilities
        val hevcSupportedBoth = VideoDecoderRenderer.isHardwareHevcDecodeSupported() &&
            ((effectiveCaps and W2wProtocol.CAP_CODEC_HEVC) != 0) &&
            (peerCaps == null || peerCaps.supportsHevc)
        val preferredCodec = if (nextEnabled && hevcSupportedBoth) {
            W2wProtocol.VideoCodec.HEVC
        } else if (hevcSupportedBoth && current.activeCodec == W2wProtocol.VideoCodec.HEVC) {
            W2wProtocol.VideoCodec.HEVC
        } else {
            W2wProtocol.VideoCodec.H264
        }
        val maxHz = if (peerCaps != null && peerCaps.maxRefreshHz > 0) {
            minOf(localCaps.maxRefreshHz, peerCaps.maxRefreshHz)
        } else {
            localCaps.maxRefreshHz
        }
        val targetFps = if (nextEnabled) maxHz.coerceIn(60, 240) else minOf(maxHz, 120).coerceAtLeast(60)
        val targetBitrateKbps = if (nextEnabled) {
            if (targetFps >= 140) 20_000 else 16_000
        } else {
            8_000
        }

        _snapshot.value = current.copy(gamingModeEnabled = nextEnabled)
        AppLogger.i(
            "Controller",
            "Gaming Mode toggled -> enabled=$nextEnabled, fps=$targetFps, bitrate=${targetBitrateKbps}kbps, codec=${preferredCodec.wireName}"
        )

        enqueueControl(
            ControlMessage.GamingModeConfig(
                enabled = nextEnabled,
                targetFps = targetFps,
                targetBitrateKbps = targetBitrateKbps,
                preferredCodec = preferredCodec
            )
        )

        if (nextEnabled && activeUdp?.isActiveAndVerified != true &&
            (effectiveCaps and W2wProtocol.CAP_UDP_MEDIA) != 0
        ) {
            initiateGamingChannelOffer(
                gamingMode = true,
                preferredCodec = preferredCodec,
                targetFps = targetFps,
                targetBitrateKbps = targetBitrateKbps
            )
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
        keyTracker.clear()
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
                        if (activeUdp?.isActiveAndVerified != true) {
                            _snapshot.value = _snapshot.value.copy(rttMs = rtt)
                        }
                    },
                    onDisconnected = { reason ->
                        if (activeSession === session) {
                            AppLogger.w("Controller", "Session with '$remoteName' disconnected: $reason")
                            closeUdpTransport()
                            clearControlQueue()
                            keyTracker.clear()
                            effectiveCaps = 0
                            _snapshot.value = _snapshot.value.copy(
                                state = ControllerConnState.DISCONNECTED,
                                statusText = s(R.string.ctrl_status_session_ended, reason),
                                fps = 0,
                                rttMs = -1L,
                                effectiveCaps = 0,
                                gamingModeEnabled = false,
                                udpActive = false,
                                pointerCaptured = false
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
                    // Send immediate Ping + DisplayCapabilities
                    enqueueControl(ControlMessage.Ping(seq = 0L, sentMs = System.currentTimeMillis()))
                    val localCaps = ScreenCaptureService.queryLocalDisplayCapabilities(appContext)
                    enqueueControl(localCaps)

                    // Automatically negotiate encrypted UDP Gaming Channel when peer supports CAP_UDP_MEDIA
                    if ((negotiated and W2wProtocol.CAP_UDP_MEDIA) != 0) {
                        val preferHevc = VideoDecoderRenderer.isHardwareHevcDecodeSupported() &&
                            ((negotiated and W2wProtocol.CAP_CODEC_HEVC) != 0)
                        initiateGamingChannelOffer(
                            gamingMode = false,
                            preferredCodec = if (preferHevc) W2wProtocol.VideoCodec.HEVC else W2wProtocol.VideoCodec.H264,
                            targetFps = localCaps.maxRefreshHz,
                            targetBitrateKbps = 12_000
                        )
                    }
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

            is ControlMessage.DisplayCapabilities -> {
                AppLogger.i(
                    "Controller",
                    "Peer DisplayCapabilities: ${message.maxWidth}x${message.maxHeight}@${message.maxRefreshHz}Hz hevc=${message.supportsHevc}"
                )
                _snapshot.value = _snapshot.value.copy(peerDisplayCapabilities = message)
            }

            is ControlMessage.GamingChannelAccept -> {
                handleGamingChannelAccept(message)
            }

            is ControlMessage.GamingChannelOffer -> {
                handleIncomingGamingChannelOffer(message)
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

    private fun initiateGamingChannelOffer(
        gamingMode: Boolean,
        preferredCodec: W2wProtocol.VideoCodec,
        targetFps: Int,
        targetBitrateKbps: Int
    ) {
        if (activeSession == null) return
        closeUdpTransport()
        val udp = runCatching { GamingUdpTransport(isHost = false) }.getOrElse { err ->
            AppLogger.w("Controller", "Unable to open local Gaming UDP socket: ${err.message}")
            return
        }
        activeUdp = udp
        AppLogger.i(
            "Controller",
            "Sending GamingChannelOffer (udpPort=${udp.localPort}, codec=${preferredCodec.wireName}, fps=$targetFps, gaming=$gamingMode)"
        )
        enqueueControl(
            ControlMessage.GamingChannelOffer(
                udpPort = udp.localPort,
                pubkeySec1B64 = udp.localKeyPair.pubkeySec1B64,
                preferredCodec = preferredCodec,
                targetFps = targetFps.coerceIn(30, 240),
                targetBitrateKbps = targetBitrateKbps.coerceAtLeast(1000),
                gamingMode = gamingMode
            )
        )
    }

    private fun handleGamingChannelAccept(accept: ControlMessage.GamingChannelAccept) {
        val udp = activeUdp ?: return
        val session = activeSession ?: return
        val peerHost = session.remoteInetAddress
        if (!accept.accepted || accept.udpPort !in 1..65535 || accept.pubkeySec1B64.isBlank() || peerHost == null) {
            AppLogger.i("Controller", "Host declined Gaming UDP channel (accepted=${accept.accepted}); staying on TCP DirectStream")
            closeUdpTransport()
            return
        }

        val sasCode = _snapshot.value.sasCode.ifBlank { "0000" }
        val configured = runCatching {
            udp.configurePeer(
                peerHost = peerHost,
                peerPort = accept.udpPort,
                peerPubkeySec1B64 = accept.pubkeySec1B64,
                sasCode = sasCode
            )
            true
        }.getOrElse { err ->
            AppLogger.w("Controller", "Gaming UDP ECDH/HKDF key setup failed: ${err.message}")
            closeUdpTransport()
            false
        }
        if (!configured) return

        startUdpLoopsAndProbe(udp, accept.selectedCodec)
    }

    private fun handleIncomingGamingChannelOffer(offer: ControlMessage.GamingChannelOffer) {
        val session = activeSession ?: return
        val peerHost = session.remoteInetAddress
        if (peerHost == null || offer.udpPort !in 1..65535 || offer.pubkeySec1B64.isBlank()) {
            enqueueControl(
                ControlMessage.GamingChannelAccept(
                    udpPort = 0,
                    pubkeySec1B64 = "",
                    selectedCodec = W2wProtocol.VideoCodec.H264,
                    acceptedFps = 60,
                    accepted = false
                )
            )
            return
        }

        val selectedCodec = if (offer.preferredCodec == W2wProtocol.VideoCodec.HEVC &&
            VideoDecoderRenderer.isHardwareHevcDecodeSupported()
        ) {
            W2wProtocol.VideoCodec.HEVC
        } else {
            W2wProtocol.VideoCodec.H264
        }
        val localCaps = ScreenCaptureService.queryLocalDisplayCapabilities(appContext)
        val acceptedFps = minOf(offer.targetFps.coerceIn(30, 240), localCaps.maxRefreshHz)

        closeUdpTransport()
        val udp = runCatching { GamingUdpTransport(isHost = false) }.getOrNull() ?: return
        val sasCode = _snapshot.value.sasCode.ifBlank { "0000" }
        val configured = runCatching {
            udp.configurePeer(
                peerHost = peerHost,
                peerPort = offer.udpPort,
                peerPubkeySec1B64 = offer.pubkeySec1B64,
                sasCode = sasCode
            )
            true
        }.getOrElse {
            udp.close()
            false
        }
        if (!configured) return
        activeUdp = udp

        enqueueControl(
            ControlMessage.GamingChannelAccept(
                udpPort = udp.localPort,
                pubkeySec1B64 = udp.localKeyPair.pubkeySec1B64,
                selectedCodec = selectedCodec,
                acceptedFps = acceptedFps,
                accepted = true
            )
        )
        startUdpLoopsAndProbe(udp, selectedCodec)
    }

    private fun startUdpLoopsAndProbe(udp: GamingUdpTransport, selectedCodec: W2wProtocol.VideoCodec) {
        udp.startLoops(
            scope = scope,
            onMediaFrame = { frame ->
                renderer.renderFrame(frame)
                updateFpsAndResolution(frame.header.width, frame.header.height)
            },
            onRttUpdatedMs = { rttMs ->
                _snapshot.value = _snapshot.value.copy(rttMs = rttMs)
            },
            onKeyframeRequested = {
                requestKeyframeIfNegotiated()
            }
        )

        udpProbeJob?.cancel()
        udpProbeJob = scope.launch(Dispatchers.IO) {
            val reachable = udp.probeReachability(timeoutMs = 250L)
            if (activeUdp === udp) {
                if (reachable) {
                    AppLogger.i("Controller", "Gaming UDP verified! Upgraded to W2U/W2I (${selectedCodec.wireName})")
                    _snapshot.value = _snapshot.value.copy(
                        udpActive = true,
                        activeCodec = selectedCodec
                    )
                    requestKeyframeIfNegotiated(force = true)
                } else {
                    AppLogger.w("Controller", "Gaming UDP probe failed (250ms); falling back to TCP DirectStream")
                    closeUdpTransport()
                }
            }
        }
    }

    private fun closeUdpTransport() {
        udpProbeJob?.cancel()
        udpProbeJob = null
        val udp = activeUdp
        activeUdp = null
        udp?.close()
        if (_snapshot.value.udpActive) {
            _snapshot.value = _snapshot.value.copy(udpActive = false)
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
        val snap = _snapshot.value
        if (activeSession == null || snap.state != ControllerConnState.CONNECTED) return
        val clampedX = xNorm.coerceIn(0f, 1f)
        val clampedY = yNorm.coerceIn(0f, 1f)

        val udp = activeUdp
        if (snap.gamingModeEnabled &&
            udp != null &&
            udp.isActiveAndVerified &&
            (effectiveCaps and W2wProtocol.CAP_BINARY_INPUT) != 0
        ) {
            val actionCode = when (action) {
                W2wProtocol.PointerAction.MOVE -> 0
                W2wProtocol.PointerAction.DOWN -> 1
                W2wProtocol.PointerAction.UP -> 2
                W2wProtocol.PointerAction.SCROLL -> 3
            }
            val evt = GamingUdpProtocol.BinaryInputEvent.MouseAbs(
                inputSeq = udpInputSeq.getAndIncrement(),
                tsUsLow = (System.nanoTime() / 1000L) and 0xFFFFFFFFL,
                xU16 = (clampedX * 65535f).roundToInt().coerceIn(0, 65535),
                yU16 = (clampedY * 65535f).roundToInt().coerceIn(0, 65535),
                action = actionCode,
                button = button,
                wheelV = (deltaY * 120f).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
            )
            scope.launch(Dispatchers.IO) {
                udp.sendBinaryInput(evt)
            }
            return
        }

        enqueueControl(
            ControlMessage.PointerEvent(
                action = action,
                xNorm = clampedX,
                yNorm = clampedY,
                button = button,
                deltaY = deltaY
            )
        )
    }

    fun sendGamingMouseRel(
        dx: Int,
        dy: Int,
        buttonsMask: Int = 0,
        changedMask: Int = 0,
        wheelV: Int = 0,
        wheelH: Int = 0
    ) {
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return
        val udp = activeUdp
        if (udp != null && udp.isActiveAndVerified && (effectiveCaps and W2wProtocol.CAP_BINARY_INPUT) != 0) {
            scope.launch(Dispatchers.IO) {
                udp.sendMouseRel(dx, dy, buttonsMask, changedMask, wheelV, wheelH)
            }
        }
    }

    fun sendGamingHardwareKey(
        androidKeyCode: Int,
        scanCode: Int,
        pressed: Boolean,
        modifiers: Int
    ): Boolean {
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return false
        val hidUsage = GamingUdpProtocol.androidKeyToHidUsage(androidKeyCode, scanCode)
        if (hidUsage == 0) return false
        val kro = keyTracker.onKey(hidUsage, pressed)

        val udp = activeUdp
        if (udp != null && udp.isActiveAndVerified && (effectiveCaps and W2wProtocol.CAP_BINARY_INPUT) != 0) {
            scope.launch(Dispatchers.IO) {
                udp.sendKeyScan(
                    hidUsage = hidUsage,
                    pressed = pressed,
                    modifiers = modifiers,
                    activeCount = kro.activeCount,
                    activeKeys = kro.activeKeys
                )
            }
            return true
        }

        // Fallback to JSON KeyEvent over TCP control channel
        val fallbackKey = when (hidUsage) {
            in 0x04..0x1D -> 'A'.code + (hidUsage - 0x04)
            in 0x1E..0x26 -> '1'.code + (hidUsage - 0x1E)
            0x27 -> '0'.code
            0x28 -> 13
            0x29 -> 27
            0x2A -> 8
            0x2B -> 9
            0x2C -> 32
            else -> androidKeyCode
        }
        sendKey(fallbackKey, pressed, modifiers)
        return true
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
        keyTracker.clear()
        closeUdpTransport()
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
                gamingModeEnabled = false,
                udpActive = false,
                pointerCaptured = false,
                displayInfo = null,
                peerDisplayCapabilities = null
            )
        }
    }

    companion object {
        private const val MAX_CONTROL_QUEUE_SIZE = 128
        private const val KEYFRAME_REQ_COOLDOWN_MS = 500L
    }
}
