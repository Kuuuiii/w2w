package com.w2w.app.ui

import android.os.Build
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.GraphicEq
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
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.R
import com.w2w.app.host.HostState
import com.w2w.app.host.HostStatusSnapshot
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.network.P2pTransport
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.qr.QrTools
import com.w2w.app.state.PermissionChecklistState
import com.w2w.app.ui.components.ChannelBadge
import com.w2w.app.ui.components.ClipboardUtils
import com.w2w.app.ui.components.DiagnosticCard
import com.w2w.app.ui.components.MaskedQrCard
import com.w2w.app.ui.components.NetworkSummaryCard
import com.w2w.app.ui.components.PrivacyMaskUtils
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen

@Composable
fun HostScreen(
    deviceName: String,
    networkProfile: LocalNetworkProfile,
    hostStatus: HostStatusSnapshot,
    localOfflineCode: String,
    permissions: PermissionChecklistState,
    privacyMaskEnabled: Boolean,
    audioCaptureEnabled: Boolean,
    onToggleAudioCapture: (Boolean) -> Unit,
    onRequestAudioPermission: () -> Unit,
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
    val activePort = if (hostStatus.listenPort > 0) hostStatus.listenPort else W2wProtocol.DEFAULT_SIGNAL_PORT
    val supportsAudioCaptureApi = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q

    val qrBitmap = remember(localOfflineCode) {
        if (localOfflineCode.isNotBlank()) QrTools.generateQrBitmap(localOfflineCode, 512) else null
    }

    val reachableAddresses = remember(networkProfile, activePort) {
        buildList {
            networkProfile.wiredUsbIps.forEach { ip ->
                add(ChannelKind.WIRED_USB to P2pTransport.formatEndpoint(ip, activePort))
            }
            networkProfile.overlayIps.forEach { ip ->
                add(ChannelKind.OVERLAY to P2pTransport.formatEndpoint(ip, activePort))
            }
            networkProfile.lanIps.forEach { ip ->
                add(ChannelKind.LAN to P2pTransport.formatEndpoint(ip, activePort))
            }
            networkProfile.globalIpv6s.forEach { ip ->
                add(ChannelKind.IPV6 to P2pTransport.formatEndpoint(ip, activePort))
            }
        }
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
                privacyMaskEnabled = privacyMaskEnabled,
                onRefresh = onRefreshNetwork
            )
        }

        networkProfile.yellowCardWarning?.let { warning ->
            item {
                DiagnosticCard(
                    title = context.getString(R.string.host_cellular_hint_title),
                    diagnostic = warning,
                    privacyMaskEnabled = privacyMaskEnabled
                )
            }
        }

        if (hostStatus.state == HostState.SHARING) {
            item {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(16.dp),
                    colors = CardDefaults.cardColors(containerColor = W2wDangerRed)
                ) {
                    Column(modifier = Modifier.padding(16.dp)) {
                        Text(
                            text = context.getString(R.string.host_banner_sharing),
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.Bold,
                            color = Color.White
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Text(
                            text = context.getString(
                                R.string.host_banner_peer,
                                hostStatus.activePeerName ?: context.getString(R.string.host_unknown_peer),
                                hostStatus.activePeerPlatform ?: "-",
                                hostStatus.activeSasCode ?: "----"
                            ),
                            style = MaterialTheme.typography.bodySmall,
                            color = Color.White.copy(alpha = 0.92f)
                        )
                        Text(
                            text = context.getString(
                                R.string.host_banner_stats,
                                hostStatus.framesSent,
                                if (hostStatus.rttMs >= 0) "${hostStatus.rttMs} ms" else "--"
                            ),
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
                            Text(
                                context.getString(R.string.host_btn_stop_now),
                                fontWeight = FontWeight.Bold
                            )
                        }
                    }
                }
            }
        }

        item {
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp)
            ) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Text(
                        text = context.getString(R.string.host_card_title),
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    Spacer(modifier = Modifier.height(6.dp))
                    Text(
                        text = hostStatus.statusMessage.ifBlank {
                            context.getString(R.string.host_status_idle)
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    Spacer(modifier = Modifier.height(12.dp))

                    if (hostStatus.state == HostState.IDLE) {
                        Button(
                            onClick = onStartHost,
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text(context.getString(R.string.host_btn_start))
                        }
                    } else {
                        Button(
                            onClick = onStopHost,
                            colors = ButtonDefaults.buttonColors(containerColor = W2wDangerRed),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text(context.getString(R.string.host_btn_stop))
                        }
                    }

                    if (hostStatus.state != HostState.IDLE) {
                        if (qrBitmap != null) {
                            Spacer(modifier = Modifier.height(16.dp))
                            MaskedQrCard(
                                qrBitmap = qrBitmap,
                                privacyMaskEnabled = privacyMaskEnabled
                            )
                        }

                        Spacer(modifier = Modifier.height(14.dp))
                        Text(
                            text = context.getString(R.string.host_addresses_title),
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.SemiBold
                        )
                        Spacer(modifier = Modifier.height(6.dp))
                        if (reachableAddresses.isEmpty()) {
                            Text(
                                text = context.getString(R.string.host_addresses_empty),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        } else {
                            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                reachableAddresses.forEach { (kind, endpoint) ->
                                    val shownEndpoint = if (privacyMaskEnabled) {
                                        PrivacyMaskUtils.maskIp(endpoint)
                                    } else {
                                        endpoint
                                    }
                                    Surface(
                                        color = MaterialTheme.colorScheme.surfaceVariant,
                                        shape = RoundedCornerShape(10.dp),
                                        modifier = Modifier.fillMaxWidth()
                                    ) {
                                        Row(
                                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                                        ) {
                                            ChannelBadge(kind)
                                            Text(
                                                text = shownEndpoint,
                                                modifier = Modifier.weight(1f),
                                                fontFamily = FontFamily.Monospace,
                                                style = MaterialTheme.typography.bodySmall,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis
                                            )
                                            IconButton(
                                                onClick = {
                                                    // Always copy the real unmasked IP to clipboard
                                                    ClipboardUtils.copyText(context, "w2w_address", endpoint)
                                                    onShowMessage(
                                                        if (privacyMaskEnabled) {
                                                            context.getString(R.string.msg_copied_address_masked)
                                                        } else {
                                                            context.getString(R.string.msg_copied_address, endpoint)
                                                        }
                                                    )
                                                },
                                                modifier = Modifier.size(34.dp)
                                            ) {
                                                Icon(
                                                    Icons.Default.ContentCopy,
                                                    contentDescription = context.getString(R.string.action_copy),
                                                    modifier = Modifier.size(18.dp)
                                                )
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if (localOfflineCode.isNotBlank()) {
                        Spacer(modifier = Modifier.height(12.dp))
                        Text(
                            text = context.getString(R.string.host_local_code_label),
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.Medium
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        val shownCode = if (privacyMaskEnabled) {
                            PrivacyMaskUtils.maskCode(localOfflineCode)
                        } else {
                            localOfflineCode
                        }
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
                                    text = shownCode,
                                    modifier = Modifier.weight(1f),
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                    fontFamily = FontFamily.Monospace,
                                    style = MaterialTheme.typography.bodySmall
                                )
                                IconButton(onClick = {
                                    ClipboardUtils.copyText(context, "w2w_code", localOfflineCode)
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

        // System Audio Streaming toggle card
        item {
            Card(
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(16.dp)
            ) {
                Column(modifier = Modifier.padding(16.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Icon(
                            imageVector = Icons.Default.GraphicEq,
                            contentDescription = null,
                            tint = MaterialTheme.colorScheme.primary
                        )
                        Spacer(modifier = Modifier.width(10.dp))
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = context.getString(R.string.host_audio_title),
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold
                            )
                            Spacer(modifier = Modifier.height(2.dp))
                            Text(
                                text = when {
                                    !supportsAudioCaptureApi -> context.getString(R.string.host_audio_desc_unsupported)
                                    permissions.recordAudioGranted -> context.getString(R.string.host_audio_desc_ready)
                                    else -> context.getString(R.string.host_audio_desc_need_perm)
                                },
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }
                        Spacer(modifier = Modifier.width(8.dp))
                        Switch(
                            checked = supportsAudioCaptureApi && audioCaptureEnabled,
                            enabled = supportsAudioCaptureApi,
                            onCheckedChange = { wantEnabled ->
                                if (wantEnabled && !permissions.recordAudioGranted) {
                                    onRequestAudioPermission()
                                }
                                onToggleAudioCapture(wantEnabled)
                            }
                        )
                    }
                    if (supportsAudioCaptureApi && audioCaptureEnabled && !permissions.recordAudioGranted) {
                        Spacer(modifier = Modifier.height(8.dp))
                        OutlinedButton(onClick = onRequestAudioPermission) {
                            Text(context.getString(R.string.host_audio_grant_btn))
                        }
                    }
                }
            }
        }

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
                        text = context.getString(R.string.host_perm_title),
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold
                    )

                    PermissionStepRow(
                        title = context.getString(R.string.host_perm_step1_title),
                        desc = context.getString(R.string.host_perm_step1_desc),
                        granted = permissions.accessibilityEnabled,
                        actionLabel = context.getString(R.string.host_perm_step1_btn),
                        onAction = onOpenAppInfoForRestrictedSettings
                    )

                    PermissionStepRow(
                        title = context.getString(R.string.host_perm_step2_title),
                        desc = context.getString(R.string.host_perm_step2_desc),
                        granted = permissions.accessibilityEnabled,
                        actionLabel = if (permissions.accessibilityEnabled) {
                            context.getString(R.string.host_perm_step2_enabled)
                        } else {
                            context.getString(R.string.host_perm_step2_open)
                        },
                        onAction = onOpenAccessibilitySettings
                    )

                    PermissionStepRow(
                        title = context.getString(R.string.host_perm_step3_title),
                        desc = context.getString(R.string.host_perm_step3_desc),
                        granted = permissions.notificationGranted && permissions.batteryOptimizationIgnored,
                        actionLabel = if (!permissions.notificationGranted) {
                            context.getString(R.string.host_perm_step3_notif)
                        } else {
                            context.getString(R.string.host_perm_step3_battery)
                        },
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
