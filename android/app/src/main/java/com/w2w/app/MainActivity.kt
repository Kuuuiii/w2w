package com.w2w.app

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.core.content.ContextCompat
import androidx.activity.ComponentActivity
import androidx.activity.compose.LocalActivityResultRegistryOwner
import androidx.activity.compose.LocalOnBackPressedDispatcherOwner
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ScaffoldDefaults
import androidx.compose.ui.graphics.Color
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ScreenShare
import androidx.compose.material.icons.filled.CastConnected
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import com.w2w.app.host.HostSessionController
import com.w2w.app.i18n.AppLanguage
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.i18n.findActivity
import com.w2w.app.log.AppLogger
import com.w2w.app.state.AppTab
import com.w2w.app.state.W2wViewModel
import com.w2w.app.ui.HostScreen
import com.w2w.app.ui.LogsScreen
import com.w2w.app.ui.QrScannerOverlay
import com.w2w.app.ui.components.IncomingConnectionConfirmDialog
import com.w2w.app.ui.home.HomeScreen
import com.w2w.app.ui.theme.W2wTheme
import com.w2w.app.ui.theme.W2wWarningAmber
import com.w2w.app.ui.viewer.ViewerScreen

class MainActivity : ComponentActivity() {

    private val viewModel: W2wViewModel by viewModels()

