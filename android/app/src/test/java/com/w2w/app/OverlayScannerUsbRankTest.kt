package com.w2w.app

import com.w2w.app.network.ChannelKind
import com.w2w.app.network.OverlayScanner
import com.w2w.app.network.ScannedInterface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress

class OverlayScannerUsbRankTest {

    @Test
    fun wiredUsbInterfaces_classifyAsWiredUsbAndRank0AboveWlan0() {
        val usbIp = InetAddress.getByName("192.168.42.129")
        val wlanIp = InetAddress.getByName("192.168.1.50")

        for (iface in listOf("rndis0", "usb0", "ncm0", "eth0")) {
            assertEquals(
                "Expected $iface to classify as WIRED_USB",
                ChannelKind.WIRED_USB,
                OverlayScanner.classifyAddress(iface, usbIp, "192.168.42.129")
            )
            assertEquals(
                "Expected $iface to be Rank 0",
                0,
                OverlayScanner.primaryIfaceRank(iface)
            )
            assertTrue(
                "Expected $iface rank < wlan0 rank",
                OverlayScanner.primaryIfaceRank(iface) < OverlayScanner.primaryIfaceRank("wlan0")
            )
        }
        assertEquals(ChannelKind.LAN, OverlayScanner.classifyAddress("wlan0", wlanIp, "192.168.1.50"))
        assertEquals(1, OverlayScanner.primaryIfaceRank("wlan0"))
    }

    @Test
    fun buildProfile_prefersWiredUsbOverOverlayAndWlanAndSuppressesCellularWarning() {
        val scanned = listOf(
            ScannedInterface("wlan0", "192.168.1.50", ChannelKind.LAN),
            ScannedInterface("tailscale0", "100.88.1.2", ChannelKind.OVERLAY),
            ScannedInterface("rndis0", "192.168.42.129", ChannelKind.WIRED_USB),
            ScannedInterface("ncm0", "192.168.43.10", ChannelKind.WIRED_USB),
            ScannedInterface("rmnet_data0", "100.78.131.79", ChannelKind.CELLULAR)
        )
        val profile = OverlayScanner.buildProfile(
            isWifi = false,
            isCellular = true,
            hasSystemVpnTransport = false,
            scanned = scanned
        )

        assertEquals(ChannelKind.WIRED_USB, profile.preferredChannel)
        assertEquals(listOf("192.168.42.129", "192.168.43.10"), profile.wiredUsbIps)
        assertTrue(profile.summaryLabel.contains("192.168.42.129"))
        assertNull("USB tethering must suppress cellular yellow card warning", profile.yellowCardWarning)
    }
}
