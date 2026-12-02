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
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.LanDiscoveryManager
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.OverlayScanner
import com.w2w.app.protocol.W2wProtocol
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
    VIEWER
}

enum class ControlInputMode {
    DIRECT_TOUCH,
    TOUCHPAD
}

data class PermissionChecklistState(
    val notificationGranted: Boolean = false,
    val accessibilityEnabled: Boolean = false,
    val batteryOptimizationIgnored: Boolean = false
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

    private val _toastMessage = MutableStateFlow<String?>(null)
    val toastMessage: StateFlow<String?> = _toastMessage.asStateFlow()

    init {
        discoveryManager.start(viewModelScope)
        refreshEnvironment()

        viewModelScope.launch {
            HostSessionController.status.collect { status ->
                val profile = _networkProfile.value
                val ready = status.state == HostState.LISTENING
                discoveryManager.updateLocalHostState(
                    signalPort = if (status.listenPort > 0) status.listenPort else W2wProtocol.DEFAULT_SIGNAL_PORT,
                    hostReady = ready,
                    overlayIps = profile.overlayIps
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
        val ctx = getApplication<Application>()
        LocaleHelper.saveLanguage(ctx, language)
        _appLanguage.value = language
        HostSessionController.refreshLocalizedStatus()
        controllerManager.refreshLocalizedStatus()
        refreshEnvironment()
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
        val pm = ctx.getSystemService(Context.POWER_SERVICE) as? PowerManager
        val batteryIgnored = pm?.isIgnoringBatteryOptimizations(ctx.packageName) == true

        _permissions.value = PermissionChecklistState(
            notificationGranted = notifGranted,
            accessibilityEnabled = RemoteInputAccessibilityService.isServiceEnabled(),
            batteryOptimizationIgnored = batteryIgnored
        )

        val hs = hostStatus.value
        discoveryManager.updateLocalHostState(
            signalPort = if (hs.listenPort > 0) hs.listenPort else W2wProtocol.DEFAULT_SIGNAL_PORT,
            hostReady = hs.state == HostState.LISTENING,
            overlayIps = profile.overlayIps
        )
    }

    fun startHostListeningAndGenerateCode() {
        refreshEnvironment()
        val port = HostSessionController.startListening()
        val profile = _networkProfile.value
        val candidates = buildList {
            profile.overlayIps.forEach { ip ->
                add(W2wProtocol.IceCandidateInfo(ip = ip, port = port, kind = "overlay"))
            }
            profile.lanIps.forEach { ip ->
                add(W2wProtocol.IceCandidateInfo(ip = ip, port = port, kind = "lan"))
            }
            profile.globalIpv6s.forEach { ip ->
                add(W2wProtocol.IceCandidateInfo(ip = ip, port = port, kind = "ipv6"))
            }
        }
        val signal = W2wProtocol.CompactSignal(
            role = "offer",
            sessionId = W2wProtocol.randomHex(6),
            deviceName = localDeviceName,
            platform = W2wProtocol.PLATFORM_ANDROID,
            sasNonce = W2wProtocol.randomSas4(),
            sdpMin = W2wProtocol.SdpMin(
                iceUfrag = W2wProtocol.randomHex(4),
                icePwd = W2wProtocol.randomHex(12),
                dtlsFingerprint = localPubkeyFp,
                candidates = candidates
            )
        )
        _localOfflineCode.value = W2wProtocol.encodeOfflineCode(signal)
        showToast(s(R.string.msg_host_started, port))
    }

    fun stopHostListening() {
        HostSessionController.stopAllSharingAndListening()
        _localOfflineCode.value = ""
        showToast(s(R.string.msg_host_stopped))
    }

    fun connectToDiscoveredPeer(peer: DiscoveredPeer) {
        refreshEnvironment()
        controllerManager.connectToPeer(peer, _networkProfile.value)
        _selectedTab.value = AppTab.VIEWER
    }

    fun connectWithOfflineCode(rawCode: String) {
        if (rawCode.isBlank()) {
            showToast(s(R.string.msg_enter_offline_code_first))
            return
        }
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

    override fun onCleared() {
        discoveryManager.stop()
        controllerManager.disconnect()
        super.onCleared()
    }
}
