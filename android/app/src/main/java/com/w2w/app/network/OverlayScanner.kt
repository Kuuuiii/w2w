package com.w2w.app.network

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.DiagnosticSeverity
import com.w2w.app.protocol.DiagnosticTriplet
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.NetworkInterface

enum class ChannelKind(val displayName: String, val wireName: String, val labelRes: Int) {
    WIRED_USB("⚡ USB", "usb", R.string.channel_usb),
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
    val yellowCardWarning: DiagnosticTriplet?,
    val wiredUsbIps: List<String> = emptyList()
)

/**
 * Local network interface scanner (L0 USB/Wired / L1 LAN / L1.5 Overlay / IPv6 / cellular advisory).
 * Never declares or uses Android VpnService; reuses existing Tailscale/EasyTier/ZeroTier/WireGuard interfaces.
 */
object OverlayScanner {
    private val virtualIgnoredIfacePrefixes = listOf(
        "epdg", "ims", "dummy", "p2p", "ap_br", "swlan", "vgate", "ovnet", "ifb"
    )
    private val cellularIfacePrefixes = listOf(
        "rmnet", "r_rmnet", "v4-rmnet", "v4-r_rmnet", "ccmni", "pdp", "wwan", "clat"
    )
    private val wiredUsbIfacePrefixes = listOf(
        "rndis", "usb", "ncm", "eth"
    )
    private val explicitMeshIfacePrefixes = listOf(
        "tailscale", "zt", "wg", "et", "easytier", "nebula"
    )
    private val genericTunIfacePrefixes = listOf(
        "tun", "utun"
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
        val fp = "${profile.preferredChannel}|usb=${profile.wiredUsbIps}|lan=${profile.lanIps}|v6=${profile.globalIpv6s}|ov=${profile.overlayIps}|cell=${profile.isCellular}"
        if (fp != lastLoggedFingerprint) {
            lastLoggedFingerprint = fp
            AppLogger.i(
                "OverlayScanner",
                "Network state updated: preferred=${profile.preferredChannel.wireName}, " +
                    "usb=${profile.wiredUsbIps}, lan=${profile.lanIps}, ipv6=${profile.globalIpv6s}, " +
                    "overlay=${profile.overlayIps}, wifi=${profile.isWifi}, cellular=${profile.isCellular}"
            )
        }
        return profile
    }

    /**
     * Pure classification logic for JVM unit tests.
     *
     * Evaluation order:
     * 1. Virtual/system-only prefixes (`epdg`, `ims`, `dummy`, `p2p`, `ap_br`, `swlan`) -> UNKNOWN (IPv4 & IPv6)
     * 2. Cellular prefixes (`rmnet`, `r_rmnet`, `v4-rmnet`, `v4-r_rmnet`, `ccmni`, `pdp`, `wwan`, `clat`) -> CELLULAR (IPv4 & IPv6)
     *    so carrier CGNAT `100.78.x.x` and cellular IPv6 are NEVER mislabeled as OVERLAY or mixed ahead of Wi-Fi IPv6.
     * 3. Explicit mesh prefixes (`tailscale`, `zt`, `wg`, `et`, `easytier`, `nebula`) -> OVERLAY.
     * 4. Generic `tun`/`utun` -> OVERLAY ONLY for mesh CGNAT `100.64.0.0/10` or Tailscale ULA `fd7a:115c:a1e0::/48`
     *    (excludes local proxy VPN TUNs such as `172.16-31.*`, `198.18.*`, `10.*`).
     * 5. Remaining interfaces (`wlan*`, `eth*`, etc.) -> OVERLAY / LAN / Global IPv6.
     */
    fun classifyAddress(ifaceName: String, addr: InetAddress, cleanIp: String): ChannelKind {
        val lowerIface = ifaceName.lowercase()

        // 1 & 2: Check virtual and cellular interface prefixes FIRST for BOTH IPv4 and IPv6
        if (virtualIgnoredIfacePrefixes.any { lowerIface.startsWith(it) }) {
            return ChannelKind.UNKNOWN
        }
        if (cellularIfacePrefixes.any { lowerIface.startsWith(it) }) {
            return ChannelKind.CELLULAR
        }

        val isWiredUsb = isWiredUsbInterface(lowerIface)
        val isExplicitMesh = !isWiredUsb && explicitMeshIfacePrefixes.any { lowerIface.startsWith(it) }
        val isGenericTun = genericTunIfacePrefixes.any { lowerIface.startsWith(it) }

        if (addr is Inet4Address) {
            val octets = addr.address
            val b0 = octets[0].toInt() and 0xFF
            val b1 = octets[1].toInt() and 0xFF
            val isMeshCgnat = b0 == 100 && b1 in 64..127

            if (isExplicitMesh) {
                return ChannelKind.OVERLAY
            }
            if (isGenericTun) {
                // Only classify generic tun/utun as OVERLAY when using mesh CGNAT 100.64.0.0/10.
                // Excludes local proxy VPN TUNs (172.16-31.*, 198.18.*, 10.*).
                return if (isMeshCgnat) ChannelKind.OVERLAY else ChannelKind.UNKNOWN
            }
            if (isMeshCgnat) {
                return ChannelKind.OVERLAY
            }
            if (isPrivateIpv4(b0, b1)) {
                return if (isWiredUsbInterface(lowerIface)) ChannelKind.WIRED_USB else ChannelKind.LAN
            }
            return ChannelKind.UNKNOWN
        }

        if (addr is Inet6Address) {
            val lowerIp = cleanIp.lowercase()
            val isTailscaleUla = lowerIp.startsWith("fd7a:115c:a1e0:")
            val firstByte = addr.address[0].toInt() and 0xFF
            val isGlobalUnicast = firstByte in 0x20..0x3F

            if (isExplicitMesh) {
                return if (isTailscaleUla || isGlobalUnicast || (firstByte and 0xFE) == 0xFC) {
                    ChannelKind.OVERLAY
                } else {
                    ChannelKind.UNKNOWN
                }
            }
            if (isGenericTun) {
                return if (isTailscaleUla) ChannelKind.OVERLAY else ChannelKind.UNKNOWN
            }
            if (isTailscaleUla) {
                return ChannelKind.OVERLAY
            }
            if (isGlobalUnicast) {
                return ChannelKind.IPV6
            }
        }
        return ChannelKind.UNKNOWN
    }

