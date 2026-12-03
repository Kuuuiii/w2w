package com.w2w.app.state

import android.Manifest
import android.app.Application
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.PowerManager
import androidx.annotation.StringRes
import androidx.core.content.ContextCompat
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.w2w.app.R
import com.w2w.app.controller.ControllerConnState
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.controller.ControllerSessionSnapshot
import com.w2w.app.host.HostSessionController
import com.w2w.app.host.HostState
import com.w2w.app.host.HostStatusSnapshot
import com.w2w.app.host.RemoteInputAccessibilityService
import com.w2w.app.i18n.AppLanguage
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.log.LogEntry
import com.w2w.app.log.LogLevel
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.LanDiscoveryManager
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.OverlayScanner
import com.w2w.app.protocol.CompactSignal
import com.w2w.app.protocol.IceCandidateInfo
import com.w2w.app.protocol.SdpMin
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.qr.ParsedDirectTarget
import com.w2w.app.qr.QrTools
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

enum class AppTab {
    HOME,
    HOST,
    VIEWER,
    LOGS
}

enum class ControlInputMode {
    DIRECT_TOUCH,
    TOUCHPAD
}

data class PermissionChecklistState(
    val notificationGranted: Boolean = false,
    val accessibilityEnabled: Boolean = false,
    val batteryOptimizationIgnored: Boolean = false,
    val recordAudioGranted: Boolean = false
)

class W2wViewModel(application: Application) : AndroidViewModel(application) {
    private val prefs = application.getSharedPreferences("w2w_prefs", Context.MODE_PRIVATE)

    val localDeviceId: String = prefs.getString("device_id", null)
        ?: W2wProtocol.randomHex(8).also { prefs.edit().putString("device_id", it).apply() }

    val localDeviceName: String = prefs.getString("device_name", null)
        ?: "${Build.MANUFACTURER} ${Build.MODEL}".trim()
            .ifBlank { LocaleHelper.getString(application, R.string.device_default_name) }

    val localPubkeyFp: String = prefs.getString("pubkey_fp", null)
        ?: W2wProtocol.randomHex(16).also { prefs.edit().putString("pubkey_fp", it).apply() }

    private val discoveryManager = LanDiscoveryManager(
        context = application,
        localDeviceId = localDeviceId,
        localDeviceName = localDeviceName,
        pubkeyFp = localPubkeyFp
    )

    val controllerManager = ControllerSessionManager(application, localDeviceName)

    val discoveredPeers: StateFlow<List<DiscoveredPeer>> = discoveryManager.peers
    val hostStatus: StateFlow<HostStatusSnapshot> = HostSessionController.status
    val controllerStatus: StateFlow<ControllerSessionSnapshot> = controllerManager.snapshot
    val logEntries: StateFlow<List<LogEntry>> = AppLogger.entries

    private val _appLanguage = MutableStateFlow(LocaleHelper.loadSavedLanguage(application))
    val appLanguage: StateFlow<AppLanguage> = _appLanguage.asStateFlow()

    private val _selectedTab = MutableStateFlow(AppTab.HOME)
    val selectedTab: StateFlow<AppTab> = _selectedTab.asStateFlow()

    private val _networkProfile = MutableStateFlow(OverlayScanner.scan(application))
    val networkProfile: StateFlow<LocalNetworkProfile> = _networkProfile.asStateFlow()

    private val _permissions = MutableStateFlow(PermissionChecklistState())
    val permissions: StateFlow<PermissionChecklistState> = _permissions.asStateFlow()

    private val _localOfflineCode = MutableStateFlow("")
    val localOfflineCode: StateFlow<String> = _localOfflineCode.asStateFlow()

    private val _inputMode = MutableStateFlow(ControlInputMode.DIRECT_TOUCH)
    val inputMode: StateFlow<ControlInputMode> = _inputMode.asStateFlow()

