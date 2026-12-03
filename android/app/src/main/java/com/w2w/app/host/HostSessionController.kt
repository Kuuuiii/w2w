package com.w2w.app.host

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.annotation.StringRes
import androidx.core.content.ContextCompat
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.media.DisplayCapabilitiesProvider
import com.w2w.app.media.HardwareCodecCatalog
import com.w2w.app.media.HostAudioCapture
import com.w2w.app.network.GamingChannelNegotiator
import com.w2w.app.network.GamingUdpProtocol
import com.w2w.app.network.GamingUdpTransport
import com.w2w.app.network.P2pSession
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.MediaFrame
import com.w2w.app.protocol.NavActionType
import com.w2w.app.protocol.PointerAction
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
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
    val udpActive: Boolean = false,
    val gamingMode: Boolean = false,
    val audioStreaming: Boolean = false,
    val statusMessage: String = ""
)

object HostSessionController {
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
    private var localAudioEnabled: Boolean = true

    @Volatile
    private var remoteAudioEnabled: Boolean = true

    @Volatile
    private var audioFrameDurationUs: Int = HostAudioCapture.DEFAULT_FRAME_DURATION_US

    @Volatile
    private var audioPermDeclinedThisSession: Boolean = false

    @Volatile
    private var activeSession: P2pSession? = null

    @Volatile
    private var activeUdp: GamingUdpTransport? = null

    @Volatile
    private var udpProbeJob: Job? = null

    @Volatile
    private var sessionJobs: Pair<Job, Job>? = null

    @Volatile
    private var pendingMediaProjectionCallback: ((Boolean) -> Unit)? = null

    @Volatile
    private var onNeedMediaProjectionPermission: (() -> Unit)? = null

    @Volatile
    private var onNeedAudioPermission: ((onComplete: () -> Unit) -> Unit)? = null

    @Volatile
    private var appContext: Context? = null

    @Volatile
    private var lastSentDisplayInfo: ControlMessage.DisplayInfo? = null

    private val tcpAcceptor = HostTcpAcceptor(scope) { session ->
        synchronized(sessionAttachLock) {
            val existing = activeSession
            if (existing != null && !existing.isClosed) {
                false
            } else {
                attachIncomingSessionLocked(session)
                true
            }
        }
    }

    fun setAllowLegacyPlaintext(allow: Boolean) {
        tcpAcceptor.allowLegacyPlaintext = allow
    }

    fun connectUsbReverseDial(targetHost: String, targetPort: Int): Boolean =
        tcpAcceptor.connectReverseDial(targetHost, targetPort)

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

    fun unregisterMediaProjectionRequester() {
        onNeedMediaProjectionPermission = null
    }

    fun registerAudioPermissionRequester(requester: (onComplete: () -> Unit) -> Unit) {
        onNeedAudioPermission = requester
    }

    fun unregisterAudioPermissionRequester() {
        onNeedAudioPermission = null
    }

    fun onRecordAudioPermissionResult(granted: Boolean) {
        if (granted) {
            audioPermDeclinedThisSession = false
            // If a sharing session is already active, upgrade the foreground service type to
            // MEDIA_PROJECTION | MICROPHONE BEFORE starting HostAudioCapture so Android 14/15/16
            // does not silently zero-out background playback audio.
            if (isRemoteInputAuthorized()) {
                ScreenCaptureService.refreshForegroundServiceTypes()
                updateAudioCaptureState()
                ScreenCaptureService.applyAudioToggleNow()
            }
        } else {
            audioPermDeclinedThisSession = true
        }
    }

    fun onAudioCaptureRunningChanged(isRunning: Boolean) {
        if (_status.value.audioStreaming != isRunning) {
            _status.value = _status.value.copy(audioStreaming = isRunning)
            AppLogger.i("HostSession", "Host audio streaming state -> $isRunning")
        }
    }

    fun setLocalAudioCaptureEnabled(enabled: Boolean) {
        localAudioEnabled = enabled
        updateAudioCaptureState()
    }

    fun isAudioNegotiated(): Boolean =
        localAudioEnabled && remoteAudioEnabled && ((negotiatedCaps and W2wProtocol.CAP_AUDIO) != 0)

