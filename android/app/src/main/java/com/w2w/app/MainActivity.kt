package com.w2w.app

import android.Manifest
import android.content.Context
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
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
import androidx.compose.material.icons.filled.Home
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import com.w2w.app.host.HostSessionController
import com.w2w.app.host.PendingAuthRequest
import com.w2w.app.state.AppTab
import com.w2w.app.state.W2wViewModel
import com.w2w.app.ui.HomeScreen
import com.w2w.app.ui.HostScreen
import com.w2w.app.ui.ViewerScreen
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen
import com.w2w.app.ui.theme.W2wTheme

class MainActivity : ComponentActivity() {

    private val viewModel: W2wViewModel by viewModels()

    private val mediaProjectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        HostSessionController.onMediaProjectionResult(this, result.resultCode, result.data)
    }

    private val notificationPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) {
        viewModel.refreshEnvironment()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()

        HostSessionController.attachContext(this)
        HostSessionController.registerMediaProjectionRequester {
            runOnUiThread {
                val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                mediaProjectionLauncher.launch(pm.createScreenCaptureIntent())
            }
        }

        setContent {
            W2wTheme {
                W2wRootContent(
                    viewModel = viewModel,
                    onOpenAppInfo = { openAppDetailsSettings() },
                    onOpenAccessibility = { openAccessibilitySettings() },
                    onRequestNotification = { requestNotificationPermissionIfNeeded() },
                    onOpenBatterySettings = { openBatteryOptimizationSettings() }
                )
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
            viewModel.showToast("当前系统版本无需额外申请通知权限")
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
    onOpenAppInfo: () -> Unit,
    onOpenAccessibility: () -> Unit,
    onRequestNotification: () -> Unit,
    onOpenBatterySettings: () -> Unit
) {
    val selectedTab by viewModel.selectedTab.collectAsState()
    val networkProfile by viewModel.networkProfile.collectAsState()
    val peers by viewModel.discoveredPeers.collectAsState()
    val hostStatus by viewModel.hostStatus.collectAsState()
    val controllerStatus by viewModel.controllerStatus.collectAsState()
    val permissions by viewModel.permissions.collectAsState()
    val localOfflineCode by viewModel.localOfflineCode.collectAsState()
    val inputMode by viewModel.inputMode.collectAsState()
    val toastMessage by viewModel.toastMessage.collectAsState()

    val snackbarHostState = remember { SnackbarHostState() }

    LaunchedEffect(toastMessage) {
        toastMessage?.let { msg ->
            snackbarHostState.showSnackbar(msg)
            viewModel.clearToast()
        }
    }

    val isFullScreenViewer = selectedTab == AppTab.VIEWER

    Scaffold(
        snackbarHost = { SnackbarHost(snackbarHostState) },
        topBar = {
            if (!isFullScreenViewer) {
                TopAppBar(
                    title = {
                        Text(
                            text = when (selectedTab) {
                                AppTab.HOME -> "w2w · 连接与发现"
                                AppTab.HOST -> "w2w · 被控协助"
                                AppTab.VIEWER -> "w2w · 远程控制"
                            },
                            fontWeight = FontWeight.Bold
                        )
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
                        label = { Text("连接发现") }
                    )
                    NavigationBarItem(
                        selected = selectedTab == AppTab.HOST,
                        onClick = { viewModel.selectTab(AppTab.HOST) },
                        icon = { Icon(Icons.AutoMirrored.Filled.ScreenShare, contentDescription = null) },
                        label = { Text("被控协助") }
                    )
                    NavigationBarItem(
                        selected = selectedTab == AppTab.VIEWER,
                        onClick = { viewModel.selectTab(AppTab.VIEWER) },
                        icon = { Icon(Icons.Default.CastConnected, contentDescription = null) },
                        label = { Text("观看控制") }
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
                    onDisconnect = { viewModel.disconnectController() }
                )
            }
        }
    }

    // 全局标准连接确认弹窗（核对 4 位校验码后允许或拒绝）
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
    AlertDialog(
        onDismissRequest = { /* 必须明确选择允许或拒绝 */ },
        properties = DialogProperties(
            dismissOnBackPress = false,
            dismissOnClickOutside = false
        ),
        title = {
            Text(
                text = "确认远程协助连接",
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
                    text = "来源地址：${request.remoteAddress}",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
                Spacer(modifier = Modifier.height(14.dp))
                Text(
                    text = "请与主控端核对 4 位连接校验码",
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
                    Text("拒绝")
                }
                Button(
                    onClick = onApprove,
                    colors = ButtonDefaults.buttonColors(containerColor = W2wSafeGreen)
                ) {
                    Text("允许本次连接")
                }
            }
        }
    )
}