    fun buildProfile(
        isWifi: Boolean,
        isCellular: Boolean,
        @Suppress("UNUSED_PARAMETER") hasSystemVpnTransport: Boolean,
        scanned: List<ScannedInterface>,
        context: Context? = null
    ): LocalNetworkProfile {
        val wiredUsbIps = scanned
            .filter { it.kind == ChannelKind.WIRED_USB }
            .sortedBy { primaryIfaceRank(it.interfaceName) }
            .map { it.ipAddress }
            .distinct()

        val overlayIps = scanned
            .filter { it.kind == ChannelKind.OVERLAY }
            .sortedBy { overlayIfaceRank(it.interfaceName) }
            .map { it.ipAddress }
            .distinct()

        val lanIps = scanned
            .filter { it.kind == ChannelKind.LAN }
            .sortedBy { primaryIfaceRank(it.interfaceName) }
            .map { it.ipAddress }
            .distinct()

        val wifiAndPrimaryIpv6s = scanned
            .filter { it.kind == ChannelKind.IPV6 }
            .sortedBy { primaryIfaceRank(it.interfaceName) }
            .map { it.ipAddress }
            .distinct()

        // Never let generic proxy VPN (TRANSPORT_VPN + non-mesh tun0) trigger hasOverlay
        val hasOverlay = overlayIps.isNotEmpty()
        val hasWiredUsb = wiredUsbIps.isNotEmpty()
        val effectiveWifi = isWifi || lanIps.isNotEmpty() || hasWiredUsb
        val effectiveCellular = isCellular || (!effectiveWifi && scanned.any { it.kind == ChannelKind.CELLULAR })

        // Prioritize Wired/Wi-Fi Global IPv6; only include cellular global IPv6 as fallback when not on Wi-Fi/Wired
        val globalIpv6s = if (wifiAndPrimaryIpv6s.isNotEmpty() || effectiveWifi) {
            wifiAndPrimaryIpv6s
        } else {
            scanned
                .filter { it.kind == ChannelKind.CELLULAR && isGlobalIpv6Literal(it.ipAddress) }
                .map { it.ipAddress }
                .distinct()
        }

        val preferred = when {
            hasWiredUsb -> ChannelKind.WIRED_USB
            hasOverlay -> ChannelKind.OVERLAY
            effectiveWifi && lanIps.isNotEmpty() -> ChannelKind.LAN
            globalIpv6s.isNotEmpty() -> ChannelKind.IPV6
            effectiveCellular -> ChannelKind.CELLULAR
            else -> ChannelKind.UNKNOWN
        }

        val localized = context?.let { LocaleHelper.localizedContext(it) }
        val overlayPrimary = overlayIps.firstOrNull() ?: "tun0"
        val summary = when {
            hasWiredUsb ->
                localized?.getString(R.string.net_summary_usb, wiredUsbIps.first())
                    ?: "USB Wired (${wiredUsbIps.first()})"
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

        val yellowCard = if (effectiveCellular && !hasOverlay && !hasWiredUsb) {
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
            yellowCardWarning = yellowCard,
            wiredUsbIps = wiredUsbIps
        )
    }

    internal fun isWiredUsbInterface(ifaceName: String): Boolean {
        val lower = ifaceName.lowercase()
        return wiredUsbIfacePrefixes.any { lower.startsWith(it) }
    }

    internal fun isIgnoredOrCellularInterface(ifaceName: String): Boolean {
        val lower = ifaceName.lowercase()
        return virtualIgnoredIfacePrefixes.any { lower.startsWith(it) } ||
            cellularIfacePrefixes.any { lower.startsWith(it) }
    }

    internal fun primaryIfaceRank(ifaceName: String): Int {
        val lower = ifaceName.lowercase()
        return when {
            wiredUsbIfacePrefixes.any { lower.startsWith(it) } -> 0
            lower.startsWith("wlan") -> 1
            else -> 2
        }
    }

    private fun overlayIfaceRank(ifaceName: String): Int {
        val lower = ifaceName.lowercase()
        return when {
            explicitMeshIfacePrefixes.any { lower.startsWith(it) } -> 0
            genericTunIfacePrefixes.any { lower.startsWith(it) } -> 1
            else -> 2
        }
    }

    private fun isGlobalIpv6Literal(ip: String): Boolean {
        if (!ip.contains(':')) return false
        val firstHex = ip.substringBefore(':').lowercase()
        return firstHex.startsWith("2") || firstHex.startsWith("3")
    }

    private fun isPrivateIpv4(b0: Int, b1: Int): Boolean =
        b0 == 10 || (b0 == 172 && b1 in 16..31) || (b0 == 192 && b1 == 168)

    private fun stripScopeId(ip: String): String {
        val idx = ip.indexOf('%')
        return if (idx > 0) ip.substring(0, idx) else ip
    }
}
