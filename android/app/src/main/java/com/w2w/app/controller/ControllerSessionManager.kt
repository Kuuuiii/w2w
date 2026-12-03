package com.w2w.app.controller

import android.content.Context
import android.os.SystemClock
import android.view.Surface
import androidx.annotation.StringRes
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.media.ControllerAudioPlayer
import com.w2w.app.media.DisplayCapabilitiesProvider
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.HardwareCodecCatalog
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.GamingChannelNegotiator
import com.w2w.app.network.GamingUdpTransport
import com.w2w.app.network.HidInputMapper
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.P2pDiagnosticException
import com.w2w.app.network.P2pSession
import com.w2w.app.network.P2pTransport
import com.w2w.app.network.SixKroKeyTracker
import com.w2w.app.protocol.AudioCodec
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.DiagnosticSeverity
import com.w2w.app.protocol.DiagnosticTriplet
import com.w2w.app.protocol.IceCandidateInfo
import com.w2w.app.protocol.NavActionType
import com.w2w.app.protocol.PointerAction
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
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
    val activeCodec: VideoCodec = VideoCodec.H264,
    val audioEnabled: Boolean = true,
    val pointerCaptured: Boolean = false,
    val glRenderingActive: Boolean = true,
    val displayInfo: ControlMessage.DisplayInfo? = null,
    val peerDisplayCapabilities: ControlMessage.DisplayCapabilities? = null,
    val statusText: String = "",
    val lastDiagnostic: DiagnosticTriplet? = null,
    val isTcpEncrypted: Boolean = true,
    val captureUs: Int = 0,
    val encodeUs: Int = 0,
    val hostQueueUs: Int = 0,
    val encBitrateKbps: Long = 0L
)

