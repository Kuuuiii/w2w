package com.w2w.app.network

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import com.w2w.app.protocol.W2wProtocol.DiagnosticSeverity
import com.w2w.app.protocol.W2wProtocol.DiagnosticTriplet
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.NetworkInterface

enum class ChannelKind(val displayName: String, val wireName: String) {
    OVERLAY("Overlay 组网", "overlay"),
    LAN("局域网 LAN", "lan"),
    IPV6("IPv6 直连", "ipv6"),
    CELLULAR("蜂窝移动网", "cellular"),
    UNKNOWN("离线/未知", "unknown")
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
 * 本机网络接口扫描器（L1 / L1.5 / IPv6 / 蜂窝风险评估）。
 *
 * 安全红线：严禁声明或使用任何 Android VpnService！
 * 通过扫描 NetworkInterface.getNetworkInterfaces() 自动借道用户已安装的 Tailscale / EasyTier / ZeroTier / WireGuard (tun0)。
 */
object OverlayScanner {
    private val overlayIfacePrefixes = listOf(
        "tun", "utun", "tailscale", "ts", "zt", "wg", "et", "easytier", "nebula", "ppp"
    )
    private val cellularIfacePrefixes = listOf(
        "rmnet", "ccmni", "pdp", "wwan", "clat", "v4-rmnet"
    )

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

        return buildProfile(
            isWifi = isWifi,
            isCellular = isCellular,
            hasSystemVpnTransport = hasSystemVpnTransport,
            scanned = scanned
        )
    }

    /**
     * 纯函数分类逻辑，便于 JVM 单元测试覆盖所有网段与接口规则。
     */
    fun classifyAddress(ifaceName: String, addr: InetAddress, cleanIp: String): ChannelKind {
        val lowerIface = ifaceName.lowercase()
        if (addr is Inet4Address) {
            val octets = addr.address
            val b0 = octets[0].toInt() and 0xFF
            val b1 = octets[1].toInt() and 0xFF
            val isCgnatOverlay = b0 == 100 && b1 in 64..127 // 100.64.0.0/10 (Tailscale / EasyTier)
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
            // Tailscale IPv6 fd7a:115c:a1e0::/48 或 Overlay 网卡上的 ULA
            if (lowerIp.startsWith("fd7a:115c:a1e0:") ||
                overlayIfacePrefixes.any { lowerIface.startsWith(it) }
            ) {
                return ChannelKind.OVERLAY
            }
            // Global Unicast IPv6: 2000::/3 (首字节 0x20..0x3F)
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
        scanned: List<ScannedInterface>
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

        val summary = buildString {
            when {
                hasOverlay && effectiveWifi -> append("WiFi + Overlay (${overlayIps.firstOrNull() ?: "tun0"})")
                hasOverlay && effectiveCellular -> append("蜂窝 + Overlay 自动借道 (${overlayIps.firstOrNull() ?: "tun0"})")
                hasOverlay -> append("Overlay (${overlayIps.firstOrNull() ?: "tun0"})")
                effectiveWifi && lanIps.isNotEmpty() -> append("WiFi 局域网 (${lanIps.first()})")
                effectiveCellular && globalIpv6s.isNotEmpty() -> append("蜂窝移动网 (IPv6 可用，无 Overlay)")
                effectiveCellular -> append("蜂窝移动网 (CGNAT，无 Overlay)")
                else -> append("未检测到可用局域网或 Overlay")
            }
        }

        // 蜂窝移动网且无 Overlay 时给出网络通道提示
        val yellowCard = if (effectiveCellular && !hasOverlay) {
            DiagnosticTriplet(
                localNet = summary,
                remoteNet = "待连接对端",
                failureReason = "当前处于 4G/5G 蜂窝移动网络（运营商级 CGNAT），且未检测到本机 Overlay 虚拟网口（tun0/Tailscale/EasyTier）。",
                suggestedAction = "作为被控端在纯蜂窝网下 P2P 直连可能被运营商 NAT 阻断；建议连接同一 WiFi，或先打开您本机已安装的 Tailscale / EasyTier / ZeroTier（w2w 将自动借道，不抢占 VPN 槽位）。",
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
