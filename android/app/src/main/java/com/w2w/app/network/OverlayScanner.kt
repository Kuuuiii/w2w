package com.w2w.app.network

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.W2wProtocol.DiagnosticSeverity
import com.w2w.app.protocol.W2wProtocol.DiagnosticTriplet
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.NetworkInterface

enum class ChannelKind(val displayName: String, val wireName: String, val labelRes: Int) {
    OVERLAY("Overlay", "overlay", R.string.channel_overlay),
    LAN("LAN", "lan", R.string.channel_lan),
    IPV6("IPv6 Direct", "ipv6", R.string.channel_ipv6),
    CELLULAR("Cellular", "cellular", R.string.channel_cellular),
    UNKNOWN("Offline/Unknown", "unknown", R.string.channel_unknown)
}

data class ScannedInterface(
    val interfaceName: String,
    val ipAddress: String,
    val kind: ChannelKind
)

data class LocalNetworkProfile(
    val isWifi: Boolean,
    val isCellular: Boolean,
    val hasOverlay: Boolean,
    val overlayIps: List<String>,
    val lanIps: List<String>,
    val globalIpv6s: List<String>,
    val interfaces: List<ScannedInterface>,
    val preferredChannel: ChannelKind,
    val summaryLabel: String,
    val yellowCardWarning: DiagnosticTriplet?
)

/**
 * Local network interface scanner (L1 LAN / L1.5 Overlay / IPv6 / cellular advisory).
 * Never declares or uses Android VpnService; reuses existing Tailscale/EasyTier/ZeroTier/WireGuard tun interfaces.
 */
object OverlayScanner {
    private val overlayIfacePrefixes = listOf(
        "tun", "utun", "tailscale", "ts", "zt", "wg", "et", "easytier", "nebula", "ppp"
    )
    private val cellularIfacePrefixes = listOf(
        "rmnet", "ccmni", "pdp", "wwan", "clat", "v4-rmnet"
    )

    @Volatile
    private var lastLoggedFingerprint: String? = null

    fun scan(context: Context): LocalNetworkProfile {
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        val activeCaps = cm?.activeNetwork?.let { cm.getNetworkCapabilities(it) }
        val isWifi = activeCaps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true ||
            activeCaps?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true
        val isCellular = activeCaps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true
        val hasSystemVpnTransport = activeCaps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true

        val scanned = mutableListOf<ScannedInterface>()
        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return@runCatching
            while (ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                val addrs = iface.inetAddresses
                while (addrs.hasMoreElements()) {
                    val addr = addrs.nextElement()
                    if (addr.isLoopbackAddress || addr.isLinkLocalAddress || addr.isMulticastAddress) {
                        continue
                    }
                    val cleanIp = stripScopeId(addr.hostAddress ?: continue)
                    val kind = classifyAddress(iface.name, addr, cleanIp)
                    if (kind != ChannelKind.UNKNOWN) {
                        scanned.add(ScannedInterface(iface.name, cleanIp, kind))
                    }
                }
            }
        }