    private fun hasRecordAudioPermission(): Boolean {
        val ctx = appContext ?: return false
        return ContextCompat.checkSelfPermission(
            ctx,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
    }

    private fun shouldPromptRecordAudioBeforeProjection(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return false
        if (!localAudioEnabled) return false
        if (audioPermDeclinedThisSession) return false
        return !hasRecordAudioPermission()
    }

    private fun updateAudioCaptureState() {
        val shouldStream = isAudioNegotiated() && isRemoteInputAuthorized()
        ScreenCaptureService.setAudioFrameDurationUs(audioFrameDurationUs)
        ScreenCaptureService.setAudioCaptureEnabled(shouldStream)
        if (!shouldStream && _status.value.audioStreaming) {
            _status.value = _status.value.copy(audioStreaming = false)
        }
    }

    fun isRemoteInputAuthorized(): Boolean =
        remoteInputAuthorized.get() && _status.value.state == HostState.SHARING

    fun startListening(preferredPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT): Int {
        if (_status.value.state != HostState.IDLE) {
            return _status.value.listenPort
        }
        val port = tcpAcceptor.start(preferredPort)
        _status.value = HostStatusSnapshot(
            state = HostState.LISTENING,
            listenPort = port,
            statusMessage = s(R.string.host_status_listening, port)
        )
        return port
    }

    private fun attachIncomingSessionLocked(session: P2pSession) {
        activeSession = session
        closeUdpTransport()
        remoteInputAuthorized.set(false)
        negotiatedCaps = 0
        remoteAudioEnabled = true
        audioFrameDurationUs = if (session.isEncrypted) {
            HostAudioCapture.FRAME_DURATION_5MS_US
        } else {
            HostAudioCapture.FRAME_DURATION_10MS_US
        }
        lastSentDisplayInfo = null
        framesSentCounter.set(0L)
        lastFramesUiUpdateMs.set(0L)
        sessionJobs = session.startLoops(
            scope = scope,
            onControl = { msg -> handleIncomingControl(session, msg) },
            onMediaFrame = { /* Host does not consume remote video frames */ },
            onRttUpdated = { rtt ->
                if (activeUdp?.isActiveAndVerified != true) {
                    _status.value = _status.value.copy(rttMs = rtt)
                }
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
                val localCaps = W2wProtocol.localCapabilities()
                val baseNegotiated = message.caps and localCaps
                negotiatedCaps = if (session.isEncrypted && session.negotiatedTransportCaps != 0) {
                    baseNegotiated and session.negotiatedTransportCaps
                } else {
                    baseNegotiated
                }

                // For WE AEAD sessions, the Transcript-derived 4-digit SAS is authoritative
                // and cryptographically binds both peers' capabilities and P-256 public keys.
                val transportSas = session.transportSasCode
                if (session.isEncrypted && !transportSas.isNullOrBlank() && message.sasCode != transportSas) {
                    AppLogger.e(
                        "HostSession",
                        "Rejecting AuthRequest: SAS mismatch (AuthRequest=${message.sasCode}, WE transcript=$transportSas)"
                    )
                    rejectPendingRequest("sas_transcript_mismatch")
                    return
                }
                val authoritativeSas = transportSas ?: message.sasCode

                audioFrameDurationUs = if ((negotiatedCaps and W2wProtocol.CAP_TCP_AEAD) != 0) {
                    HostAudioCapture.FRAME_DURATION_5MS_US
                } else {
                    HostAudioCapture.FRAME_DURATION_10MS_US
                }

                scope.launch(Dispatchers.IO) {
                    session.sendControl(ControlMessage.Ping(seq = 0L, sentMs = System.currentTimeMillis()))
                }

                AppLogger.i(
                    "HostSession",
                    "Incoming SAS auth request from '${message.controllerName}' (${message.controllerPlatform}) @ ${session.remoteAddress} " +
                        "SAS=$authoritativeSas encrypted=${session.isEncrypted} caps=0x${message.caps.toString(16)} " +
                        "(negotiated=0x${negotiatedCaps.toString(16)}, audioFrameUs=$audioFrameDurationUs)"
                )
                val pending = PendingAuthRequest(
                    controllerName = message.controllerName,
                    controllerPlatform = message.controllerPlatform,
                    remoteAddress = session.remoteAddress,
                    sasCode = authoritativeSas
                )
                _status.value = _status.value.copy(
                    state = HostState.AWAITING_CONFIRM,
                    pendingRequest = pending,
                    statusMessage = s(R.string.host_status_incoming, message.controllerName)
                )
            }

            is ControlMessage.DisplayCapabilities -> {
                if (isRemoteInputAuthorized()) {
                    AppLogger.i(
                        "HostSession",
                        "Peer DisplayCapabilities: ${message.maxWidth}x${message.maxHeight}@${message.maxRefreshHz}Hz hevc=${message.supportsHevc}"
                    )
                    ScreenCaptureService.updatePeerDisplayCapabilities(
                        maxWidth = message.maxWidth,
                        maxHeight = message.maxHeight,
                        maxRefreshHz = message.maxRefreshHz,
                        supportsHevc = message.supportsHevc
                    )
                }
            }

            is ControlMessage.GamingChannelOffer -> {
                if (isRemoteInputAuthorized()) {
                    handleGamingChannelOffer(session, message)
                }
            }

            is ControlMessage.GamingModeConfig -> {
                if (isRemoteInputAuthorized()) {
                    val selectedCodec = if (message.preferredCodec == VideoCodec.HEVC &&
                        HardwareCodecCatalog.isHardwareHevcEncodeSupported()
                    ) {
                        VideoCodec.HEVC
                    } else {
                        VideoCodec.H264
                    }
                    AppLogger.i(
                        "HostSession",
                        "Applying GamingModeConfig: enabled=${message.enabled}, fps=${message.targetFps}, bitrate=${message.targetBitrateKbps}kbps, codec=${selectedCodec.wireName}"
                    )
                    _status.value = _status.value.copy(gamingMode = message.enabled)
                    activeUdp?.updateTargetBitrateKbps(message.targetBitrateKbps)
                    activeUdp?.fecEnabled = message.enabled || ((negotiatedCaps and W2wProtocol.CAP_FEC) != 0)
                    ScreenCaptureService.updateGamingConfig(
                        enabled = message.enabled,
                        targetFps = message.targetFps,
                        targetBitrateKbps = message.targetBitrateKbps,
                        preferredCodec = selectedCodec
                    )
                }
            }

            is ControlMessage.AudioConfig -> {
                if (isRemoteInputAuthorized()) {
                    remoteAudioEnabled = message.enabled
                    val requestedUs = message.frameDurationUs ?: (message.frameDurationMs * 1000)
                    audioFrameDurationUs = HostAudioCapture.normalizeFrameDurationUs(requestedUs)
                    AppLogger.i(
                        "HostSession",
                        "Peer AudioConfig: enabled=${message.enabled}, codec=${message.codec.wireName}, " +
                            "rate=${message.sampleRateHz}Hz ch=${message.channels} frameUs=$audioFrameDurationUs"
                    )
                    updateAudioCaptureState()
                }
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
                    RemoteInputAccessibilityService.dispatchNavAction(NavActionType.BACK)
                }
            }

            is ControlMessage.RequestKeyframe -> {
                if (isRemoteInputAuthorized()) {
                    ScreenCaptureService.requestKeyFrameNow(appContext)
                    resendCachedDisplayInfo(session)
                }
            }

            is ControlMessage.Disconnect -> {
                stopActiveSessionOnly(s(R.string.host_status_peer_ended, message.reason))
            }

            else -> Unit
        }
    }

