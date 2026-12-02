package com.w2w.app

import com.w2w.app.log.AppLogger
import com.w2w.app.log.LogLevel
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.qr.ParsedDirectTarget
import com.w2w.app.qr.QrTools
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class QrAndLoggerTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    @Test
    fun parseDirectTarget_ipv4WithAndWithoutPortAndOverlay() {
        val lanWithPort = QrTools.parseDirectTarget("192.168.1.88:49000").getOrThrow()
        assertEquals(ParsedDirectTarget.DirectAddress("192.168.1.88", 49000, "lan"), lanWithPort)

        val lanDefaultPort = QrTools.parseDirectTarget(" 192.168.1.88 ").getOrThrow()
        assertEquals(
            ParsedDirectTarget.DirectAddress("192.168.1.88", W2wProtocol.DEFAULT_SIGNAL_PORT, "lan"),
            lanDefaultPort
        )

        val overlayV4 = QrTools.parseDirectTarget("100.80.12.34:47821").getOrThrow()
        assertEquals(ParsedDirectTarget.DirectAddress("100.80.12.34", 47821, "overlay"), overlayV4)

        val overlayScheme = QrTools.parseDirectTarget("w2w://100.127.0.5").getOrThrow()
        assertEquals(
            ParsedDirectTarget.DirectAddress("100.127.0.5", W2wProtocol.DEFAULT_SIGNAL_PORT, "overlay"),
            overlayScheme
        )
    }

    @Test
    fun parseDirectTarget_ipv6BracketedBareAndOverlay() {
        val bracketedWithPort = QrTools.parseDirectTarget("[240e:390::1]:51234").getOrThrow()
        assertEquals(ParsedDirectTarget.DirectAddress("240e:390::1", 51234, "ipv6"), bracketedWithPort)

        val bracketedNoPort = QrTools.parseDirectTarget("[240e:390::1]").getOrThrow()
        assertEquals(
            ParsedDirectTarget.DirectAddress("240e:390::1", W2wProtocol.DEFAULT_SIGNAL_PORT, "ipv6"),
            bracketedNoPort
        )

        val bareV6 = QrTools.parseDirectTarget("240e:390::1").getOrThrow()
        assertEquals(
            ParsedDirectTarget.DirectAddress("240e:390::1", W2wProtocol.DEFAULT_SIGNAL_PORT, "ipv6"),
            bareV6
        )

        val overlayV6 = QrTools.parseDirectTarget("w2w://[fd7a:115c:a1e0::12]:47821").getOrThrow()
        assertEquals(
            ParsedDirectTarget.DirectAddress("fd7a:115c:a1e0::12", 47821, "overlay"),
            overlayV6
        )

        val bareOverlayV6 = QrTools.parseDirectTarget("fd7a:115c:a1e0::99").getOrThrow()
        assertEquals(
            ParsedDirectTarget.DirectAddress("fd7a:115c:a1e0::99", W2wProtocol.DEFAULT_SIGNAL_PORT, "overlay"),
            bareOverlayV6
        )
    }

    @Test
    fun parseDirectTarget_offlineCodeTrimsWhitespaceAndScheme() {
        val raw = "  w2w1:abcDEF_123\n456  "
        val parsed = QrTools.parseDirectTarget(raw).getOrThrow()
        assertEquals(ParsedDirectTarget.OfflineCode("w2w1:abcDEF_123456"), parsed)

        val withScheme = QrTools.parseDirectTarget("w2w://w2w1:xyz789").getOrThrow()
        assertEquals(ParsedDirectTarget.OfflineCode("w2w1:xyz789"), withScheme)
    }

    @Test
    fun parseDirectTarget_rejectsInvalidInputs() {
        val invalidInputs = listOf(
            "",
            "   ",
            "w2w://",
            "w2w1:",
            "not-an-address",
            "https://example.com",
            "999.168.1.1:47821",
            "192.168.1.1:0",
            "192.168.1.1:70000",
            "192.168.1.1:abc",
            "[240e:390::1",
            "[240e:390::1]:99999",
            "240e:::1",
            "[not_ipv6]:47821"
        )
        for (input in invalidInputs) {
            val res = QrTools.parseDirectTarget(input)
            assertTrue("Expected failure for '$input'", res.isFailure)
        }
    }

    @Test
    fun appLogger_ringBufferFilteringExportAndRotation() {
        val logDir = tempFolder.newFolder("logs")
        val logFile = File(logDir, "w2w.log")

        // 1. Test ring buffer cap & filtering
        AppLogger.initForTest(file = logFile, maxEntriesLimit = 5, maxFileSizeBytes = 1024L * 1024L)
        for (i in 1..8) {
            AppLogger.i("Net", "info message #$i")
        }
        AppLogger.w("Qr", "warn camera retry")
        AppLogger.e("P2p", "error connection timeout", IllegalStateException("refused"))

        val current = AppLogger.entries.value
        assertEquals(5, current.size)
        assertTrue(current.first().message.contains("#6"))
        assertEquals(LogLevel.ERROR, current.last().level)
        assertTrue(current.last().message.contains("IllegalStateException"))

        val warnsAndErrors = AppLogger.filterEntries(current, minLevel = LogLevel.WARN)
        assertEquals(2, warnsAndErrors.size)
        assertEquals(LogLevel.WARN, warnsAndErrors[0].level)
        assertEquals(LogLevel.ERROR, warnsAndErrors[1].level)

        val searchMatches = AppLogger.filterEntries(current, query = "camera")
        assertEquals(1, searchMatches.size)
        assertEquals("Qr", searchMatches[0].tag)

        val exportedErrors = AppLogger.exportText(minLevel = LogLevel.ERROR)
        assertTrue(exportedErrors.contains("[ERROR] [P2p]"))
        assertFalse(exportedErrors.contains("[WARN]"))

        // 2. Test file rotation with tiny max size
        AppLogger.initForTest(file = logFile, maxEntriesLimit = 100, maxFileSizeBytes = 200L)
        repeat(20) { idx ->
            AppLogger.i("Rotate", "Rotating log payload entry number $idx with extra padding text")
        }
        assertTrue(logFile.exists())
        assertTrue(File(logDir, "w2w.log.1").exists())
        assertTrue(File(logDir, "w2w.log.2").exists())
        assertTrue(File(logDir, "w2w.log.3").exists())
        assertFalse(File(logDir, "w2w.log.4").exists())

        // 3. Test clear()
        AppLogger.clear()
        assertTrue(AppLogger.entries.value.isEmpty())
        assertEquals(0L, logFile.length())
        assertFalse(File(logDir, "w2w.log.1").exists())
    }
}