        val profile = buildProfile(
            isWifi = isWifi,
            isCellular = isCellular,
            hasSystemVpnTransport = hasSystemVpnTransport,
            scanned = scanned,
            context = context
        )
        val fp = "${profile.preferredChannel}|lan=${profile.lanIps}|v6=${profile.globalIpv6s}|ov=${profile.overlayIps}|cell=${profile.isCellular}"
        if (fp != lastLoggedFingerprint) {
            lastLoggedFingerprint = fp
            AppLogger.i(
                "OverlayScanner",
                "Network state updated: preferred=${profile.preferredChannel.wireName}, " +
                    "lan=${profile.lanIps}, ipv6=${profile.globalIpv6s}, overlay=${profile.overlayIps}, " +
                    "wifi=${profile.isWifi}, cellular=${profile.isCellular}"
            )
        }
        return profile
    }

    /**
     * Pure classification logic for JVM unit tests.
     */
    fun classifyAddress(ifaceName: String, addr: InetAddress, cleanIp: String): ChannelKind {
        val lowerIface = ifaceName.lowercase()
        if (addr is Inet4Address) {
            val octets = addr.address
            val b0 = octets[0].toInt() and 0xFF
            val b1 = octets[1].toInt() and 0xFF
            val isCgnatOverlay = b0 == 100 && b1 in 64..127
            if (isCgnatOverlay || overlayIfacePrefixes.any { lowerIface.startsWith(it) }) {
                return ChannelKind.OVERLAY
            }
            if (cellularIfacePrefixes.any { lowerIface.startsWith(it) }) {
                return ChannelKind.CELLULAR
            }
            if (isPrivateIpv4(b0, b1)) {
                return ChannelKind.LAN
            }
            return ChannelKind.UNKNOWN
        }

        if (addr is Inet6Address) {
            val lowerIp = cleanIp.lowercase()
            if (lowerIp.startsWith("fd7a:115c:a1e0:") ||
                overlayIfacePrefixes.any { lowerIface.startsWith(it) }
            ) {
                return ChannelKind.OVERLAY
            }
            val firstByte = addr.address[0].toInt() and 0xFF
            if (firstByte in 0x20..0x3F) {
                return ChannelKind.IPV6
            }
        }
        return ChannelKind.UNKNOWN
    }

    fun buildProfile(
        isWifi: Boolean,
        isCellular: Boolean,
        hasSystemVpnTransport: Boolean,
        scanned: List<ScannedInterface>,
        context: Context? = null
    ): LocalNetworkProfile {
        val overlayIps = scanned.filter { it.kind == ChannelKind.OVERLAY }.map { it.ipAddress }.distinct()
        val lanIps = scanned.filter { it.kind == ChannelKind.LAN }.map { it.ipAddress }.distinct()
        val globalIpv6s = scanned.filter { it.kind == ChannelKind.IPV6 }.map { it.ipAddress }.distinct()
        val hasOverlay = overlayIps.isNotEmpty() || (hasSystemVpnTransport && scanned.any { it.interfaceName.startsWith("tun") })
        val effectiveWifi = isWifi || lanIps.isNotEmpty()
        val effectiveCellular = isCellular || (!effectiveWifi && scanned.any { it.kind == ChannelKind.CELLULAR })

        val preferred = when {
            hasOverlay -> ChannelKind.OVERLAY
            effectiveWifi && lanIps.isNotEmpty() -> ChannelKind.LAN
            globalIpv6s.isNotEmpty() -> ChannelKind.IPV6
            effectiveCellular -> ChannelKind.CELLULAR
            else -> ChannelKind.UNKNOWN
        }

        val localized = context?.let { LocaleHelper.localizedContext(it) }
        val overlayPrimary = overlayIps.firstOrNull() ?: "tun0"
        val summary = when {
            hasOverlay && effectiveWifi ->
                localized?.getString(R.string.net_summary_wifi_overlay, overlayPrimary)
                    ?: "Wi-Fi + Overlay ($overlayPrimary)"
            hasOverlay && effectiveCellular ->
                localized?.getString(R.string.net_summary_cell_overlay, overlayPrimary)
                    ?: "Cellular + Overlay ($overlayPrimary)"
            hasOverlay ->
                localized?.getString(R.string.net_summary_overlay, overlayPrimary)
                    ?: "Overlay ($overlayPrimary)"
            effectiveWifi && lanIps.isNotEmpty() ->
                localized?.getString(R.string.net_summary_wifi_lan, lanIps.first())
                    ?: "Wi-Fi LAN (${lanIps.first()})"
            effectiveCellular && globalIpv6s.isNotEmpty() ->
                localized?.getString(R.string.net_summary_cell_ipv6)
                    ?: "Cellular (IPv6 available, no Overlay)"
            effectiveCellular ->
                localized?.getString(R.string.net_summary_cell_cgnat)
                    ?: "Cellular (CGNAT, no Overlay)"
            else ->
                localized?.getString(R.string.net_summary_none)
                    ?: "No active LAN or Overlay interface detected"
        }

        val yellowCard = if (effectiveCellular && !hasOverlay) {
            DiagnosticTriplet(
                localNet = summary,
                remoteNet = localized?.getString(R.string.net_pending_peer) ?: "Pending remote peer",
                failureReason = localized?.getString(R.string.net_cell_reason)
                    ?: "Device is on 4G/5G cellular (carrier CGNAT) with no active Overlay interface.",
                suggestedAction = localized?.getString(R.string.net_cell_action)
                    ?: "Connect to the same Wi-Fi or start your installed Tailscale / EasyTier / ZeroTier.",
                severity = DiagnosticSeverity.WARNING
            )
        } else {
            null
        }

        return LocalNetworkProfile(
            isWifi = effectiveWifi,
            isCellular = effectiveCellular,
            hasOverlay = hasOverlay,
            overlayIps = overlayIps,
            lanIps = lanIps,
            globalIpv6s = globalIpv6s,
            interfaces = scanned,
            preferredChannel = preferred,
            summaryLabel = summary,
            yellowCardWarning = yellowCard
        )
    }

    private fun isPrivateIpv4(b0: Int, b1: Int): Boolean =
        b0 == 10 || (b0 == 172 && b1 in 16..31) || (b0 == 192 && b1 == 168)

    private fun stripScopeId(ip: String): String {
        val idx = ip.indexOf('%')
        return if (idx > 0) ip.substring(0, idx) else ip
    }
}