    private fun handleGamingChannelOffer(
        session: P2pSession,
        offer: ControlMessage.GamingChannelOffer
    ) {
        val localCaps = appContext?.let { DisplayCapabilitiesProvider.queryLocalDisplayCapabilities(it) }
        closeUdpTransport()
        val result = GamingChannelNegotiator.acceptOffer(
            isHost = true,
            peerHost = session.remoteInetAddress,
            offer = offer,
            sasCode = _status.value.activeSasCode ?: "0000",
            localMaxRefreshHz = localCaps?.maxRefreshHz ?: 120,
            supportsHevc = HardwareCodecCatalog.isHardwareHevcEncodeSupported(),
            fecEnabled = offer.gamingMode || ((negotiatedCaps and W2wProtocol.CAP_FEC) != 0)
        )
        if (result == null) {
            scope.launch(Dispatchers.IO) {
                session.sendControl(GamingChannelNegotiator.buildDeclinedAccept())
            }
            return
        }

        val udp = result.transport
        activeUdp = udp
        _status.value = _status.value.copy(gamingMode = offer.gamingMode)
        ScreenCaptureService.updateGamingConfig(
            enabled = offer.gamingMode,
            targetFps = result.acceptedFps,
            targetBitrateKbps = offer.targetBitrateKbps,
            preferredCodec = result.selectedCodec
        )

        udpProbeJob = GamingChannelNegotiator.startAndProbe(
            scope = scope,
            udp = udp,
            timeoutMs = GamingChannelNegotiator.DEFAULT_PROBE_TIMEOUT_MS,
            beforeProbe = {
                // Synchronously flush GamingChannelAccept BEFORE starting the UDP probe timer
                // to eliminate the probe-before-accept race condition on Wi-Fi links.
                session.sendControl(result.acceptMessage)
            },
            onBinaryInput = { evt -> handleIncomingBinaryInput(evt) },
            onRttUpdatedMs = { rttMs -> _status.value = _status.value.copy(rttMs = rttMs) },
            onKeyframeRequested = {
                ScreenCaptureService.requestKeyFrameNow(appContext)
                resendCachedDisplayInfo(session)
            },
            onBitrateRecommendationBps = { bps -> ScreenCaptureService.updateLiveBitrateBps(bps) },
            onProbeFinished = { reachable ->
                if (activeUdp === udp) {
                    if (reachable) {
                        AppLogger.i("HostSession", "Gaming UDP channel verified; switching media output to W2U")
                        _status.value = _status.value.copy(udpActive = true)
                        ScreenCaptureService.requestKeyFrameNow(appContext)
                    } else {
                        AppLogger.w(
                            "HostSession",
                            "Gaming UDP probe timed out (${GamingChannelNegotiator.DEFAULT_PROBE_TIMEOUT_MS}ms); staying on TCP DirectStream"
                        )
                        closeUdpTransport()
                    }
                }
            }
        )
    }