    private val _privacyMaskEnabled = MutableStateFlow(
        prefs.getBoolean(KEY_PRIVACY_MASK, false)
    )
    val privacyMaskEnabled: StateFlow<Boolean> = _privacyMaskEnabled.asStateFlow()

    private val _audioEnabled = MutableStateFlow(
        prefs.getBoolean(KEY_HOST_AUDIO_CAPTURE, true)
    )
    val audioEnabled: StateFlow<Boolean> = _audioEnabled.asStateFlow()

    private val _toastMessage = MutableStateFlow<String?>(null)
    val toastMessage: StateFlow<String?> = _toastMessage.asStateFlow()

    init {
        AppLogger.i("ViewModel", "W2wViewModel initialized (device='$localDeviceName', id=$localDeviceId)")
        HostSessionController.setLocalAudioCaptureEnabled(_audioEnabled.value)
        discoveryManager.start(viewModelScope)
        refreshEnvironment()

        viewModelScope.launch {
            HostSessionController.status.collect { status ->
                val profile = _networkProfile.value
                val ready = status.state == HostState.LISTENING
                discoveryManager.updateLocalHostState(
                    signalPort = if (status.listenPort > 0) status.listenPort else W2wProtocol.DEFAULT_SIGNAL_PORT,
                    hostReady = ready,
                    overlayIps = profile.overlayIps,
                    wiredUsbIps = profile.wiredUsbIps
                )
                if (status.state == HostState.IDLE) {
                    _localOfflineCode.value = ""
                }
            }
        }

        viewModelScope.launch(Dispatchers.IO) {
            while (isActive) {
                refreshEnvironment()
                delay(5000L)
            }
        }
    }

    private fun s(@StringRes resId: Int, vararg args: Any): String =
        LocaleHelper.getString(getApplication(), resId, *args)

    fun setAppLanguage(language: AppLanguage) {
        if (_appLanguage.value == language) return
        AppLogger.i("ViewModel", "Switching language: ${_appLanguage.value.code} -> ${language.code}")
        val ctx = getApplication<Application>()
        LocaleHelper.saveLanguage(ctx, language)
        _appLanguage.value = language
        HostSessionController.refreshLocalizedStatus()
        controllerManager.refreshLocalizedStatus()
        refreshEnvironment()
    }

    fun togglePrivacyMask() {
        setPrivacyMaskEnabled(!_privacyMaskEnabled.value)
    }

    fun setPrivacyMaskEnabled(enabled: Boolean) {
        if (_privacyMaskEnabled.value == enabled) return
        _privacyMaskEnabled.value = enabled
        prefs.edit().putBoolean(KEY_PRIVACY_MASK, enabled).apply()
        AppLogger.i("ViewModel", "Privacy Mask Mode set to $enabled")
        showToast(
            s(if (enabled) R.string.msg_privacy_mask_enabled else R.string.msg_privacy_mask_disabled)
        )
    }

    fun setHostAudioCaptureEnabled(enabled: Boolean) {
        _audioEnabled.value = enabled
        prefs.edit().putBoolean(KEY_HOST_AUDIO_CAPTURE, enabled).apply()
        HostSessionController.setLocalAudioCaptureEnabled(enabled)
        AppLogger.i("ViewModel", "Host system audio capture set to $enabled")
    }

    fun toggleViewerAudio() {
        controllerManager.toggleAudio()
    }

    fun selectTab(tab: AppTab) {
        _selectedTab.value = tab
    }

    fun toggleInputMode() {
        _inputMode.value = if (_inputMode.value == ControlInputMode.DIRECT_TOUCH) {
            ControlInputMode.TOUCHPAD
        } else {
            ControlInputMode.DIRECT_TOUCH
        }
    }

    fun toggleGamingMode() {
        controllerManager.toggleGamingMode()
    }

    fun clearToast() {
        _toastMessage.value = null
    }

    fun showToast(msg: String) {
        _toastMessage.value = msg
    }

