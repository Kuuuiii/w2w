package com.w2w.app.ui.home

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
import androidx.compose.material.icons.filled.DesktopMac
import androidx.compose.material.icons.filled.Devices
import androidx.compose.material.icons.filled.PhoneAndroid
import androidx.compose.material.icons.filled.PhoneIphone
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.R
import com.w2w.app.network.DiscoveredPeer
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.protocol.DiagnosticTriplet
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.ui.components.ChannelBadge
import com.w2w.app.ui.components.DiagnosticCard
import com.w2w.app.ui.components.NetworkSummaryCard
import com.w2w.app.ui.components.PrivacyMaskUtils

@Composable
fun HomeScreen(
    deviceName: String,
    networkProfile: LocalNetworkProfile,
    peers: List<DiscoveredPeer>,
    localOfflineCode: String,
    lastDiagnostic: DiagnosticTriplet?,
    privacyMaskEnabled: Boolean,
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
                    title = context.getString(R.string.home_cellular_hint_title),
                    diagnostic = warning,
                    privacyMaskEnabled = privacyMaskEnabled
                )
            }
        }

        if (lastDiagnostic != null) {
            item {
                DiagnosticCard(
                    title = context.getString(R.string.home_diag_title),
                    diagnostic = lastDiagnostic,
                    privacyMaskEnabled = privacyMaskEnabled
                )
            }
        }

        item {
            DirectConnectCard(
                networkProfile = networkProfile,
                localOfflineCode = localOfflineCode,
                privacyMaskEnabled = privacyMaskEnabled,
                onOpenQrScanner = onOpenQrScanner,
                onConnectDirectLan = onConnectDirectLan,
                onConnectDirectIpv6 = onConnectDirectIpv6,
                onConnectOfflineCode = onConnectOfflineCode,
                onGenerateMyOfflineCode = onGenerateMyOfflineCode,
                onShowMessage = onShowMessage
            )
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
                PeerDeviceCard(
                    peer = peer,
                    privacyMaskEnabled = privacyMaskEnabled,
                    onConnect = { onConnectPeer(peer) }
                )
            }
        }

        item { Spacer(modifier = Modifier.height(20.dp)) }
    }
}

@Composable
private fun PeerDeviceCard(
    peer: DiscoveredPeer,
    privacyMaskEnabled: Boolean,
    onConnect: () -> Unit
) {
    val context = LocalContext.current
    val rawEndpoint = "${peer.primaryIp}:${peer.signalPort}"
    val shownEndpoint = if (privacyMaskEnabled) PrivacyMaskUtils.maskIp(rawEndpoint) else rawEndpoint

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
                        text = shownEndpoint,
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

private fun platformIcon(platform: String): ImageVector = when (platform.lowercase()) {
    W2wProtocol.PLATFORM_ANDROID -> Icons.Default.PhoneAndroid
    W2wProtocol.PLATFORM_IOS -> Icons.Default.PhoneIphone
    W2wProtocol.PLATFORM_MACOS -> Icons.Default.DesktopMac
    else -> Icons.Default.Computer
}
