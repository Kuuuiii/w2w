package com.w2w.app.network

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Build
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.LanBeacon
import com.w2w.app.protocol.W2wProtocol
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.MulticastSocket
import java.net.NetworkInterface
import java.net.SocketTimeoutException
import java.nio.charset.StandardCharsets
import java.util.concurrent.ConcurrentHashMap

data class DiscoveredPeer(
    val deviceId: String,
    val deviceName: String,
    val platform: String,
    val primaryIp: String,
    val signalPort: Int,
    val hostReady: Boolean,
    val overlayIps: List<String>,
    val pubkeyFp: String,
    val channelKind: ChannelKind,
    val lastSeenMs: Long
)

/**
 * L1 局域网 UDP 47820 自动发现服务（含 MulticastSocket 组播加入、子网定向广播与 WifiManager.MulticastLock 管理）。
 * 每 2 秒广播轻量 JSON 信标，自动发现同局域网及 Overlay 节点。
 */
class LanDiscoveryManager(
    private val context: Context,
    private val localDeviceId: String,
    private val localDeviceName: String,
    private val pubkeyFp: String
) {
    private val _peers = MutableStateFlow<List<DiscoveredPeer>>(emptyList())
    val peers: StateFlow<List<DiscoveredPeer>> = _peers.asStateFlow()

    private val peerMap = ConcurrentHashMap<String, DiscoveredPeer>()
    private var multicastLock: WifiManager.MulticastLock? = null
    private var receiveSocket: DatagramSocket? = null
    private var receiveJob: Job? = null
    private var broadcastJob: Job? = null

    @Volatile
    private var currentSignalPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT

    @Volatile
    private var currentHostReady: Boolean = false

    @Volatile
    private var currentOverlayIps: List<String> = emptyList()

    @Volatile
    private var currentWiredUsbIps: List<String> = emptyList()

    fun updateLocalHostState(
        signalPort: Int,
        hostReady: Boolean,
        overlayIps: List<String>,
        wiredUsbIps: List<String> = emptyList()
    ) {
        currentSignalPort = signalPort
        currentHostReady = hostReady
        currentOverlayIps = overlayIps
        currentWiredUsbIps = wiredUsbIps
    }

    fun start(scope: CoroutineScope) {
        if (receiveJob?.isActive == true) return
        AppLogger.i("LanDiscovery", "Starting UDP discovery on port ${W2wProtocol.UDP_DISCOVERY_PORT}")
        acquireMulticastLock()

        receiveJob = scope.launch(Dispatchers.IO) {
            val socket = openDiscoveryReceiveSocket() ?: return@launch
            receiveSocket = socket
            val buf = ByteArray(4096)

            try {
                while (isActive) {
                    val packet = DatagramPacket(buf, buf.size)
                    try {
                        socket.receive(packet)
                        val json = String(packet.data, 0, packet.length, StandardCharsets.UTF_8)
                        val beacon = runCatching { LanBeacon.fromJsonString(json) }.getOrNull()
                        if (beacon != null && beacon.deviceId != localDeviceId) {
                            val senderIp = packet.address?.hostAddress?.substringBefore('%') ?: continue
                            val preferredOverlay = beacon.overlayIps.firstOrNull()
                            val isSameUsbSubnet = isSameSlash24Subnet(senderIp, currentWiredUsbIps)
                            val channel = when {
                                isSameUsbSubnet -> ChannelKind.WIRED_USB
                                preferredOverlay != null && currentOverlayIps.isNotEmpty() -> ChannelKind.OVERLAY
                                senderIp.contains(':') -> ChannelKind.IPV6
                                else -> ChannelKind.LAN
                            }
                            val targetIp = if (channel == ChannelKind.OVERLAY && preferredOverlay != null) {
                                preferredOverlay
                            } else {
                                senderIp
                            }
                            val isNew = !peerMap.containsKey(beacon.deviceId)
                            peerMap[beacon.deviceId] = DiscoveredPeer(
                                deviceId = beacon.deviceId,
                                deviceName = beacon.deviceName,
                                platform = beacon.platform,
                                primaryIp = targetIp,
                                signalPort = beacon.signalPort,
                                hostReady = beacon.hostReady,
                                overlayIps = beacon.overlayIps,
                                pubkeyFp = beacon.pubkeyFp.orEmpty(),
                                channelKind = channel,
                                lastSeenMs = System.currentTimeMillis()
                            )
                            if (isNew) {
                                AppLogger.i(
                                    "LanDiscovery",
                                    "Discovered peer '${beacon.deviceName}' (${beacon.platform}) at $targetIp:${beacon.signalPort} [${channel.wireName}]"
                                )
                            }
                            publishSortedPeers()
                        }
                    } catch (_: SocketTimeoutException) {
                        pruneStalePeers()
                    } catch (_: Throwable) {
                        if (!isActive) break
                    }
                }
            } finally {
                runCatching { socket.close() }
                if (receiveSocket === socket) receiveSocket = null
            }
        }

        broadcastJob = scope.launch(Dispatchers.IO) {
            val sendSocket = runCatching {
                DatagramSocket().apply { broadcast = true }
            }.getOrNull() ?: return@launch
            try {
                val broadcastAddr = InetAddress.getByName("255.255.255.255")
                val multicastAddr = InetAddress.getByName(W2wProtocol.LAN_MULTICAST_ADDR_V4)
                while (isActive) {
                    val beacon = LanBeacon(
                        deviceId = localDeviceId,
                        deviceName = localDeviceName,
                        platform = W2wProtocol.PLATFORM_ANDROID,
                        signalPort = currentSignalPort,
                        hostReady = currentHostReady,
                        overlayIps = currentOverlayIps,
                        pubkeyFp = pubkeyFp
                    )
                    val payload = beacon.toJsonString().toByteArray(StandardCharsets.UTF_8)

                    val targets = LinkedHashSet<InetAddress>().apply {
                        addAll(collectDirectedSubnetBroadcasts())
                        add(broadcastAddr)
                        add(multicastAddr)
                    }
                    for (dest in targets) {
                        val pkt = DatagramPacket(
                            payload,
                            payload.size,
                            dest,
                            W2wProtocol.UDP_DISCOVERY_PORT
                        )
                        runCatching { sendSocket.send(pkt) }
                    }
                    pruneStalePeers()
                    delay(2000L)
                }
            } finally {
                runCatching { sendSocket.close() }
            }
        }
    }

    private fun openDiscoveryReceiveSocket(): DatagramSocket? {
        val multicastSocket = runCatching {
            MulticastSocket(null).apply {
                reuseAddress = true
                broadcast = true
                soTimeout = 1500
                bind(InetSocketAddress(W2wProtocol.UDP_DISCOVERY_PORT))
                joinMulticastBestEffort(this)
            }
        }.onFailure { err ->
            AppLogger.w("LanDiscovery", "MulticastSocket init failed (${err.message}); falling back to DatagramSocket")
        }.getOrNull()
        if (multicastSocket != null) return multicastSocket

        return runCatching {
            DatagramSocket(null).apply {
                reuseAddress = true
                broadcast = true
                soTimeout = 1500
                bind(InetSocketAddress(W2wProtocol.UDP_DISCOVERY_PORT))
            }
        }.onFailure { err ->
            AppLogger.w("LanDiscovery", "Failed to bind UDP discovery socket: ${err.message}")
        }.getOrNull()
    }

    private fun joinMulticastBestEffort(socket: MulticastSocket) {
        val group = InetAddress.getByName(W2wProtocol.LAN_MULTICAST_ADDR_V4)
        val wifiIface = findPrimaryMulticastInterface()
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && wifiIface != null) {
                socket.joinGroup(InetSocketAddress(group, W2wProtocol.UDP_DISCOVERY_PORT), wifiIface)
            } else if (wifiIface != null) {
                socket.joinGroup(InetSocketAddress(group, W2wProtocol.UDP_DISCOVERY_PORT), wifiIface)
            } else {
                @Suppress("DEPRECATION")
                socket.joinGroup(group)
            }
            AppLogger.i(
                "LanDiscovery",
                "Joined multicast group ${W2wProtocol.LAN_MULTICAST_ADDR_V4} (iface=${wifiIface?.name ?: "default"})"
            )
        }.onFailure { err ->
            // Retry default joinGroup once before giving up gracefully
            runCatching {
                @Suppress("DEPRECATION")
                socket.joinGroup(group)
            }.onFailure {
                AppLogger.w("LanDiscovery", "Multicast group join skipped: ${err.message}")
            }
        }
    }

    private fun findPrimaryMulticastInterface(): NetworkInterface? {
        return runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return null
            var fallback: NetworkInterface? = null
            while (ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                if (!iface.isUp || iface.isLoopback || !iface.supportsMulticast()) continue
                if (OverlayScanner.isIgnoredOrCellularInterface(iface.name)) continue
                val hasIpv4 = iface.interfaceAddresses.any { it.address is Inet4Address }
                if (!hasIpv4) continue
                val lower = iface.name.lowercase()
                if (OverlayScanner.isWiredUsbInterface(lower)) {
                    return iface
                }
                if (lower.startsWith("wlan")) {
                    fallback = iface
                } else if (fallback == null) {
                    fallback = iface
                }
            }
            fallback
        }.getOrNull()
    }

    private fun collectDirectedSubnetBroadcasts(): List<InetAddress> {
        val results = mutableListOf<InetAddress>()
        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return results
            while (ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                if (OverlayScanner.isIgnoredOrCellularInterface(iface.name)) continue
                for (ifAddr in iface.interfaceAddresses) {
                    val bcast = ifAddr.broadcast
                    if (bcast is Inet4Address && !bcast.isLoopbackAddress) {
                        results.add(bcast)
                    }
                }
            }
        }
        return results
    }

    fun stop() {
        AppLogger.i("LanDiscovery", "Stopping UDP discovery")
        receiveJob?.cancel()
        broadcastJob?.cancel()
        receiveJob = null
        broadcastJob = null
        runCatching { receiveSocket?.close() }
        receiveSocket = null
        releaseMulticastLock()
    }

    private fun pruneStalePeers() {
        val now = System.currentTimeMillis()
        var removed = false
        val iter = peerMap.entries.iterator()
        while (iter.hasNext()) {
            val entry = iter.next()
            if (now - entry.value.lastSeenMs > 8000L) {
                iter.remove()
                removed = true
            }
        }
        if (removed) publishSortedPeers()
    }

    private fun publishSortedPeers() {
        val sorted = peerMap.values.sortedWith(
            compareByDescending<DiscoveredPeer> { it.hostReady }
                .thenBy { it.channelKind.ordinal }
                .thenBy { it.deviceName.lowercase() }
        )
        _peers.value = sorted
    }

    private fun acquireMulticastLock() {
        runCatching {
            val wifiManager = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            if (multicastLock == null && wifiManager != null) {
                multicastLock = wifiManager.createMulticastLock("w2w_lan_discovery").apply {
                    setReferenceCounted(false)
                }
            }
            if (multicastLock?.isHeld == false) {
                multicastLock?.acquire()
            }
        }
    }

    private fun isSameSlash24Subnet(senderIp: String, localUsbIps: List<String>): Boolean {
        if (localUsbIps.isEmpty() || senderIp.contains(':')) return false
        val senderPrefix = senderIp.substringBeforeLast('.', missingDelimiterValue = "")
        if (senderPrefix.isEmpty()) return false
        return localUsbIps.any { usbIp ->
            !usbIp.contains(':') && usbIp.substringBeforeLast('.', missingDelimiterValue = "") == senderPrefix
        }
    }

    private fun releaseMulticastLock() {
        runCatching {
            if (multicastLock?.isHeld == true) {
                multicastLock?.release()
            }
        }
    }
}