class ControllerSessionManager(
    private val appContext: Context,
    private val localDeviceName: String
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val renderer = VideoDecoderRenderer()
    private val audioPlayer = ControllerAudioPlayer()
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

    @Volatile
    private var decoderConfirmedVideoSize: Boolean = false

    @Volatile
    var allowLegacyPlaintext: Boolean = false

    private val inputDispatcher = ControllerInputDispatcher(
        scope = scope,
        sessionProvider = { activeSession },
        udpProvider = { activeUdp }
    )

    private val lastKeyframeReqMs = AtomicLong(0L)
    private val lastTelemetryUiUpdateMs = AtomicLong(0L)
    private var frameCountWindow = 0
    private var windowStartMs = System.currentTimeMillis()

    init {
        renderer.onVideoSizeChanged = { width, height ->
            if (width > 0 && height > 0) {
                decoderConfirmedVideoSize = true
                val current = _snapshot.value
                if (current.videoWidth != width || current.videoHeight != height) {
                    _snapshot.value = current.copy(videoWidth = width, videoHeight = height)
                }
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
        renderer.onGlRenderingActiveChanged = { active ->
            val current = _snapshot.value
            if (current.glRenderingActive != active) {
                _snapshot.value = current.copy(glRenderingActive = active)
            }
        }
        inputDispatcher.start()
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

    fun setViewportTransform(mode: DisplayMode, zoom: Float, panX: Float, panY: Float) {
        renderer.setViewportTransform(mode, zoom, panX, panY)
    }

    fun setPointerCaptured(captured: Boolean) {
        if (_snapshot.value.pointerCaptured != captured) {
            _snapshot.value = _snapshot.value.copy(pointerCaptured = captured)
        }
    }

    fun setAudioEnabled(enabled: Boolean) {
        audioPlayer.setMuted(!enabled)
        if (_snapshot.value.audioEnabled != enabled) {
            _snapshot.value = _snapshot.value.copy(audioEnabled = enabled)
        }
        if (_snapshot.value.state == ControllerConnState.CONNECTED &&
            (effectiveCaps and W2wProtocol.CAP_AUDIO) != 0
        ) {
            val use5ms = (effectiveCaps and W2wProtocol.CAP_TCP_AEAD) != 0
            inputDispatcher.enqueueControl(
                ControlMessage.AudioConfig(
                    enabled = enabled,
                    sampleRateHz = 48_000,
                    channels = 2,
                    codec = AudioCodec.ADPCM,
                    frameDurationMs = if (use5ms) 5 else 10,
                    frameDurationUs = if (use5ms) 5_000 else null
                )
            )
        }
    }

    fun toggleAudio() {
        setAudioEnabled(!_snapshot.value.audioEnabled)
    }

    fun attachSurface(surface: Surface?, width: Int = 0, height: Int = 0) {
        val isNewSurface = currentSurface !== surface
        currentSurface = surface
        renderer.attachSurface(surface, width, height)
        if (isNewSurface && surface != null && _snapshot.value.state == ControllerConnState.CONNECTED) {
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
            inputDispatcher.enqueueControl(ControlMessage.RequestKeyframe)
        }
    }

    fun toggleGamingMode() {
        val current = _snapshot.value
        if (current.state != ControllerConnState.CONNECTED) return
        val nextEnabled = !current.gamingModeEnabled
        val localCaps = DisplayCapabilitiesProvider.queryLocalDisplayCapabilities(appContext)
        val peerCaps = current.peerDisplayCapabilities
        val preferH264OnLegacyHisi = HardwareCodecCatalog.shouldPreferH264OnLegacyHisilicon()
        val hevcSupportedBoth = HardwareCodecCatalog.isHardwareHevcDecodeSupported() &&
            ((effectiveCaps and W2wProtocol.CAP_CODEC_HEVC) != 0) &&
            (peerCaps == null || peerCaps.supportsHevc)
        val preferredCodec = if (nextEnabled && hevcSupportedBoth) {
            VideoCodec.HEVC
        } else if (!nextEnabled && preferH264OnLegacyHisi) {
            VideoCodec.H264
        } else if (hevcSupportedBoth && current.activeCodec == VideoCodec.HEVC) {
            VideoCodec.HEVC
        } else {
            VideoCodec.H264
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

        inputDispatcher.enqueueControl(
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
                add(IceCandidateInfo(ip = ip, port = peer.signalPort, kind = "overlay"))
            }
            add(IceCandidateInfo(ip = peer.primaryIp, port = peer.signalPort, kind = peer.channelKind.wireName))
        }
        val sas = W2wProtocol.deriveSas4(localDeviceName, peer.deviceId, System.currentTimeMillis().toString())
        connectInternal(peer.deviceName, peer.platform, candidates, sas, localProfile)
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
        val candidate = IceCandidateInfo(ip = host, port = port, kind = kind, transport = "tcp")
        connectInternal(displayEndpoint, "direct", listOf(candidate), sas, localProfile)
    }

    fun connectWithOfflineCode(code: String, localProfile: LocalNetworkProfile) {
        val signal = runCatching { W2wProtocol.decodeOfflineCode(code) }.getOrElse { err ->
            AppLogger.w("Controller", "Offline code parse failed: ${err.message}")
            _snapshot.value = ControllerSessionSnapshot(
                state = ControllerConnState.DISCONNECTED,
                audioEnabled = _snapshot.value.audioEnabled,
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
        connectInternal(signal.deviceName, signal.platform, signal.sdpMin.candidates, sas, localProfile)
    }

    private fun connectInternal(
        remoteName: String,
        remotePlatform: String,
        candidates: List<IceCandidateInfo>,
        sasCode: String,
        localProfile: LocalNetworkProfile
    ) {
        val keepAudioEnabled = _snapshot.value.audioEnabled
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
            audioEnabled = keepAudioEnabled,
            statusText = s(R.string.ctrl_status_connecting, remoteName)
        )

        scope.launch {
            val localCaps = W2wProtocol.localCapabilities()
            val result = P2pTransport.connectToTarget(
                candidates = candidates,
                localProfile = localProfile,
                context = appContext,
                allowLegacyPlaintext = allowLegacyPlaintext,
                localCaps = localCaps
            )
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
                    audioEnabled = keepAudioEnabled,
                    statusText = s(R.string.ctrl_status_connect_failed),
                    lastDiagnostic = diag
                )
            }.onSuccess { session ->
                activeSession = session
                // For WE AEAD sessions, use the Transcript-derived 4-digit SAS so both peers
                // cryptographically bind capabilities & P-256 public keys against MITM stripping.
                val effectiveSas = session.transportSasCode ?: sasCode
                AppLogger.i(
                    "Controller",
                    "TCP connected to ${session.remoteAddress} [${session.channelKind.wireName}] " +
                        "encrypted=${session.isEncrypted}; awaiting host approval (SAS=$effectiveSas)"
                )
                _snapshot.value = ControllerSessionSnapshot(
                    state = ControllerConnState.AWAITING_HOST_APPROVAL,
                    remoteName = remoteName,
                    remotePlatform = remotePlatform,
                    remoteAddress = session.remoteAddress,
                    channelKind = session.channelKind,
                    sasCode = effectiveSas,
                    audioEnabled = keepAudioEnabled,
                    isTcpEncrypted = session.isEncrypted,
                    statusText = s(R.string.ctrl_status_awaiting, remoteName, effectiveSas)
                )

                sessionJobs = session.startLoops(
                    scope = scope,
                    onControl = { msg -> handleHostControl(msg, localProfile) },
                    onMediaFrame = { frame ->
                        renderer.renderFrame(frame)
                        updateFpsAndResolution(frame.header.width, frame.header.height)
                    },
                    onAudioFrame = { audioFrame ->
                        audioPlayer.playFrame(audioFrame)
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
                            inputDispatcher.clear()
                            audioPlayer.stop()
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
                                pointerCaptured = false,
                                captureUs = 0,
                                encodeUs = 0,
                                hostQueueUs = 0,
                                encBitrateKbps = 0L
                            )
                            activeSession = null
                        }
                    }
                )

                session.sendControl(
                    ControlMessage.AuthRequest(
                        controllerName = localDeviceName,
                        controllerPlatform = W2wProtocol.PLATFORM_ANDROID,
                        sasCode = effectiveSas,
                        caps = localCaps
                    )
                )
            }
        }
    }

    private fun handleHostControl(message: ControlMessage, localProfile: LocalNetworkProfile) {
        when (message) {
            is ControlMessage.AuthDecision -> {
                if (message.accepted) {
                    val localCapsBits = W2wProtocol.localCapabilities()
                    val baseNegotiated = message.caps and localCapsBits
                    val sessionTransportCaps = activeSession?.takeIf { it.isEncrypted }?.negotiatedTransportCaps ?: 0
                    val negotiated = if (sessionTransportCaps != 0) {
                        baseNegotiated and sessionTransportCaps
                    } else {
                        baseNegotiated
                    }
                    effectiveCaps = negotiated
                    audioPlayer.setMuted(!_snapshot.value.audioEnabled)
                    AppLogger.i(
                        "Controller",
                        "Host approved session (SAS=${_snapshot.value.sasCode}, caps=0x${negotiated.toString(16)})"
                    )
                    _snapshot.value = _snapshot.value.copy(
                        state = ControllerConnState.CONNECTED,
                        effectiveCaps = negotiated,
                        statusText = s(R.string.ctrl_status_connected, _snapshot.value.sasCode),
                        lastDiagnostic = null
                    )
                    inputDispatcher.enqueueControl(ControlMessage.Ping(seq = 0L, sentMs = System.currentTimeMillis()))
                    val localCaps = DisplayCapabilitiesProvider.queryLocalDisplayCapabilities(appContext)
                    inputDispatcher.enqueueControl(localCaps)

                    if ((negotiated and W2wProtocol.CAP_AUDIO) != 0) {
                        val use5ms = (negotiated and W2wProtocol.CAP_TCP_AEAD) != 0
                        inputDispatcher.enqueueControl(
                            ControlMessage.AudioConfig(
                                enabled = _snapshot.value.audioEnabled,
                                sampleRateHz = 48_000,
                                channels = 2,
                                codec = AudioCodec.ADPCM,
                                frameDurationMs = if (use5ms) 5 else 10,
                                frameDurationUs = if (use5ms) 5_000 else null
                            )
                        )
                    }

                    if ((negotiated and W2wProtocol.CAP_UDP_MEDIA) != 0) {
                        val preferH264OnLegacyHisi = HardwareCodecCatalog.shouldPreferH264OnLegacyHisilicon()
                        val preferHevc = HardwareCodecCatalog.isHardwareHevcDecodeSupported() &&
                            !preferH264OnLegacyHisi &&
                            ((negotiated and W2wProtocol.CAP_CODEC_HEVC) != 0)
                        initiateGamingChannelOffer(
                            gamingMode = false,
                            preferredCodec = if (preferHevc) VideoCodec.HEVC else VideoCodec.H264,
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

            is ControlMessage.GamingChannelAccept -> handleGamingChannelAccept(message)

            is ControlMessage.GamingChannelOffer -> handleIncomingGamingChannelOffer(message)

            is ControlMessage.DisplayInfo -> {
                val current = _snapshot.value
                // Decoder-reported cropped output size is the authoritative video geometry;
                // DisplayInfo only pre-fills dimensions before the first decoded frame arrives.
                val usePreFill = !decoderConfirmedVideoSize &&
                    (current.videoWidth == 0 || current.videoHeight == 0) &&
                    message.width > 0 && message.height > 0
                _snapshot.value = current.copy(
                    displayInfo = message,
                    videoWidth = if (usePreFill) message.width else current.videoWidth,
                    videoHeight = if (usePreFill) message.height else current.videoHeight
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
        preferredCodec: VideoCodec,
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
        inputDispatcher.enqueueControl(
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
        val ok = GamingChannelNegotiator.configureFromAccept(
            udp = udp,
            peerHost = session.remoteInetAddress,
            accept = accept,
            sasCode = _snapshot.value.sasCode
        )
        if (!ok) {
            AppLogger.i("Controller", "Host declined Gaming UDP channel (accepted=${accept.accepted}); staying on TCP DirectStream")
            closeUdpTransport()
            return
        }
        startUdpLoopsAndProbe(udp, accept.selectedCodec)
    }

    private fun handleIncomingGamingChannelOffer(offer: ControlMessage.GamingChannelOffer) {
        val session = activeSession ?: return
        val localCaps = DisplayCapabilitiesProvider.queryLocalDisplayCapabilities(appContext)
        closeUdpTransport()
        val allowHevc = HardwareCodecCatalog.isHardwareHevcDecodeSupported() &&
            (offer.gamingMode || !HardwareCodecCatalog.shouldPreferH264OnLegacyHisilicon())
        val res = GamingChannelNegotiator.acceptOffer(
            isHost = false,
            peerHost = session.remoteInetAddress,
            offer = offer,
            sasCode = _snapshot.value.sasCode,
            localMaxRefreshHz = localCaps.maxRefreshHz,
            supportsHevc = allowHevc,
            fecEnabled = offer.gamingMode || ((effectiveCaps and W2wProtocol.CAP_FEC) != 0)
        )
        if (res == null) {
            inputDispatcher.enqueueControl(GamingChannelNegotiator.buildDeclinedAccept())
            return
        }
        activeUdp = res.transport
        startUdpLoopsAndProbe(
            udp = res.transport,
            selectedCodec = res.selectedCodec,
            beforeProbe = { session.sendControl(res.acceptMessage) }
        )
    }

    private fun startUdpLoopsAndProbe(
        udp: GamingUdpTransport,
        selectedCodec: VideoCodec,
        beforeProbe: (suspend () -> Boolean)? = null
    ) {
        udpProbeJob?.cancel()
        udpProbeJob = GamingChannelNegotiator.startAndProbe(
            scope = scope,
            udp = udp,
            timeoutMs = GamingChannelNegotiator.DEFAULT_PROBE_TIMEOUT_MS,
            beforeProbe = beforeProbe,
            onMediaFrame = { frame ->
                renderer.renderFrame(frame)
                updateFpsAndResolution(frame.header.width, frame.header.height)
            },
            onAudioFrame = { audioFrame ->
                audioPlayer.playFrame(audioFrame)
            },
            onRttUpdatedMs = { rttMs -> _snapshot.value = _snapshot.value.copy(rttMs = rttMs) },
            onKeyframeRequested = { requestKeyframeIfNegotiated() },
            onFrameTelemetry = { tel ->
                val nowMs = SystemClock.uptimeMillis()
                val prevMs = lastTelemetryUiUpdateMs.get()
                if (nowMs - prevMs >= TELEMETRY_UI_INTERVAL_MS &&
                    lastTelemetryUiUpdateMs.compareAndSet(prevMs, nowMs)
                ) {
                    _snapshot.value = _snapshot.value.copy(
                        captureUs = tel.captureUs,
                        encodeUs = tel.encodeUs,
                        hostQueueUs = tel.hostQueueUs,
                        encBitrateKbps = tel.encBitrateKbps
                    )
                }
            },
            onProbeFinished = { reachable ->
                if (activeUdp === udp) {
                    if (reachable) {
                        AppLogger.i("Controller", "Gaming UDP verified! Upgraded to W2U/W2I (${selectedCodec.wireName})")
                        _snapshot.value = _snapshot.value.copy(
                            udpActive = true,
                            activeCodec = selectedCodec
                        )
                        requestKeyframeIfNegotiated(force = true)
                    } else {
                        AppLogger.w(
                            "Controller",
                            "Gaming UDP probe failed (${GamingChannelNegotiator.DEFAULT_PROBE_TIMEOUT_MS}ms); falling back to TCP DirectStream"
                        )
                        closeUdpTransport()
                    }
                }
            }
        )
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
            val useFallback = !decoderConfirmedVideoSize &&
                (current.videoWidth == 0 || current.videoHeight == 0) &&
                width > 0 && height > 0
            _snapshot.value = current.copy(
                fps = fps,
                videoWidth = if (useFallback) width else current.videoWidth,
                videoHeight = if (useFallback) height else current.videoHeight
            )
        } else if (!decoderConfirmedVideoSize &&
            width > 0 && height > 0 &&
            (_snapshot.value.videoWidth == 0 || _snapshot.value.videoHeight == 0)
        ) {
            _snapshot.value = _snapshot.value.copy(videoWidth = width, videoHeight = height)
        }
    }

    fun sendPointer(
        action: PointerAction,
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
                PointerAction.MOVE -> 0
                PointerAction.DOWN -> 1
                PointerAction.UP -> 2
                PointerAction.SCROLL -> 3
            }
            inputDispatcher.enqueueUdpMouseAbs(
                xU16 = (clampedX * 65535f).roundToInt().coerceIn(0, 65535),
                yU16 = (clampedY * 65535f).roundToInt().coerceIn(0, 65535),
                action = actionCode,
                button = button,
                wheelV = (deltaY * 120f).roundToInt()
                    .coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
            )
            return
        }

        inputDispatcher.enqueueControl(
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
            inputDispatcher.enqueueUdpMouseRel(dx, dy, buttonsMask, changedMask, wheelV, wheelH)
        }
    }

    fun sendGamingHardwareKey(
        androidKeyCode: Int,
        scanCode: Int,
        pressed: Boolean,
        modifiers: Int
    ): Boolean {
        if (_snapshot.value.state != ControllerConnState.CONNECTED) return false
        val hidUsage = HidInputMapper.androidKeyToHidUsage(androidKeyCode, scanCode)
        if (hidUsage == 0) return false
        val kro = keyTracker.onKey(hidUsage, pressed)

        val udp = activeUdp
        if (udp != null && udp.isActiveAndVerified && (effectiveCaps and W2wProtocol.CAP_BINARY_INPUT) != 0) {
            inputDispatcher.enqueueUdpKeyScan(
                hidUsage = hidUsage,
                pressed = pressed,
                modifiers = modifiers,
                activeCount = kro.activeCount,
                activeKeys = kro.activeKeys
            )
            return true
        }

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
        inputDispatcher.enqueueControl(ControlMessage.KeyEvent(keyCode, pressed, modifiers))
    }

    fun sendKeyTap(keyCode: Int, modifiers: Int = 0) {
        if (activeSession == null || _snapshot.value.state != ControllerConnState.CONNECTED) return
        inputDispatcher.enqueueControl(ControlMessage.KeyEvent(keyCode, true, modifiers))
        inputDispatcher.enqueueControl(ControlMessage.KeyEvent(keyCode, false, modifiers))
    }

    fun sendAndroidNav(action: NavActionType) {
        if (activeSession == null || _snapshot.value.state != ControllerConnState.CONNECTED) return
        inputDispatcher.enqueueControl(ControlMessage.AndroidNavAction(action))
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
        inputDispatcher.clear()
        audioPlayer.stop()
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
        decoderConfirmedVideoSize = false
        if (reason != "reconnect") {
            _snapshot.value = _snapshot.value.copy(
                state = ControllerConnState.DISCONNECTED,
                statusText = s(R.string.ctrl_status_disconnected),
                rttMs = -1L,
                fps = 0,
                videoWidth = 0,
                videoHeight = 0,
                effectiveCaps = 0,
                gamingModeEnabled = false,
                udpActive = false,
                pointerCaptured = false,
                displayInfo = null,
                peerDisplayCapabilities = null,
                isTcpEncrypted = true,
                captureUs = 0,
                encodeUs = 0,
                hostQueueUs = 0,
                encBitrateKbps = 0L
            )
        }
    }

    /**
     * Permanently stops the controller session, cancels all coroutines, quits the decoder thread,
     * and releases audio playback resources (invoked from `W2wViewModel.onCleared()`).
     */
    fun shutdown() {
        disconnect("viewmodel_cleared")
        inputDispatcher.stop()
        audioPlayer.release()
        renderer.shutdown()
        scope.cancel()
    }

    companion object {
        private const val KEYFRAME_REQ_COOLDOWN_MS = 500L
        private const val TELEMETRY_UI_INTERVAL_MS = 250L
    }
}
