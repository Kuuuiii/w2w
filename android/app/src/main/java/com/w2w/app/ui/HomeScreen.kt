package com.w2w.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.DesktopMac
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.PhoneAndroid
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.protocol.W2wNative
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.protocol.W2wProtocol.DiagnosticSeverity
import com.w2w.app.protocol.W2wProtocol.DiagnosticTriplet
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen
import com.w2w.app.ui.theme.W2wWarningAmber
import com.w2w.app.ui.theme.W2wWarningBgLight

@Composable
fun HomeScreen(
    deviceName: String,
    networkProfile: LocalNetworkProfile,
    peers: List<DiscoveredPeer>,
    localOfflineCode: String,
    lastDiagnostic: DiagnosticTriplet?,
    onRefreshNetwork: () -> Unit,
    onConnectPeer: (DiscoveredPeer) -> Unit,
    onConnectOfflineCode: (String) -> Unit,
    onGenerateMyOfflineCode: () -> Unit,
    onShowMessage: (String) -> Unit
) {
    val context = LocalContext.current
    var remoteCodeInput by rememberSaveable { mutableStateOf("") }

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

        // 蜂窝网且无 Overlay 黄牌提示条
        networkProfile.yellowCardWarning?.let { warning ->
            item {
                DiagnosticCard(title = "移动网络通道提示", diagnostic = warning)
            }
        }

        // 最近连接诊断三元组
        if (lastDiagnostic != null) {
            item {
                DiagnosticCard(title = "连接诊断详情", diagnostic = lastDiagnostic)
            }
        }

        // 离线连接码区
        item {
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp)
            ) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text(
                        text = "离线连接码（无服务器跨网直连）",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    Spacer(modifier = Modifier.height(6.dp))
                    Text(
                        text = "粘贴对端提供的 w2w1: 连接码即可直连，或生成本机连接码分享给主控端。",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    Spacer(modifier = Modifier.height(10.dp))
                    OutlinedTextField(
                        value = remoteCodeInput,
                        onValueChange = { remoteCodeInput = it },
                        modifier = Modifier.fillMaxWidth(),
                        label = { Text("输入或粘贴 w2w1:... 连接码") },
                        singleLine = true,
                        trailingIcon = {
                            IconButton(onClick = {
                                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                val text = cm?.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString().orEmpty()
                                if (text.isNotBlank()) {
                                    remoteCodeInput = text.trim()
                                } else {
                                    onShowMessage("剪贴板为空")
                                }
                            }) {
                                Icon(Icons.Default.ContentPaste, contentDescription = "粘贴")
                            }
                        }
                    )
                    Spacer(modifier = Modifier.height(10.dp))
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Button(
                            onClick = { onConnectOfflineCode(remoteCodeInput) },
                            modifier = Modifier.weight(1f)
                        ) {
                            Text("连接对端")
                        }
                        FilledTonalButton(
                            onClick = onGenerateMyOfflineCode,
                            modifier = Modifier.weight(1f)
                        ) {
                            Text("生成本机码")
                        }
                    }

                    if (localOfflineCode.isNotBlank()) {
                        Spacer(modifier = Modifier.height(10.dp))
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
                                    onShowMessage("已复制本机离线连接码")
                                }) {
                                    Icon(Icons.Default.ContentCopy, contentDescription = "复制")
                                }
                            }
                        }
                    }
                }
            }
        }

        // 局域网 / Overlay 自动发现设备列表
        item {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween
            ) {
                Text(
                    text = "附近与 Overlay 发现的设备 (${peers.size})",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold
                )
                Text(
                    text = "UDP 47820",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
        }

        if (peers.isEmpty()) {
            item {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(16.dp),
                    colors = CardDefaults.cardColors(
                        containerColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.45f)
                    )
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(24.dp),
                        horizontalAlignment = Alignment.CenterHorizontally
                    ) {
                        Icon(
                            imageVector = Icons.Default.Devices,
                            contentDescription = null,
                            modifier = Modifier.size(36.dp),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        Spacer(modifier = Modifier.height(8.dp))
                        Text(
                            text = "暂未发现同局域网或 Overlay 设备",
                            style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.Medium
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Text(
                            text = "在另一台 Windows / macOS / Linux / Android 设备打开 w2w 后将自动出现在此列表。",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            }
        } else {
            items(peers, key = { it.deviceId }) { peer ->
                PeerDeviceCard(peer = peer, onConnect = { onConnectPeer(peer) })
            }
        }

        item { Spacer(modifier = Modifier.height(20.dp)) }
    }
}

@Composable
fun NetworkSummaryCard(
    deviceName: String,
    profile: LocalNetworkProfile,
    onRefresh: () -> Unit
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = deviceName,
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.Bold
                )
                Spacer(modifier = Modifier.height(4.dp))
                Text(
                    text = profile.summaryLabel,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.primary
                )
                Spacer(modifier = Modifier.height(4.dp))
                Text(
                    text = "引擎：${W2wNative.backendLabel} · 通道优先级：${profile.preferredChannel.displayName}",
                    style = MaterialTheme.typography.labelSmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant
                )
            }
            IconButton(onClick = onRefresh) {
                Icon(Icons.Default.Refresh, contentDescription = "刷新网络")
            }
        }
    }
}

