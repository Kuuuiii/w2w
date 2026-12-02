package com.w2w.app

import com.w2w.app.ui.components.PrivacyMaskUtils
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PrivacyMaskTest {

    @Test
    fun maskIp_handlesIpv4Ipv6AndEndpoints() {
        assertEquals("•••.•••.•••.•••", PrivacyMaskUtils.maskIp("192.168.1.25"))
        assertEquals("•••.•••.•••.•••:•••••", PrivacyMaskUtils.maskIp("192.168.1.25:47821"))
        assertEquals("•••.•••.•••.•••:•••••", PrivacyMaskUtils.maskIp("100.88.12.34:47821"))
        assertEquals("••••:••••", PrivacyMaskUtils.maskIp("240e:390:abcd::1"))
        assertEquals("[••••:••••]", PrivacyMaskUtils.maskIp("[240e:390::1]"))
        assertEquals("[••••:••••]:•••••", PrivacyMaskUtils.maskIp("[240e:390::1]:47821"))
        assertEquals("[••••:••••]:•••••", PrivacyMaskUtils.maskIp("[fd7a:115c:a1e0::12]:47821"))
        assertEquals("", PrivacyMaskUtils.maskIp("   "))
    }

    @Test
    fun maskCode_redactsOfflineConnectionCodePayload() {
        assertEquals(
            "w2w1:••••••••••••",
            PrivacyMaskUtils.maskCode("w2w1:eJxLzs8tKEotLsjJSSxJLEpVsqpWKk5Nzs9LBgCXYgo2")
        )
        assertEquals("••••••••••••", PrivacyMaskUtils.maskCode("some-arbitrary-token"))
        assertEquals("", PrivacyMaskUtils.maskCode(""))
    }

    @Test
    fun maskAddressesInText_redactsEmbeddedIpsWhilePreservingLabels() {
        val wifiSummary = "Wi-Fi LAN (192.168.50.10)"
        val maskedWifi = PrivacyMaskUtils.maskAddressesInText(wifiSummary)
        assertEquals("Wi-Fi LAN (•••.•••.•••.•••)", maskedWifi)
        assertFalse(maskedWifi.contains("192.168"))

        val overlaySummary = "Wi-Fi + Overlay (100.100.1.5)"
        val maskedOverlay = PrivacyMaskUtils.maskAddressesInText(overlaySummary)
        assertEquals("Wi-Fi + Overlay (•••.•••.•••.•••)", maskedOverlay)

        val v6Status = "Connecting to [240e:390::1]:47821…"
        val maskedV6 = PrivacyMaskUtils.maskAddressesInText(v6Status)
        assertTrue(maskedV6.contains("[••••:••••]:•••••"))
        assertFalse(maskedV6.contains("240e"))
    }

    @Test
    fun looksLikeIpOrEndpoint_detectsEndpointsWithoutFalsePositivesOnHostnames() {
        assertTrue(PrivacyMaskUtils.looksLikeIpOrEndpoint("192.168.1.5:47821"))
        assertTrue(PrivacyMaskUtils.looksLikeIpOrEndpoint("[240e:390::1]:47821"))
        assertTrue(PrivacyMaskUtils.looksLikeIpOrEndpoint("fd7a:115c:a1e0::7"))
        assertFalse(PrivacyMaskUtils.looksLikeIpOrEndpoint("Pixel 9 Pro"))
        assertFalse(PrivacyMaskUtils.looksLikeIpOrEndpoint("MacBook-Pro"))
    }
}
