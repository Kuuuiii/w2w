package com.w2w.app

import com.w2w.app.network.ChannelKind
import com.w2w.app.network.OverlayScanner
import com.w2w.app.network.ScannedInterface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress

class OverlayScannerTest {

    @Test
    fun cellularCgnatAndCellularIpv6_neverClassifiedAsOverlay() {
        // China carrier CGNAT on rmnet_data0 must be CELLULAR, never OVERLAY
        val carrierCgnat = InetAddress.getByName("100.78.131.79")
        assertEquals(
            ChannelKind.CELLULAR,
            OverlayScanner.classifyAddress("rmnet_data0", carrierCgnat, "100.78.131.79")
        )
        assertEquals(
            ChannelKind.CELLULAR,
            OverlayScanner.classifyAddress("r_rmnet_data1", carrierCgnat, "100.78.131.79")
        )
        assertEquals(
            ChannelKind.CELLULAR,
            OverlayScanner.classifyAddress("v4-rmnet_data0", carrierCgnat, "100.78.131.79")
        )
        assertEquals(
            ChannelKind.CELLULAR,
            OverlayScanner.classifyAddress("v4-r_rmnet_data0", carrierCgnat, "100.78.131.79")
        )

        // Cellular global IPv6 must be CELLULAR (never OVERLAY, never mixed ahead of Wi-Fi IPv6)
        val cellV6 = InetAddress.getByName("240e:573:1234::8")
        assertEquals(
            ChannelKind.CELLULAR,
            OverlayScanner.classifyAddress("rmnet_data0", cellV6, "240e:573:1234::8")
        )
        assertEquals(
            ChannelKind.CELLULAR,
            OverlayScanner.classifyAddress("ccmni0", cellV6, "240e:573:1234::8")
        )
    }

    @Test
    fun localVpnProxyTun_excludedFromOverlay_whileMeshInterfacesClassifiedProperly() {
        // Local proxy VPN TUN addresses must be UNKNOWN (NOT OVERLAY)
        val proxy172 = InetAddress.getByName("172.30.200.1")
        assertEquals(
            ChannelKind.UNKNOWN,
            OverlayScanner.classifyAddress("tun0", proxy172, "172.30.200.1")
        )
        val proxy198 = InetAddress.getByName("198.18.0.1")
        assertEquals(
            ChannelKind.UNKNOWN,
            OverlayScanner.classifyAddress("tun0", proxy198, "198.18.0.1")
        )
        val proxy10 = InetAddress.getByName("10.0.0.2")
        assertEquals(
            ChannelKind.UNKNOWN,
            OverlayScanner.classifyAddress("utun0", proxy10, "10.0.0.2")
        )

        // Real mesh CGNAT on generic tun0 & explicit tailscale0 -> OVERLAY
        val tailscaleIp = InetAddress.getByName("100.100.1.2")
        assertEquals(
            ChannelKind.OVERLAY,
            OverlayScanner.classifyAddress("tailscale0", tailscaleIp, "100.100.1.2")
        )
        assertEquals(
            ChannelKind.OVERLAY,
            OverlayScanner.classifyAddress("tun0", tailscaleIp, "100.100.1.2")
        )
        val tailscaleUla = InetAddress.getByName("fd7a:115c:a1e0::1234")
        assertEquals(
            ChannelKind.OVERLAY,
            OverlayScanner.classifyAddress("tun0", tailscaleUla, "fd7a:115c:a1e0::1234")
        )

        // Explicit mesh prefixes remain OVERLAY even with non-CGNAT private ranges
        val wgIp = InetAddress.getByName("10.66.0.2")
        assertEquals(
            ChannelKind.OVERLAY,
            OverlayScanner.classifyAddress("wg0", wgIp, "10.66.0.2")
        )
        val ztIp = InetAddress.getByName("10.147.20.5")
        assertEquals(
            ChannelKind.OVERLAY,
            OverlayScanner.classifyAddress("zt0", ztIp, "10.147.20.5")
        )
        val etIp = InetAddress.getByName("10.126.126.2")
        assertEquals(
            ChannelKind.OVERLAY,
            OverlayScanner.classifyAddress("easytier0", etIp, "10.126.126.2")
        )

        // Normal Wi-Fi LAN IPv4 & Global IPv6
        val wlanV4 = InetAddress.getByName("192.168.5.22")
        assertEquals(
            ChannelKind.LAN,
            OverlayScanner.classifyAddress("wlan0", wlanV4, "192.168.5.22")
        )
        val wlanV6 = InetAddress.getByName("240e:390:abcd::22")
        assertEquals(
            ChannelKind.IPV6,
            OverlayScanner.classifyAddress("wlan0", wlanV6, "240e:390:abcd::22")
        )
    }

    @Test
    fun virtualSystemInterfaces_ignoredCompletely() {
        val ip = InetAddress.getByName("192.168.49.1")
        for (iface in listOf("dummy0", "p2p-wlan0-0", "ap_br_wlan2", "swlan0", "epdg0", "ims0")) {
            assertEquals(
                "Expected $iface to be UNKNOWN",
                ChannelKind.UNKNOWN,
                OverlayScanner.classifyAddress(iface, ip, "192.168.49.1")
            )
        }
    }

    @Test
    fun buildProfile_prioritizesWlanAndNeverMislabelsProxyVpnOrCellular() {
        val scanned = listOf(
            ScannedInterface("usb0", "192.168.42.10", ChannelKind.LAN),
            ScannedInterface("eth0", "192.168.2.15", ChannelKind.LAN),
            ScannedInterface("wlan0", "192.168.5.22", ChannelKind.LAN),
            ScannedInterface("rmnet_data0", "100.78.131.79", ChannelKind.CELLULAR),
            ScannedInterface("rmnet_data0", "240e:573:aaaa::1", ChannelKind.CELLULAR),
            ScannedInterface("eth0", "240e:390:2222::2", ChannelKind.IPV6),
            ScannedInterface("wlan0", "240e:390:1111::1", ChannelKind.IPV6)
        )

        // Even with hasSystemVpnTransport = true (local proxy VPN), hasOverlay must be false
        val profile = OverlayScanner.buildProfile(
            isWifi = true,
            isCellular = false,
            hasSystemVpnTransport = true,
            scanned = scanned
        )

        assertFalse(profile.hasOverlay)
        assertTrue(profile.overlayIps.isEmpty())
        assertEquals(ChannelKind.LAN, profile.preferredChannel)
        // v1.4.0: Wired/USB interfaces (usb0, eth0) rank at Rank 0 ahead of wlan0 (Rank 1)
        assertEquals(listOf("192.168.42.10", "192.168.2.15", "192.168.5.22"), profile.lanIps)
        // Wired eth0 IPv6 ranks ahead of wlan0, and cellular IPv6 is excluded while on Wi-Fi/Wired
        assertEquals(listOf("240e:390:2222::2", "240e:390:1111::1"), profile.globalIpv6s)
        assertNull(profile.yellowCardWarning)
    }

    @Test
    fun buildProfile_cellularWithCarrierCgnatShowsYellowCard() {
        val scanned = listOf(
            ScannedInterface("rmnet_data0", "100.78.131.79", ChannelKind.CELLULAR)
        )
        val profile = OverlayScanner.buildProfile(
            isWifi = false,
            isCellular = true,
            hasSystemVpnTransport = true,
            scanned = scanned
        )
        assertFalse(profile.hasOverlay)
        assertEquals(ChannelKind.CELLULAR, profile.preferredChannel)
        assertNotNull(profile.yellowCardWarning)
    }
}