@Composable
fun DiagnosticCard(
    title: String,
    diagnostic: DiagnosticTriplet
) {
    val (bgColor, accentColor) = when (diagnostic.severity) {
        DiagnosticSeverity.WARNING -> W2wWarningBgLight to W2wWarningAmber
        DiagnosticSeverity.ERROR -> Color(0xFFFEE2E2) to W2wDangerRed
        DiagnosticSeverity.INFO -> MaterialTheme.colorScheme.surfaceVariant to MaterialTheme.colorScheme.primary
    }

    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp),
        colors = CardDefaults.cardColors(containerColor = bgColor)
    ) {
        Column(modifier = Modifier.padding(14.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(
                    imageVector = Icons.Default.Warning,
                    contentDescription = null,
                    tint = accentColor,
                    modifier = Modifier.size(20.dp)
                )
                Spacer(modifier = Modifier.width(8.dp))
                Text(
                    text = title,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.Bold,
                    color = Color(0xFF1E293B)
                )
            }
            Spacer(modifier = Modifier.height(8.dp))
            Text(
                text = "本机网络：${diagnostic.localNet}",
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFF1E293B)
            )
            Text(
                text = "对端目标：${diagnostic.remoteNet}",
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFF1E293B)
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = "原因：${diagnostic.failureReason}",
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Medium,
                color = Color(0xFF0F172A)
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = "建议：${diagnostic.suggestedAction}",
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFF334155)
            )
        }
    }
}

@Composable
private fun PeerDeviceCard(
    peer: DiscoveredPeer,
    onConnect: () -> Unit
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(14.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Box(
                modifier = Modifier
                    .size(42.dp)
                    .background(
                        color = MaterialTheme.colorScheme.primary.copy(alpha = 0.12f),
                        shape = RoundedCornerShape(12.dp)
                    ),
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = platformIcon(peer.platform),
                    contentDescription = peer.platform,
                    tint = MaterialTheme.colorScheme.primary
                )
            }
            Spacer(modifier = Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = peer.deviceName,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Spacer(modifier = Modifier.height(2.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    ChannelBadge(peer.channelKind)
                    Text(
                        text = "${peer.primaryIp}:${peer.signalPort}",
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                }
            }
            Spacer(modifier = Modifier.width(8.dp))
            if (peer.hostReady) {
                Button(onClick = onConnect) {
                    Text("直连")
                }
            } else {
                OutlinedButton(onClick = onConnect) {
                    Text("尝试连接")
                }
            }
        }
    }
}

@Composable
fun ChannelBadge(kind: ChannelKind) {
    val bg = when (kind) {
        ChannelKind.OVERLAY -> W2wSafeGreen
        ChannelKind.LAN -> Color(0xFF2563EB)
        ChannelKind.IPV6 -> Color(0xFF7C3AED)
        ChannelKind.CELLULAR -> W2wWarningAmber
        ChannelKind.UNKNOWN -> Color(0xFF64748B)
    }
    Surface(
        color = bg.copy(alpha = 0.16f),
        shape = RoundedCornerShape(6.dp)
    ) {
        Text(
            text = kind.displayName,
            color = bg,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
        )
    }
}

private fun platformIcon(platform: String): ImageVector = when (platform.lowercase()) {
    W2wProtocol.PLATFORM_ANDROID -> Icons.Default.PhoneAndroid
    W2wProtocol.PLATFORM_MACOS -> Icons.Default.DesktopMac
    else -> Icons.Default.Computer
}
