package com.w2w.app

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.LocalActivityResultRegistryOwner
import androidx.activity.compose.LocalOnBackPressedDispatcherOwner
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ScreenShare
import androidx.compose.material.icons.filled.CastConnected
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import com.w2w.app.host.HostSessionController
import com.w2w.app.host.PendingAuthRequest
import com.w2w.app.i18n.AppLanguage
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.i18n.findActivity
import com.w2w.app.log.AppLogger
import com.w2w.app.state.AppTab
import com.w2w.app.state.W2wViewModel
import com.w2w.app.ui.HomeScreen
import com.w2w.app.ui.HostScreen
import com.w2w.app.ui.LogsScreen
import com.w2w.app.ui.QrScannerOverlay
import com.w2w.app.ui.ViewerScreen
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen
import com.w2w.app.ui.theme.W2wTheme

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

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        AppLogger.i("MainActivity", "onCreate (SDK=${Build.VERSION.SDK_INT}, device=${Build.MANUFACTURER} ${Build.MODEL})")

        HostSessionController.attachContext(this)
        HostSessionController.registerMediaProjectionRequester {
            runOnUiThread {
                AppLogger.i("MainActivity", "Launching system MediaProjection consent dialog")
                val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                mediaProjectionLauncher.launch(pm.createScreenCaptureIntent())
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
                    .padding(innerPadding)
            ) {
                when (selectedTab) {
                    AppTab.HOME -> HomeScreen(
                        deviceName = viewModel.localDeviceName,
                        networkProfile = networkProfile,
                        peers = peers,
                        localOfflineCode = localOfflineCode,
                        lastDiagnostic = controllerStatus.lastDiagnostic,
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
                        controllerManager = viewModel.controllerManager,
                        onToggleInputMode = { viewModel.toggleInputMode() },
                        onToggleGamingMode = { viewModel.toggleGamingMode() },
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
            onApprove = { HostSessionController.approvePendingRequest() },
            onReject = { HostSessionController.rejectPendingRequest() }
        )
    }
}

@Composable
private fun IncomingConnectionConfirmDialog(
    request: PendingAuthRequest,
    onApprove: () -> Unit,
    onReject: () -> Unit
) {
    val ctx = LocalContext.current
    AlertDialog(
        onDismissRequest = { /* Explicit Allow or Reject required */ },
        properties = DialogProperties(
            dismissOnBackPress = false,
            dismissOnClickOutside = false
        ),
        title = {
            Text(
                text = ctx.getString(R.string.confirm_dialog_title),
                fontWeight = FontWeight.Bold
            )
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                horizontalAlignment = Alignment.CenterHorizontally
            ) {
                Text(
                    text = "${request.controllerName} (${request.controllerPlatform})",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold
                )
                Text(
                    text = ctx.getString(R.string.confirm_dialog_source, request.remoteAddress),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
                Spacer(modifier = Modifier.height(14.dp))
                Text(
                    text = ctx.getString(R.string.confirm_dialog_sas_hint),
                    style = MaterialTheme.typography.labelMedium
                )
                Spacer(modifier = Modifier.height(6.dp))
                Text(
                    text = request.sasCode,
                    style = MaterialTheme.typography.displayMedium,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.ExtraBold,
                    color = MaterialTheme.colorScheme.primary
                )
            }
        },
        confirmButton = {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(
                    onClick = onReject,
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = W2wDangerRed)
                ) {
                    Text(ctx.getString(R.string.confirm_dialog_reject))
                }
                Button(
                    onClick = onApprove,
                    colors = ButtonDefaults.buttonColors(containerColor = W2wSafeGreen)
                ) {
                    Text(ctx.getString(R.string.confirm_dialog_approve))
                }
            }
        }
    )
}