    private fun handleIncomingBinaryInput(evt: GamingUdpProtocol.BinaryInputEvent) {
        if (!isRemoteInputAuthorized()) return
        when (evt) {
            is GamingUdpProtocol.BinaryInputEvent.MouseAbs -> {
                val action = when (evt.action) {
                    1 -> PointerAction.DOWN
                    2 -> PointerAction.UP
                    3 -> PointerAction.SCROLL
                    else -> PointerAction.MOVE
                }
                RemoteInputAccessibilityService.dispatchPointerEvent(
                    ControlMessage.PointerEvent(
                        action = action,
                        xNorm = (evt.xU16 / 65535f).coerceIn(0f, 1f),
                        yNorm = (evt.yU16 / 65535f).coerceIn(0f, 1f),
                        button = evt.button,
                        deltaY = evt.wheelV.toFloat() / 120f
                    )
                )
            }

            is GamingUdpProtocol.BinaryInputEvent.KeyScan -> {
                if (evt.pressed && evt.hidUsage == 0x29) {
                    RemoteInputAccessibilityService.dispatchNavAction(NavActionType.BACK)
                }
            }

            else -> Unit
        }
    }

    fun approvePendingRequest() {
        val pending = _status.value.pendingRequest ?: return
        val session = activeSession ?: return
        AppLogger.i("HostSession", "User tapped Allow for '${pending.controllerName}' SAS=${pending.sasCode}; preparing capture permissions")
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
                    udpActive = false,
                    gamingMode = false,
                    // Reflect real capture state once HostAudioCapture.start() succeeds
                    audioStreaming = false,
                    statusMessage = s(R.string.host_status_sharing, pending.controllerName, pending.sasCode)
                )
                updateAudioCaptureState()
                scope.launch(Dispatchers.IO) {
                    val sent = session.sendControl(
                        ControlMessage.AuthDecision(
                            accepted = true,
                            caps = W2wProtocol.localCapabilities()
                        )
                    )
                    if (!sent && activeSession === session) {
                        AppLogger.e("HostSession", "Failed to send AuthDecision(accepted=true)")
                        stopActiveSessionOnly(s(R.string.host_status_auth_send_failed))
                    } else if (sent && activeSession === session) {
                        appContext?.let { ctx ->
                            session.sendControl(DisplayCapabilitiesProvider.queryLocalDisplayCapabilities(ctx))
                        }
                    }
                }
            } else {
                AppLogger.w("HostSession", "MediaProjection denied or session closed before approval completed")
                rejectPendingRequest(s(R.string.host_status_projection_cancelled))
            }
        }

        val launchMediaProjection = {
            val requester = onNeedMediaProjectionPermission
            if (requester != null) {
                requester.invoke()
            } else {
                AppLogger.e("HostSession", "MediaProjection requester callback is not registered")
                rejectPendingRequest(s(R.string.host_status_projection_unavailable))
            }
        }

        val audioRequester = onNeedAudioPermission
        if (shouldPromptRecordAudioBeforeProjection() && audioRequester != null) {
            AppLogger.i(
                "HostSession",
                "RECORD_AUDIO not granted yet on API ${Build.VERSION.SDK_INT}; requesting before MediaProjection"
            )
            audioRequester.invoke {
                if (activeSession === session && !session.isClosed && pendingMediaProjectionCallback != null) {
                    launchMediaProjection()
                }
            }
        } else {
            launchMediaProjection()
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
                        caps = W2wProtocol.localCapabilities()
                    )
                )
                sessionToReject.close()
            }
        }
    }

    fun sendDisplayInfo(width: Int, height: Int, rotationDeg: Int) {
        if (width <= 0 || height <= 0) return
        val info = ControlMessage.DisplayInfo(
            width = width,
            height = height,
            rotationDeg = rotationDeg
        )
        lastSentDisplayInfo = info
        if (!isRemoteInputAuthorized()) return
        if ((negotiatedCaps and W2wProtocol.CAP_DISPLAY_INFO) == 0) return
        val session = activeSession ?: return
        scope.launch(Dispatchers.IO) {
            session.sendControl(info)
        }
    }

    private fun resendCachedDisplayInfo(session: P2pSession) {
        if ((negotiatedCaps and W2wProtocol.CAP_DISPLAY_INFO) == 0) return
        val info = lastSentDisplayInfo ?: return
        scope.launch(Dispatchers.IO) {
            session.sendControl(info)
        }
    }

    fun publishEncodedFrame(frame: MediaFrame): Boolean {
        if (!isRemoteInputAuthorized()) return false
        val udp = activeUdp
        val sent = if (udp != null && udp.isActiveAndVerified) {
            udp.sendMediaFrame(frame)
        } else {
            val session = activeSession ?: return false
            session.sendMediaFrame(frame)
        }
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

    /**
     * Routes outgoing real-time [AudioFrame] over encrypted `W2U` UDP (`0x07`) when active,
     * falling back transparently to TCP `"WA"` DirectStream otherwise.
     */
    fun publishAudioFrame(frame: AudioFrame): Boolean {
        if (!isRemoteInputAuthorized() || !isAudioNegotiated()) return false
        val udp = activeUdp
        return if (udp != null && udp.isActiveAndVerified) {
            udp.sendAudioFrame(frame)
        } else {
            activeSession?.sendAudioFrame(frame) ?: false
        }
    }

    private fun closeUdpTransport() {
        udpProbeJob?.cancel()
        udpProbeJob = null
        val udp = activeUdp
        activeUdp = null
        udp?.close()
        if (_status.value.udpActive) {
            _status.value = _status.value.copy(udpActive = false)
        }
    }

    fun stopAllSharingAndListening(reason: String? = null) {
        val effectiveReason = reason?.takeIf { it.isNotBlank() }
            ?: s(R.string.host_status_stopped_default)
        AppLogger.i("HostSession", "Stopping all sharing & listener: $effectiveReason")
        remoteInputAuthorized.set(false)
        RemoteInputAccessibilityService.cancelActiveGesture()
        negotiatedCaps = 0
        lastSentDisplayInfo = null
        closeUdpTransport()
        appContext?.let { ScreenCaptureService.stopSharing(it) }
        val sessionToClose = synchronized(sessionAttachLock) {
            val s = activeSession
            activeSession = null
            s
        }
        sessionJobs?.first?.cancel()
        sessionJobs?.second?.cancel()
        sessionJobs = null
        tcpAcceptor.stop()
        _status.value = HostStatusSnapshot(
            state = HostState.IDLE,
            listenPort = 0,
            statusMessage = effectiveReason
        )
        scope.launch(Dispatchers.IO) {
            sessionToClose?.sendControl(ControlMessage.Disconnect("host_stopped"))
            sessionToClose?.close()
        }
    }

    private fun stopActiveSessionOnly(reason: String, closeSessionNow: Boolean = true) {
        remoteInputAuthorized.set(false)
        RemoteInputAccessibilityService.cancelActiveGesture()
        negotiatedCaps = 0
        lastSentDisplayInfo = null
        closeUdpTransport()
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
        val port = tcpAcceptor.localPort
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
