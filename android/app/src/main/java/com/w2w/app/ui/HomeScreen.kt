package com.w2w.app.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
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
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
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
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.R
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

private enum class DirectConnectMode {
    LAN,
    IPV6,
    OFFLINE_CODE
}

@Composable
fun HomeScreen(
    deviceName: String,
    networkProfile: LocalNetworkProfile,
    peers: List<DiscoveredPeer>,
    localOfflineCode: String,
    lastDiagnostic: DiagnosticTriplet?,
    onRefreshNetwork: () -> Unit,
    onOpenQrScanner: () -> Unit,
    onConnectDirectLan: (String) -> Unit,
    onConnectDirectIpv6: (String) -> Unit,
    onConnectPeer: (DiscoveredPeer) -> Unit,
    onConnectOfflineCode: (String) -> Unit,
    onGenerateMyOfflineCode: () -> Unit,
    onShowMessage: (String) -> Unit
) {
    val context = LocalContext.current
    var connectModeName by rememberSaveable { mutableStateOf(DirectConnectMode.LAN.name) }
    val connectMode = remember(connectModeName) {
        runCatching { DirectConnectMode.valueOf(connectModeName) }.getOrDefault(DirectConnectMode.LAN)
    }

    var lanInput by rememberSaveable { mutableStateOf("") }
    var ipv6Input by rememberSaveable { mutableStateOf("") }
    var remoteCodeInput by rememberSaveable { mutableStateOf("") }

    fun readClipboardOrWarn(): String? {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        val text = cm?.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString()?.trim().orEmpty()
        if (text.isBlank()) {
            onShowMessage(context.getString(R.string.msg_clipboard_empty))
            return null
        }
        return text
    }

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

        networkProfile.yellowCardWarning?.let { warning ->
            item {
                DiagnosticCard(
                    title = context.getString(R.string.home_cellular_hint_title),
                    diagnostic = warning
                )
            }
        }

        if (lastDiagnostic != null) {
            item {
                DiagnosticCard(
                    title = context.getString(R.string.home_diag_title),
                    diagnostic = lastDiagnostic
                )
            }
        }

        // Quick Direct Connect Card (QR + LAN IP / IPv6 / Offline Code)
        item {
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp)
            ) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text(
                        text = context.getString(R.string.home_quick_connect_title),
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    Spacer(modifier = Modifier.height(10.dp))

                    // Prominent full-width Scan QR button
                    Button(
                        onClick = onOpenQrScanner,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Default.QrCodeScanner,
                            contentDescription = null,
                            modifier = Modifier.size(20.dp)
                        )
                        Spacer(modifier = Modifier.width(8.dp))
                        Text(
                            text = context.getString(R.string.home_btn_scan_qr),
                            fontWeight = FontWeight.SemiBold
                        )
                    }

                    Spacer(modifier = Modifier.height(12.dp))

                    // Clean 3-tab mode selector
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        FilterChip(
                            selected = connectMode == DirectConnectMode.LAN,
                            onClick = { connectModeName = DirectConnectMode.LAN.name },
                            label = { Text(context.getString(R.string.home_mode_lan)) }
                        )
                        FilterChip(
                            selected = connectMode == DirectConnectMode.IPV6,
                            onClick = { connectModeName = DirectConnectMode.IPV6.name },
                            label = { Text(context.getString(R.string.home_mode_ipv6)) }
                        )
                        FilterChip(
                            selected = connectMode == DirectConnectMode.OFFLINE_CODE,
                            onClick = { connectModeName = DirectConnectMode.OFFLINE_CODE.name },
                            label = { Text(context.getString(R.string.home_mode_offline)) }
                        )
                    }

                    Spacer(modifier = Modifier.height(10.dp))

                    when (connectMode) {
                        DirectConnectMode.LAN -> {
                            OutlinedTextField(
                                value = lanInput,
                                onValueChange = { lanInput = it },
                                modifier = Modifier.fillMaxWidth(),
                                label = { Text(context.getString(R.string.home_lan_input_label)) },
                                singleLine = true,
                                trailingIcon = {
                                    IconButton(onClick = {
                                        readClipboardOrWarn()?.let { lanInput = it }
                                    }) {
                                        Icon(
                                            Icons.Default.ContentPaste,
                                            contentDescription = context.getString(R.string.action_paste)
                                        )
                                    }
                                }
                            )
                            Spacer(modifier = Modifier.height(4.dp))
                            Text(
                                text = context.getString(R.string.home_lan_hint),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                            Spacer(modifier = Modifier.height(10.dp))
                            Button(
                                onClick = { onConnectDirectLan(lanInput) },
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Text(context.getString(R.string.home_btn_connect_lan))
                            }
                        }

                        DirectConnectMode.IPV6 -> {
                            OutlinedTextField(
                                value = ipv6Input,
                                onValueChange = { ipv6Input = it },
                                modifier = Modifier.fillMaxWidth(),
                                label = { Text(context.getString(R.string.home_ipv6_input_label)) },
                                singleLine = true,
                                trailingIcon = {
                                    IconButton(onClick = {
                                        readClipboardOrWarn()?.let { ipv6Input = it }
                                    }) {
                                        Icon(
                                            Icons.Default.ContentPaste,
                                            contentDescription = context.getString(R.string.action_paste)
                                        )
                                    }
                                }
                            )
                            Spacer(modifier = Modifier.height(4.dp))
                            val firstV6 = networkProfile.globalIpv6s.firstOrNull()
                            Text(
                                text = if (firstV6 != null) {
                                    context.getString(R.string.home_ipv6_hint_ready, firstV6)
                                } else {
                                    context.getString(R.string.home_ipv6_hint_missing)
                                },
                                style = MaterialTheme.typography.bodySmall,
                                color = if (firstV6 != null) W2wSafeGreen else W2wWarningAmber
                            )
                            Spacer(modifier = Modifier.height(10.dp))
                            Button(
                                onClick = { onConnectDirectIpv6(ipv6Input) },
                                modifier = Modifier.fillMaxWidth()
                            ) {
                                Text(context.getString(R.string.home_btn_connect_ipv6))
                            }
                        }

                        DirectConnectMode.OFFLINE_CODE -> {
                            Text(
                                text = context.getString(R.string.home_offline_desc),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                            Spacer(modifier = Modifier.height(8.dp))
                            OutlinedTextField(
                                value = remoteCodeInput,
                                onValueChange = { remoteCodeInput = it },
                                modifier = Modifier.fillMaxWidth(),
                                label = { Text(context.getString(R.string.home_offline_input_label)) },
                                singleLine = true,
                                trailingIcon = {
                                    IconButton(onClick = {
                                        readClipboardOrWarn()?.let { remoteCodeInput = it }
                                    }) {
                                        Icon(
                                            Icons.Default.ContentPaste,
                                            contentDescription = context.getString(R.string.action_paste)
                                        )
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
                                    Text(context.getString(R.string.home_btn_connect_peer))
                                }
                                FilledTonalButton(
                                    onClick = onGenerateMyOfflineCode,
                                    modifier = Modifier.weight(1f)
                                ) {
                                    Text(context.getString(R.string.home_btn_generate_code))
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
                                            onShowMessage(context.getString(R.string.msg_copied_local_code))
                                        }) {
                                            Icon(
                                                Icons.Default.ContentCopy,
                                                contentDescription = context.getString(R.string.action_copy)
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        item {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween
            ) {
                Text(
                    text = context.getString(R.string.home_nearby_title, peers.size),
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
                            text = context.getString(R.string.home_nearby_empty_title),
                            style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.Medium
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Text(
                            text = context.getString(R.string.home_nearby_empty_desc),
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

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun NetworkSummaryCard(
    deviceName: String,
    profile: LocalNetworkProfile,
    onRefresh: () -> Unit
) {
    val context = LocalContext.current
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp)
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(16.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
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
                        text = context.getString(
                            R.string.home_engine_summary,
                            W2wNative.backendLabel,
                            context.getString(profile.preferredChannel.labelRes)
                        ),
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                }
                IconButton(onClick = onRefresh) {
                    Icon(
                        Icons.Default.Refresh,
                        contentDescription = context.getString(R.string.action_refresh_network)
                    )
                }
            }

            Spacer(modifier = Modifier.height(10.dp))
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                val lanIp = profile.lanIps.firstOrNull()
                CompactStatusBadge(
                    text = if (lanIp != null) {
                        context.getString(R.string.net_badge_lan_ok, lanIp)
                    } else {
                        context.getString(R.string.net_badge_lan_none)
                    },
                    accent = if (lanIp != null) Color(0xFF2563EB) else Color(0xFF64748B)
                )

                val hasV6 = profile.globalIpv6s.isNotEmpty()
                CompactStatusBadge(
                    text = if (hasV6) {
                        context.getString(R.string.net_badge_ipv6_ok)
                    } else {
                        context.getString(R.string.net_badge_ipv6_none)
                    },
                    accent = if (hasV6) Color(0xFF7C3AED) else Color(0xFF64748B)
                )

                val overlayIp = profile.overlayIps.firstOrNull()
                if (overlayIp != null) {
                    CompactStatusBadge(
                        text = "${context.getString(R.string.channel_overlay)}: $overlayIp",
                        accent = W2wSafeGreen
                    )
                }
            }
        }
    }
}

@Composable
private fun CompactStatusBadge(
    text: String,
    accent: Color
) {
    Surface(
        color = accent.copy(alpha = 0.14f),
        shape = RoundedCornerShape(8.dp)
    ) {
        Text(
            text = text,
            color = accent,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
        )
    }
}

@Composable
fun DiagnosticCard(
    title: String,
    diagnostic: DiagnosticTriplet
) {
    val context = LocalContext.current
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
                text = context.getString(R.string.diag_local, diagnostic.localNet),
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFF1E293B)
            )
            Text(
                text = context.getString(R.string.diag_remote, diagnostic.remoteNet),
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFF1E293B)
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = context.getString(R.string.diag_reason, diagnostic.failureReason),
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Medium,
                color = Color(0xFF0F172A)
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = context.getString(R.string.diag_action, diagnostic.suggestedAction),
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
    val context = LocalContext.current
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
                    Text(context.getString(R.string.home_btn_direct_connect))
                }
            } else {
                OutlinedButton(onClick = onConnect) {
                    Text(context.getString(R.string.home_btn_try_connect))
                }
            }
        }
    }
}

@Composable
fun ChannelBadge(kind: ChannelKind) {
    val context = LocalContext.current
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
            text = context.getString(kind.labelRes),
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
