package com.w2w.app.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.RadioButtonUnchecked
import androidx.compose.material.icons.filled.StopCircle
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.host.HostState
import com.w2w.app.host.HostStatusSnapshot
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.state.PermissionChecklistState
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen

@Composable
fun HostScreen(
    deviceName: String,
    networkProfile: LocalNetworkProfile,
    hostStatus: HostStatusSnapshot,
    localOfflineCode: String,
    permissions: PermissionChecklistState,
    onStartHost: () -> Unit,
    onStopHost: () -> Unit,
    onRefreshNetwork: () -> Unit,
    onOpenAppInfoForRestrictedSettings: () -> Unit,
    onOpenAccessibilitySettings: () -> Unit,
    onRequestNotificationPermission: () -> Unit,
    onOpenBatteryOptimizationSettings: () -> Unit,
    onShowMessage: (String) -> Unit
) {
    val context = LocalContext.current

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        item {
            Spacer(modifier = Modifier.height(8.dp))
            NetworkSummaryCard(
                deviceName = deviceName,
                profile = networkProfile,
                onRefresh = onRefreshNetwork
            )
        }

        // 蜂窝网通道提示
        networkProfile.yellowCardWarning?.let { warning ->
            item {
                DiagnosticCard(title = "蜂窝移动网被控提示", diagnostic = warning)
            }
        }

        // 正在共享时的常驻醒目红条
        if (hostStatus.state == HostState.SHARING) {
            item {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(16.dp),
                    colors = CardDefaults.cardColors(containerColor = W2wDangerRed)
                ) {
                    Column(modifier = Modifier.padding(16.dp)) {
                        Text(
                            text = "正在共享屏幕",
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.Bold,
                            color = Color.White
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Text(
                            text = "主控方：${hostStatus.activePeerName ?: "未知"} (${hostStatus.activePeerPlatform ?: "-"}) · 校验码 ${hostStatus.activeSasCode ?: "----"}",
                            style = MaterialTheme.typography.bodySmall,
                            color = Color.White.copy(alpha = 0.92f)
                        )
                        Text(
                            text = "已推流 ${hostStatus.framesSent} 帧 · RTT ${if (hostStatus.rttMs >= 0) "${hostStatus.rttMs} ms" else "--"}",
                            style = MaterialTheme.typography.labelSmall,
                            color = Color.White.copy(alpha = 0.85f)
                        )
                        Spacer(modifier = Modifier.height(12.dp))
                        Button(
                            onClick = onStopHost,
                            colors = ButtonDefaults.buttonColors(
                                containerColor = Color.White,
                                contentColor = W2wDangerRed
                            ),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Icon(Icons.Default.StopCircle, contentDescription = null)
                            Spacer(modifier = Modifier.width(6.dp))
                            Text("立即停止共享", fontWeight = FontWeight.Bold)
                        }
                    }
                }
            }
        }

        // 按需开启/关闭被控协助控制卡片
        item {
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp)
            ) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text(
                        text = "本机被控协助",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    Spacer(modifier = Modifier.height(6.dp))
                    Text(
                        text = hostStatus.statusMessage,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    Spacer(modifier = Modifier.height(12.dp))

                    if (hostStatus.state == HostState.IDLE) {
                        Button(
                            onClick = onStartHost,
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text("开启被控协助")
                        }
                    } else {
                        Button(
                            onClick = onStopHost,
                            colors = ButtonDefaults.buttonColors(containerColor = W2wDangerRed),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text("停止协助并关闭监听")
                        }
                    }

                    if (localOfflineCode.isNotBlank()) {
                        Spacer(modifier = Modifier.height(12.dp))
                        Text(
                            text = "本机离线连接码（发送给主控端）：",
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.Medium
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Surface(
                            color = MaterialTheme.colorScheme.surfaceVariant,
                            shape = RoundedCornerShape(10.dp),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Text(
                                    text = localOfflineCode,
                                    modifier = Modifier.weight(1f),
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                    fontFamily = FontFamily.Monospace,
                                    style = MaterialTheme.typography.bodySmall
                                )
                                IconButton(onClick = {
                                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                    cm?.setPrimaryClip(ClipData.newPlainText("w2w_code", localOfflineCode))
                                    onShowMessage("已复制本机连接码")
                                }) {
                                    Icon(Icons.Default.ContentCopy, contentDescription = "复制")
                                }
                            }
                        }
                    }
                }
            }
        }

        // 标准 Android 系统权限快捷配置卡片（无障碍 / Android 13+ 受限设置 / 通知与保活）
        item {
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp)
            ) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Text(
                        text = "系统权限快捷配置",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )

                    PermissionStepRow(
                        title = "1. Android 13+ 允许受限设置",
                        desc = "直接安装 APK 后若系统禁用无障碍开关，请前往「应用信息 → 右上角菜单 → 允许受限设置」。",
                        granted = permissions.accessibilityEnabled,
                        actionLabel = "打开应用信息",
                        onAction = onOpenAppInfoForRestrictedSettings
                    )

                    PermissionStepRow(
                        title = "2. 开启无障碍触控服务",
                        desc = "用于接收远端点击、滑动与返回/主页导航操作；仅在每次手动批准共享后生效。",
                        granted = permissions.accessibilityEnabled,
                        actionLabel = if (permissions.accessibilityEnabled) "已开启" else "前往开启",
                        onAction = onOpenAccessibilitySettings
                    )

                    PermissionStepRow(
                        title = "3. 通知权限与后台保活",
                        desc = "确保屏幕共享状态通知常驻显示（含一键停止按钮）且不被系统后台回收。",
                        granted = permissions.notificationGranted && permissions.batteryOptimizationIgnored,
                        actionLabel = if (!permissions.notificationGranted) "授予通知权限" else "电池优化设置",
                        onAction = {
                            if (!permissions.notificationGranted) {
                                onRequestNotificationPermission()
                            } else {
                                onOpenBatteryOptimizationSettings()
                            }
                        }
                    )
                }
            }
        }

        item { Spacer(modifier = Modifier.height(20.dp)) }
    }
}

@Composable
private fun PermissionStepRow(
    title: String,
    desc: String,
    granted: Boolean,
    actionLabel: String,
    onAction: () -> Unit
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.Top
    ) {
        Icon(
            imageVector = if (granted) Icons.Default.CheckCircle else Icons.Default.RadioButtonUnchecked,
            contentDescription = null,
            tint = if (granted) W2wSafeGreen else MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(top = 2.dp)
        )
        Spacer(modifier = Modifier.width(10.dp))
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.Medium
            )
            Text(
                text = desc,
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant
            )
            Spacer(modifier = Modifier.height(6.dp))
            OutlinedButton(onClick = onAction) {
                Text(actionLabel)
            }
        }
    }
}