    private val mediaProjectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        AppLogger.i("MainActivity", "MediaProjection activity result: code=${result.resultCode}, hasData=${result.data != null}")
        HostSessionController.onMediaProjectionResult(this, result.resultCode, result.data)
    }

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        AppLogger.i("MainActivity", "Notification permission result: granted=$granted")
        viewModel.refreshEnvironment()
    }

    private var pendingAfterAudioPermission: (() -> Unit)? = null

    private val recordAudioPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        AppLogger.i("MainActivity", "RECORD_AUDIO permission result: granted=$granted")
        val continuation = pendingAfterAudioPermission
        pendingAfterAudioPermission = null
        viewModel.refreshEnvironment()
        HostSessionController.onRecordAudioPermissionResult(granted)
        if (granted) {
            HostSessionController.setLocalAudioCaptureEnabled(viewModel.audioEnabled.value)
        } else {
            viewModel.showToast(LocaleHelper.getString(this, R.string.msg_audio_perm_denied))
        }
        continuation?.invoke()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        AppLogger.i("MainActivity", "onCreate (SDK=${Build.VERSION.SDK_INT}, device=${Build.MANUFACTURER} ${Build.MODEL})")

        HostSessionController.attachContext(this)
        HostSessionController.registerAudioPermissionRequester { onComplete ->
            runOnUiThread {
                val alreadyGranted = ContextCompat.checkSelfPermission(
                    this,
                    Manifest.permission.RECORD_AUDIO
                ) == PackageManager.PERMISSION_GRANTED
                if (alreadyGranted || Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                    onComplete()
                } else {
                    AppLogger.i("MainActivity", "Auto-requesting RECORD_AUDIO before MediaProjection consent")
                    pendingAfterAudioPermission = onComplete
                    recordAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
                }
            }
        }
        HostSessionController.registerMediaProjectionRequester {
            runOnUiThread {
                val useDefaultDisplayConfig = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                AppLogger.i(
                    "MainActivity",
                    "Launching system MediaProjection consent dialog (defaultDisplayConfig=$useDefaultDisplayConfig)"
                )
                val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                val captureIntent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                    pm.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
                } else {
                    pm.createScreenCaptureIntent()
                }
                mediaProjectionLauncher.launch(captureIntent)
            }
        }

        setContent {
            val appLanguage by viewModel.appLanguage.collectAsState()
            val baseContext = LocalContext.current
            val baseConfig = LocalConfiguration.current
            val localizedContext = remember(baseContext, baseConfig, appLanguage) {
                LocaleHelper.localizedContext(baseContext, appLanguage)
            }
            CompositionLocalProvider(
                LocalContext provides localizedContext,
                LocalConfiguration provides localizedContext.resources.configuration,
                LocalActivityResultRegistryOwner provides this@MainActivity,
                LocalOnBackPressedDispatcherOwner provides this@MainActivity
            ) {
                W2wTheme {
                    W2wRootContent(
                        viewModel = viewModel,
                        appLanguage = appLanguage,
                        onSelectLanguage = { viewModel.setAppLanguage(it) },
                        onOpenAppInfo = { openAppDetailsSettings() },
                        onOpenAccessibility = { openAccessibilitySettings() },
                        onRequestNotification = { requestNotificationPermissionIfNeeded() },
                        onRequestRecordAudio = { requestRecordAudioPermission() },
                        onOpenBatterySettings = { openBatteryOptimizationSettings() }
                    )
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        viewModel.refreshEnvironment()
    }

    override fun onDestroy() {
        pendingAfterAudioPermission = null
        HostSessionController.unregisterAudioPermissionRequester()
        HostSessionController.unregisterMediaProjectionRequester()
        super.onDestroy()
    }

    private fun openAppDetailsSettings() {
        runCatching {
            val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                data = Uri.fromParts("package", packageName, null)
            }
            startActivity(intent)
        }
    }

    private fun openAccessibilitySettings() {
        runCatching {
            startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
        }
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            viewModel.showToast(LocaleHelper.getString(this, R.string.msg_notif_not_needed))
        }
    }

    private fun requestRecordAudioPermission() {
        recordAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
    }

    private fun openBatteryOptimizationSettings() {
        runCatching {
            val intent = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
            startActivity(intent)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun W2wRootContent(
    viewModel: W2wViewModel,
    appLanguage: AppLanguage,
    onSelectLanguage: (AppLanguage) -> Unit,
    onOpenAppInfo: () -> Unit,
    onOpenAccessibility: () -> Unit,
    onRequestNotification: () -> Unit,
    onRequestRecordAudio: () -> Unit,
    onOpenBatterySettings: () -> Unit
) {
    val ctx = LocalContext.current
    val selectedTab by viewModel.selectedTab.collectAsState()
    val networkProfile by viewModel.networkProfile.collectAsState()
    val peers by viewModel.discoveredPeers.collectAsState()
    val hostStatus by viewModel.hostStatus.collectAsState()
    val controllerStatus by viewModel.controllerStatus.collectAsState()
    val permissions by viewModel.permissions.collectAsState()
    val localOfflineCode by viewModel.localOfflineCode.collectAsState()
    val inputMode by viewModel.inputMode.collectAsState()
    val privacyMaskEnabled by viewModel.privacyMaskEnabled.collectAsState()
    val audioCaptureEnabled by viewModel.audioEnabled.collectAsState()
    val toastMessage by viewModel.toastMessage.collectAsState()
    val logEntries by viewModel.logEntries.collectAsState()

    val snackbarHostState = remember { SnackbarHostState() }
    var langMenuExpanded by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }

    LaunchedEffect(toastMessage) {
        toastMessage?.let { msg ->
            snackbarHostState.showSnackbar(msg)
            viewModel.clearToast()
        }
    }

    LaunchedEffect(selectedTab) {
        if (selectedTab != AppTab.VIEWER) {
            ctx.findActivity()?.let { activity ->
                if (activity.requestedOrientation != ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED) {
                    activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                }
            }
        }
    }

    val isFullScreenViewer = selectedTab == AppTab.VIEWER

    Box(modifier = Modifier.fillMaxSize()) {
        Scaffold(
            contentWindowInsets = if (isFullScreenViewer) {
                WindowInsets(0, 0, 0, 0)
            } else {
                ScaffoldDefaults.contentWindowInsets
            },
            containerColor = if (isFullScreenViewer) {
                Color.Black
            } else {
                MaterialTheme.colorScheme.background
            },
            snackbarHost = { SnackbarHost(snackbarHostState) },
            topBar = {
                if (!isFullScreenViewer) {
                    TopAppBar(
                        title = {
                            Text(
                                text = when (selectedTab) {
                                    AppTab.HOME -> ctx.getString(R.string.topbar_home)
                                    AppTab.HOST -> ctx.getString(R.string.topbar_host)
                                    AppTab.VIEWER -> ctx.getString(R.string.topbar_viewer)
                                    AppTab.LOGS -> ctx.getString(R.string.topbar_logs)
                                },
                                fontWeight = FontWeight.Bold
                            )
                        },
                        actions = {
                            // 1-tap Streamer Privacy Mask toggle
                            IconButton(onClick = { viewModel.togglePrivacyMask() }) {
                                Icon(
                                    imageVector = if (privacyMaskEnabled) {
                                        Icons.Default.VisibilityOff
                                    } else {
                                        Icons.Default.Visibility
                                    },
                                    contentDescription = ctx.getString(
                                        if (privacyMaskEnabled) R.string.cd_privacy_mask_on else R.string.cd_privacy_mask_off
                                    ),
                                    tint = if (privacyMaskEnabled) W2wWarningAmber else LocalContentColor.current
                                )
                            }

                            Box {
                                IconButton(onClick = { langMenuExpanded = true }) {
                                    Icon(
                                        imageVector = Icons.Default.Language,
                                        contentDescription = ctx.getString(R.string.cd_language_switch)
                                    )
                                }
                                DropdownMenu(
                                    expanded = langMenuExpanded,
                                    onDismissRequest = { langMenuExpanded = false }
                                ) {
                                    val options = listOf(
                                        AppLanguage.SYSTEM to ctx.getString(R.string.lang_system),
                                        AppLanguage.EN to ctx.getString(R.string.lang_en),
                                        AppLanguage.ZH to ctx.getString(R.string.lang_zh),
                                        AppLanguage.JA to ctx.getString(R.string.lang_ja)
                                    )
                                    options.forEach { (lang, label) ->
                                        DropdownMenuItem(
                                            text = { Text(label) },
                                            trailingIcon = if (appLanguage == lang) {
                                                { Icon(Icons.Default.Check, contentDescription = null) }
                                            } else {
                                                null
                                            },
                                            onClick = {
                                                langMenuExpanded = false
                                                onSelectLanguage(lang)
                                            }
                                        )
                                    }
                                }
                            }
                        }
                    )
                }
            },
            bottomBar = {
                if (!isFullScreenViewer) {
                    NavigationBar {
                        NavigationBarItem(
                            selected = selectedTab == AppTab.HOME,
                            onClick = { viewModel.selectTab(AppTab.HOME) },
                            icon = { Icon(Icons.Default.Home, contentDescription = null) },
                            label = { Text(ctx.getString(R.string.nav_home)) }
                        )
                        NavigationBarItem(
                            selected = selectedTab == AppTab.HOST,
                            onClick = { viewModel.selectTab(AppTab.HOST) },
                            icon = { Icon(Icons.AutoMirrored.Filled.ScreenShare, contentDescription = null) },
                            label = { Text(ctx.getString(R.string.nav_host)) }
                        )
                        NavigationBarItem(
                            selected = selectedTab == AppTab.VIEWER,
                            onClick = { viewModel.selectTab(AppTab.VIEWER) },
                            icon = { Icon(Icons.Default.CastConnected, contentDescription = null) },
                            label = { Text(ctx.getString(R.string.nav_viewer)) }
                        )
                        NavigationBarItem(
                            selected = selectedTab == AppTab.LOGS,
                            onClick = { viewModel.selectTab(AppTab.LOGS) },
                            icon = { Icon(Icons.Default.Terminal, contentDescription = null) },
                            label = { Text(ctx.getString(R.string.nav_logs)) }
                        )
                    }
                }
            }
        ) { innerPadding ->
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .then(
                        if (isFullScreenViewer) {
                            Modifier
                        } else {
                            Modifier
                                .padding(innerPadding)
                                .consumeWindowInsets(innerPadding)
                        }
                    )
            ) {
                when (selectedTab) {
                    AppTab.HOME -> HomeScreen(
                        deviceName = viewModel.localDeviceName,
                        networkProfile = networkProfile,
                        peers = peers,
                        localOfflineCode = localOfflineCode,
                        lastDiagnostic = controllerStatus.lastDiagnostic,
                        privacyMaskEnabled = privacyMaskEnabled,
                        onRefreshNetwork = { viewModel.refreshEnvironment() },
                        onOpenQrScanner = { showQrScanner = true },
                        onConnectDirectLan = { viewModel.connectDirectLan(it) },
                        onConnectDirectIpv6 = { viewModel.connectDirectIpv6(it) },
                        onConnectPeer = { viewModel.connectToDiscoveredPeer(it) },
                        onConnectOfflineCode = { viewModel.connectWithOfflineCode(it) },
                        onGenerateMyOfflineCode = { viewModel.startHostListeningAndGenerateCode() },
                        onShowMessage = { viewModel.showToast(it) }
                    )

                    AppTab.HOST -> HostScreen(
                        deviceName = viewModel.localDeviceName,
                        networkProfile = networkProfile,
                        hostStatus = hostStatus,
                        localOfflineCode = localOfflineCode,
                        permissions = permissions,
                        privacyMaskEnabled = privacyMaskEnabled,
                        audioCaptureEnabled = audioCaptureEnabled,
                        onToggleAudioCapture = { viewModel.setHostAudioCaptureEnabled(it) },
                        onRequestAudioPermission = onRequestRecordAudio,
                        onStartHost = { viewModel.startHostListeningAndGenerateCode() },
                        onStopHost = { viewModel.stopHostListening() },
                        onRefreshNetwork = { viewModel.refreshEnvironment() },
                        onOpenAppInfoForRestrictedSettings = onOpenAppInfo,
                        onOpenAccessibilitySettings = onOpenAccessibility,
                        onRequestNotificationPermission = onRequestNotification,
                        onOpenBatteryOptimizationSettings = onOpenBatterySettings,
                        onShowMessage = { viewModel.showToast(it) }
                    )

                    AppTab.VIEWER -> ViewerScreen(
                        snapshot = controllerStatus,
                        inputMode = inputMode,
                        privacyMaskEnabled = privacyMaskEnabled,
                        controllerManager = viewModel.controllerManager,
                        onToggleInputMode = { viewModel.toggleInputMode() },
                        onToggleGamingMode = { viewModel.toggleGamingMode() },
                        onToggleAudio = { viewModel.toggleViewerAudio() },
                        onDisconnect = { viewModel.disconnectController() }
                    )

                    AppTab.LOGS -> LogsScreen(
                        entries = logEntries,
                        onClearLogs = { viewModel.clearLogs() },
                        onExportText = { minLevel, query -> viewModel.exportLogsText(minLevel, query) },
                        onShowMessage = { viewModel.showToast(it) }
                    )
                }
            }
        }

        if (showQrScanner) {
            QrScannerOverlay(
                onQrScanned = { payload ->
                    showQrScanner = false
                    viewModel.connectFromQrPayload(payload)
                },
                onDismiss = { showQrScanner = false }
            )
        }
    }

    hostStatus.pendingRequest?.let { pending ->
        IncomingConnectionConfirmDialog(
            request = pending,
            privacyMaskEnabled = privacyMaskEnabled,
            onApprove = { HostSessionController.approvePendingRequest() },
            onReject = { HostSessionController.rejectPendingRequest() }
        )
    }
}
