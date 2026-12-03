package com.w2w.app.ui.components

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.w2w.app.R
import com.w2w.app.network.ChannelKind
import com.w2w.app.network.LocalNetworkProfile
import com.w2w.app.protocol.DiagnosticSeverity
import com.w2w.app.protocol.DiagnosticTriplet
import com.w2w.app.protocol.W2wNative
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen
import com.w2w.app.ui.theme.W2wWarningAmber
import com.w2w.app.ui.theme.W2wWarningBgDark
import com.w2w.app.ui.theme.W2wWarningBgLight

/**
 * Shared clipboard helpers avoiding repeated ClipboardManager boilerplate across screens.
 */
object ClipboardUtils {
    fun copyText(context: Context, label: String, text: String) {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        cm?.setPrimaryClip(ClipData.newPlainText(label, text))
    }

    fun readText(context: Context): String {
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        return cm?.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString()?.trim().orEmpty()
    }
}

/**
 * Streamer Privacy Mask Mode helpers for redacting IPv4, IPv6, Overlay endpoints,
 * and `w2w1:...` offline connection codes on screen without affecting real clipboard copy values.
 */
object PrivacyMaskUtils {
    private val IPV4_PORT_REGEX = Regex("""\b(?:\d{1,3}\.){3}\d{1,3}(?::\d{1,5})?\b""")
    private val BRACKETED_IPV6_REGEX = Regex("""\[[0-9a-fA-F:]+(?:%[^]]+)?](?::\d{1,5})?""")
    private val BARE_IPV6_REGEX = Regex("""\b[0-9a-fA-F]{0,4}:[0-9a-fA-F:]{2,}[0-9a-fA-F]?\b""")

    /**
     * Masks an IPv4/IPv6 address or `ip:port` / `[ipv6]:port` endpoint.
     */
    fun maskIp(raw: String): String {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return ""

        // Bracketed IPv6 with optional :port
        if (trimmed.startsWith("[")) {
            val closeIdx = trimmed.indexOf(']')
            if (closeIdx > 1) {
                val rest = trimmed.substring(closeIdx + 1)
                return if (rest.startsWith(":") && rest.length > 1) {
                    "[••••:••••]:•••••"
                } else {
                    "[••••:••••]"
                }
            }
        }

        // Bare IPv6 (>= 2 colons)
        if (trimmed.count { it == ':' } >= 2) {
            return "••••:••••"
        }

        // IPv4 with optional :port
        val colonIdx = trimmed.indexOf(':')
        if (colonIdx > 0) {
            val hostPart = trimmed.substring(0, colonIdx)
            val portPart = trimmed.substring(colonIdx + 1)
            if (isIpv4Like(hostPart) && portPart.all(Char::isDigit)) {
                return "•••.•••.•••.•••:•••••"
            }
        }

        if (isIpv4Like(trimmed)) {
            return "•••.•••.•••.•••"
        }

        // Fallback: mask any embedded IP patterns or return generic mask
        val replaced = maskAddressesInText(trimmed)
        return if (replaced != trimmed) replaced else "•••.•••.•••.•••"
    }

    /**
     * Masks a `w2w1:...` offline connection code while keeping the `w2w1:` scheme recognizable.
     */
    fun maskCode(code: String): String {
        val trimmed = code.trim()
        if (trimmed.isEmpty()) return ""
        return if (trimmed.startsWith(W2wProtocol.OFFLINE_CODE_PREFIX, ignoreCase = true)) {
            "${W2wProtocol.OFFLINE_CODE_PREFIX}••••••••••••"
        } else {
            "••••••••••••"
        }
    }

    /**
     * Replaces all IPv4, bracketed IPv6, and bare IPv6 literals embedded inside a status/summary label.
     */
    fun maskAddressesInText(text: String): String {
        if (text.isEmpty()) return text
        var result = BRACKETED_IPV6_REGEX.replace(text) { m ->
            if (m.value.contains("]:")) "[••••:••••]:•••••" else "[••••:••••]"
        }
        result = IPV4_PORT_REGEX.replace(result) { m ->
            if (m.value.contains(':')) "•••.•••.•••.•••:•••••" else "•••.•••.•••.•••"
        }
        result = BARE_IPV6_REGEX.replace(result, "••••:••••")
        return result
    }

    fun looksLikeIpOrEndpoint(value: String): Boolean {
        val t = value.trim()
        if (t.isEmpty()) return false
        return t.startsWith("[") ||
            t.count { it == ':' } >= 2 ||
            IPV4_PORT_REGEX.matches(t)
    }