    fun refreshEnvironment() {
        val ctx = getApplication<Application>()
        val profile = OverlayScanner.scan(ctx)
        _networkProfile.value = profile

        val notifGranted = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ContextCompat.checkSelfPermission(
                ctx,
                Manifest.permission.POST_NOTIFICATIONS
            ) == PackageManager.PERMISSION_GRANTED
        } else {
            true
        }
        val audioGranted = ContextCompat.checkSelfPermission(
            ctx,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        val pm = ctx.getSystemService(Context.POWER_SERVICE) as? PowerManager
        val batteryIgnored = pm?.isIgnoringBatteryOptimizations(ctx.packageName) == true

        _permissions.value = PermissionChecklistState(
            notificationGranted = notifGranted,
            accessibilityEnabled = RemoteInputAccessibilityService.isServiceEnabled(),
            batteryOptimizationIgnored = batteryIgnored,
            recordAudioGranted = audioGranted
        )

        val hs = hostStatus.value
        discoveryManager.updateLocalHostState(
            signalPort = if (hs.listenPort > 0) hs.listenPort else W2wProtocol.DEFAULT_SIGNAL_PORT,
            hostReady = hs.state == HostState.LISTENING,
            overlayIps = profile.overlayIps,
            wiredUsbIps = profile.wiredUsbIps
        )
    }

    fun startHostListeningAndGenerateCode() {
        refreshEnvironment()
        val port = HostSessionController.startListening()
        val profile = _networkProfile.value
        val candidates = buildList {
            profile.wiredUsbIps.take(2).forEach { ip ->
                add(IceCandidateInfo(ip = ip, port = port, kind = "usb"))
            }
            profile.overlayIps.take(2).forEach { ip ->
                add(IceCandidateInfo(ip = ip, port = port, kind = "overlay"))
            }
            profile.lanIps.take(2).forEach { ip ->
                add(IceCandidateInfo(ip = ip, port = port, kind = "lan"))
            }
            profile.globalIpv6s.take(2).forEach { ip ->
                add(IceCandidateInfo(ip = ip, port = port, kind = "ipv6"))
            }
        }
        val signal = CompactSignal(
            role = "offer",
            sessionId = "h${W2wProtocol.randomHex(3)}",
            deviceName = localDeviceName,
            platform = W2wProtocol.PLATFORM_ANDROID,
            sasNonce = W2wProtocol.randomSas4(),
            sdpMin = SdpMin(
                iceUfrag = "",
                icePwd = "",
                dtlsFingerprint = "",
                candidates = candidates
            )
        )
        _localOfflineCode.value = W2wProtocol.encodeOfflineCode(signal)
        AppLogger.i(
            "ViewModel",
            "Host listening on port $port with ${candidates.size} candidates " +
                "(overlay=${profile.overlayIps.size}, lan=${profile.lanIps.size}, ipv6=${profile.globalIpv6s.size})"
        )
        showToast(s(R.string.msg_host_started, port))
    }

    fun stopHostListening() {
        AppLogger.i("ViewModel", "User requested stop host listening")
        HostSessionController.stopAllSharingAndListening()
        _localOfflineCode.value = ""
        showToast(s(R.string.msg_host_stopped))
    }

    fun connectToDiscoveredPeer(peer: DiscoveredPeer) {
        refreshEnvironment()
        controllerManager.connectToPeer(peer, _networkProfile.value)
        _selectedTab.value = AppTab.VIEWER
    }

