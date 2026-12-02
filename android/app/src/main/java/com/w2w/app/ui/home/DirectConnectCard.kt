package com.w2w.app.ui.home

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ContentPaste
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.R
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.ui.components.ClipboardUtils
import com.w2w.app.ui.components.PrivacyMaskUtils
import com.w2w.app.ui.theme.W2wSafeGreen
import com.w2w.app.ui.theme.W2wWarningAmber

private enum class DirectConnectMode {
    LAN,
    IPV6,
    OFFLINE_CODE
}

@Composable
fun DirectConnectCard(
    networkProfile: LocalNetworkProfile,
    localOfflineCode: String,
    privacyMaskEnabled: Boolean,
    onOpenQrScanner: () -> Unit,
    onConnectDirectLan: (String) -> Unit,
    onConnectDirectIpv6: (String) -> Unit,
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

    val inputVisualTransformation = if (privacyMaskEnabled) {
        PasswordVisualTransformation()
    } else {
        VisualTransformation.None
    }

    fun readClipboardOrWarn(): String? {
        val text = ClipboardUtils.readText(context)
        if (text.isBlank()) {
            onShowMessage(context.getString(R.string.msg_clipboard_empty))
            return null
        }
        return text
    }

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
                        visualTransformation = inputVisualTransformation,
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
                        visualTransformation = inputVisualTransformation,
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
                    val shownV6 = firstV6?.let { if (privacyMaskEnabled) PrivacyMaskUtils.maskIp(it) else it }
                    Text(
                        text = if (shownV6 != null) {
                            context.getString(R.string.home_ipv6_hint_ready, shownV6)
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
                        visualTransformation = inputVisualTransformation,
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
                                    // Always copy the real unmasked code to clipboard!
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
    }
}