    private fun isIpv4Like(host: String): Boolean {
        val parts = host.split('.')
        return parts.size == 4 && parts.all { it.isNotEmpty() && it.length <= 3 && it.all(Char::isDigit) }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun NetworkSummaryCard(
    deviceName: String,
    profile: LocalNetworkProfile,
    privacyMaskEnabled: Boolean = false,
    onRefresh: () -> Unit
) {
    val context = LocalContext.current
    val displaySummary = remember(profile.summaryLabel, privacyMaskEnabled) {
        if (privacyMaskEnabled) PrivacyMaskUtils.maskAddressesInText(profile.summaryLabel) else profile.summaryLabel
    }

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
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Text(
                            text = deviceName,
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.Bold
                        )
                        if (privacyMaskEnabled) {
                            CompactStatusBadge(
                                text = context.getString(R.string.privacy_badge_active),
                                accent = W2wWarningAmber
                            )
                        }
                    }
                    Spacer(modifier = Modifier.height(4.dp))
                    Text(
                        text = displaySummary,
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
                val usbIp = profile.wiredUsbIps.firstOrNull()
                if (usbIp != null) {
                    val shownUsb = if (privacyMaskEnabled) PrivacyMaskUtils.maskIp(usbIp) else usbIp
                    CompactStatusBadge(
                        text = context.getString(R.string.net_badge_usb_ok, shownUsb),
                        accent = Color(0xFF06B6D4)
                    )
                }

                val lanIp = profile.lanIps.firstOrNull()
                val shownLan = lanIp?.let { if (privacyMaskEnabled) PrivacyMaskUtils.maskIp(it) else it }
                CompactStatusBadge(
                    text = if (shownLan != null) {
                        context.getString(R.string.net_badge_lan_ok, shownLan)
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
                    val shownOverlay = if (privacyMaskEnabled) PrivacyMaskUtils.maskIp(overlayIp) else overlayIp
                    CompactStatusBadge(
                        text = "${context.getString(R.string.channel_overlay)}: $shownOverlay",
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

/**
 * Dark-mode safe diagnostic card using theme-adaptive surfaces and high-contrast text colors.
 */
@Composable
fun DiagnosticCard(
    title: String,
    diagnostic: DiagnosticTriplet,
    privacyMaskEnabled: Boolean = false
) {
    val context = LocalContext.current
    val dark = isSystemInDarkTheme()
    val (bgColor, accentColor) = when (diagnostic.severity) {
        DiagnosticSeverity.WARNING -> (if (dark) W2wWarningBgDark else W2wWarningBgLight) to W2wWarningAmber
        DiagnosticSeverity.ERROR -> (if (dark) Color(0xFF450A0A) else Color(0xFFFEE2E2)) to
            (if (dark) Color(0xFFF87171) else W2wDangerRed)
        DiagnosticSeverity.INFO -> MaterialTheme.colorScheme.surfaceVariant to MaterialTheme.colorScheme.primary
    }
    val primaryText = MaterialTheme.colorScheme.onSurface
    val secondaryText = MaterialTheme.colorScheme.onSurfaceVariant

    val localNetText = if (privacyMaskEnabled) {
        PrivacyMaskUtils.maskAddressesInText(diagnostic.localNet)
    } else {
        diagnostic.localNet
    }
    val remoteNetText = if (privacyMaskEnabled) {
        PrivacyMaskUtils.maskAddressesInText(diagnostic.remoteNet)
    } else {
        diagnostic.remoteNet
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
                    color = primaryText
                )
            }
            Spacer(modifier = Modifier.height(8.dp))
            Text(
                text = context.getString(R.string.diag_local, localNetText),
                style = MaterialTheme.typography.bodySmall,
                color = primaryText
            )
            Text(
                text = context.getString(R.string.diag_remote, remoteNetText),
                style = MaterialTheme.typography.bodySmall,
                color = primaryText
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = context.getString(R.string.diag_reason, diagnostic.failureReason),
                style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Medium,
                color = primaryText
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = context.getString(R.string.diag_action, diagnostic.suggestedAction),
                style = MaterialTheme.typography.bodySmall,
                color = secondaryText
            )
        }
    }
}

@Composable
fun ChannelBadge(kind: ChannelKind) {
    val context = LocalContext.current
    val bg = when (kind) {
        ChannelKind.WIRED_USB -> Color(0xFF06B6D4)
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

/**
 * QR code surface with a Streamer Privacy Mask shield overlay when [privacyMaskEnabled] is active.
 * Users can tap to temporarily reveal for scanning, and tap again to immediately re-hide.
 */
@Composable
fun MaskedQrCard(
    qrBitmap: Bitmap,
    privacyMaskEnabled: Boolean
) {
    val context = LocalContext.current
    var tempRevealed by remember(privacyMaskEnabled) { mutableStateOf(false) }
    val showShield = privacyMaskEnabled && !tempRevealed

    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally
    ) {
        Text(
            text = context.getString(R.string.host_qr_title),
            style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.SemiBold
        )
        Spacer(modifier = Modifier.height(8.dp))
        Surface(
            color = if (showShield) MaterialTheme.colorScheme.surfaceVariant else Color.White,
            shape = RoundedCornerShape(16.dp),
            tonalElevation = 2.dp,
            shadowElevation = 2.dp,
            modifier = Modifier
                .size(220.dp)
                .clickable(enabled = privacyMaskEnabled) { tempRevealed = !tempRevealed }
        ) {
            Box(
                modifier = Modifier.fillMaxSize(),
                contentAlignment = Alignment.Center
            ) {
                if (showShield) {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .background(MaterialTheme.colorScheme.surfaceVariant)
                            .padding(20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center
                    ) {
                        Icon(
                            imageVector = Icons.Default.VisibilityOff,
                            contentDescription = null,
                            tint = W2wWarningAmber,
                            modifier = Modifier.size(44.dp)
                        )
                        Spacer(modifier = Modifier.height(10.dp))
                        Text(
                            text = context.getString(R.string.privacy_qr_hidden_title),
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.Bold,
                            textAlign = TextAlign.Center,
                            color = MaterialTheme.colorScheme.onSurface
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Text(
                            text = context.getString(R.string.privacy_qr_hidden_desc),
                            style = MaterialTheme.typography.bodySmall,
                            textAlign = TextAlign.Center,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                } else {
                    Image(
                        bitmap = qrBitmap.asImageBitmap(),
                        contentDescription = context.getString(R.string.host_qr_title),
                        contentScale = ContentScale.Fit,
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(12.dp)
                    )
                }
            }
        }
        Spacer(modifier = Modifier.height(6.dp))
        Text(
            text = if (privacyMaskEnabled && tempRevealed) {
                context.getString(R.string.privacy_qr_tap_to_hide)
            } else {
                context.getString(R.string.host_qr_hint)
            },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center
        )
    }
}