    fun connectDirectLan(rawInput: String) {
        val trimmed = rawInput.trim()
        if (trimmed.isEmpty()) {
            showToast(s(R.string.msg_enter_lan_ip_first))
            return
        }
        val parsed = QrTools.parseDirectTarget(trimmed).getOrNull()
        if (parsed is ParsedDirectTarget.DirectAddress && !parsed.host.contains(':')) {
            AppLogger.i("ViewModel", "Direct LAN connect requested: ${parsed.host}:${parsed.port} (${parsed.kind})")
            refreshEnvironment()
            controllerManager.connectDirectAddress(
                host = parsed.host,
                port = parsed.port,
                kind = parsed.kind,
                localProfile = _networkProfile.value
            )
            _selectedTab.value = AppTab.VIEWER
        } else {
            AppLogger.w("ViewModel", "Invalid direct LAN IP input: '$trimmed'")
            showToast(s(R.string.msg_invalid_lan_ip))
        }
    }

    fun connectDirectIpv6(rawInput: String) {
        val trimmed = rawInput.trim()
        if (trimmed.isEmpty()) {
            showToast(s(R.string.msg_enter_ipv6_first))
            return
        }
        val parsed = QrTools.parseDirectTarget(trimmed).getOrNull()
        if (parsed is ParsedDirectTarget.DirectAddress && parsed.host.contains(':')) {
            AppLogger.i("ViewModel", "Direct IPv6 connect requested: [${parsed.host}]:${parsed.port} (${parsed.kind})")
            refreshEnvironment()
            controllerManager.connectDirectAddress(
                host = parsed.host,
                port = parsed.port,
                kind = parsed.kind,
                localProfile = _networkProfile.value
            )
            _selectedTab.value = AppTab.VIEWER
        } else {
            AppLogger.w("ViewModel", "Invalid direct IPv6 input: '$trimmed'")
            showToast(s(R.string.msg_invalid_ipv6))
        }
    }

    fun connectFromQrPayload(rawPayload: String) {
        val trimmed = rawPayload.trim()
        AppLogger.i("ViewModel", "QR payload scanned (${trimmed.length} chars)")
        val parsed = QrTools.parseDirectTarget(trimmed).getOrElse { err ->
            AppLogger.w("ViewModel", "Unsupported QR payload: ${err.message}")
            showToast(s(R.string.msg_qr_unsupported))
            return
        }
        when (parsed) {
            is ParsedDirectTarget.OfflineCode -> {
                AppLogger.i("ViewModel", "QR resolved to offline code")
                connectWithOfflineCode(parsed.code)
            }
            is ParsedDirectTarget.DirectAddress -> {
                AppLogger.i("ViewModel", "QR resolved to direct address ${parsed.host}:${parsed.port} (${parsed.kind})")
                refreshEnvironment()
                controllerManager.connectDirectAddress(
                    host = parsed.host,
                    port = parsed.port,
                    kind = parsed.kind,
                    localProfile = _networkProfile.value
                )
                _selectedTab.value = AppTab.VIEWER
            }
        }
    }

    fun connectWithOfflineCode(rawCode: String) {
        if (rawCode.isBlank()) {
            showToast(s(R.string.msg_enter_offline_code_first))
            return
        }
        AppLogger.i("ViewModel", "Offline code connect requested (${rawCode.trim().length} chars)")
        refreshEnvironment()
        controllerManager.connectWithOfflineCode(rawCode, _networkProfile.value)
        if (controllerManager.snapshot.value.state != ControllerConnState.DISCONNECTED) {
            _selectedTab.value = AppTab.VIEWER
        }
    }

    fun disconnectController() {
        controllerManager.disconnect()
        _selectedTab.value = AppTab.HOME
    }

    fun clearLogs() {
        AppLogger.clear()
        showToast(s(R.string.msg_logs_cleared))
    }

    fun exportLogsText(minLevel: LogLevel? = null, query: String? = null): String =
        AppLogger.exportText(minLevel, query)

    override fun onCleared() {
        discoveryManager.stop()
        controllerManager.shutdown()
        super.onCleared()
    }

    companion object {
        private const val KEY_PRIVACY_MASK = "privacy_mask_enabled"
        private const val KEY_HOST_AUDIO_CAPTURE = "host_audio_capture_enabled"
    }
}
