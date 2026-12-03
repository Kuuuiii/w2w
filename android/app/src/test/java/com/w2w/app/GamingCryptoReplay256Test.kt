package com.w2w.app

import com.w2w.app.network.GamingCongestionController
import com.w2w.app.network.GamingEnvelopeCipher
import com.w2w.app.network.GamingUdpProtocol
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class GamingCryptoReplay256Test {

    private fun newCipherPair(): Pair<GamingEnvelopeCipher, GamingEnvelopeCipher> {
        val k1 = ByteArray(16) { (it + 1).toByte() }
        val s1 = ByteArray(4) { (it + 10).toByte() }
        val k2 = ByteArray(16) { (it + 33).toByte() }
        val s2 = ByteArray(4) { (it + 40).toByte() }
        return GamingEnvelopeCipher(k1, s1, k2, s2) to GamingEnvelopeCipher(k2, s2, k1, s1)
    }

    @Test
    fun replayWindow256_acceptsAll256OutOfOrderAndRejectsDuplicatesAnd256OrOlder() {
        val (tx, rx) = newCipherPair()
        val pt = "replay-256".toByteArray()
        val wire = ByteArray(128)
        val outPt = ByteArray(128)

        fun seal(seq: Long): Pair<ByteArray, Int> {
            val buf = ByteArray(128)
            val len = tx.sealInto(
                GamingUdpProtocol.MAGIC_MEDIA,
                GamingUdpProtocol.PKT_MEDIA_DATA,
                packetSeq = seq,
                plaintext = pt,
                plaintextLen = pt.size,
                outPacket = buf
            )
            return buf to len
        }

        // First receive packet seq = 300 -> window covers [45..300] (diff 0..255)
        val (w300, l300) = seal(300L)
        assertNotNull(rx.openInto(w300, l300, outPt))
        // Duplicate at maxRxSeq must fail
        assertNull(rx.openInto(w300, l300, outPt))

        // seq = 44 (diff = 256) MUST be rejected!
        val (w44, l44) = seal(44L)
        assertNull("diff == 256 must be rejected", rx.openInto(w44, l44, outPt))

        // seq = 45 (diff = 255, exact boundary of 256-pkt window) MUST succeed once, then reject duplicate!
        val (w45, l45) = seal(45L)
        assertNotNull("diff == 255 must be accepted inside 256-pkt window", rx.openInto(w45, l45, outPt))
        assertNull("Duplicate at diff == 255 must be rejected", rx.openInto(w45, l45, outPt))

        // Test every word boundary (diff = 63, 64, 127, 128, 191, 192, 254)
        for (diff in listOf(63L, 64L, 127L, 128L, 191L, 192L, 254L)) {
            val seq = 300L - diff
            val (w, l) = seal(seq)
            assertNotNull("Out-of-order seq=$seq (diff=$diff) should be accepted", rx.openInto(w, l, outPt))
            assertNull("Replay of seq=$seq (diff=$diff) must be rejected", rx.openInto(w, l, outPt))
        }

        // Advance maxRxSeq by 65 (cross-word shift: wordShift=1, bitShift=1) -> maxRxSeq = 365
        val (w365, l365) = seal(365L)
        assertNotNull(rx.openInto(w365, l365, outPt))

        // Previously seen seq = 300 (now diff = 65) MUST still be rejected as duplicate!
        assertNull("Previously accepted seq=300 must remain marked after shift=65", rx.openInto(w300, l300, outPt))
        // Previously seen seq = 172 (300-128, now diff = 193) MUST still be rejected!
        val (w172, l172) = seal(172L)
        assertNull("Previously accepted seq=172 must remain marked after shift=65", rx.openInto(w172, l172, outPt))
        // Unseen seq = 110 (diff = 255 from 365) MUST succeed!
        val (w110, l110) = seal(110L)
        assertNotNull("Unseen seq=110 (diff=255) must be accepted", rx.openInto(w110, l110, outPt))
        // Unseen seq = 109 (diff = 256 from 365) MUST be rejected!
        val (w109, l109) = seal(109L)
        assertNull("seq=109 (diff=256) must be rejected", rx.openInto(w109, l109, outPt))

        // Jump by >= 256 (seq = 1000) clears old window cleanly
        val l1000 = tx.sealInto(GamingUdpProtocol.MAGIC_MEDIA, GamingUdpProtocol.PKT_MEDIA_DATA, 1000L, pt, pt.size, wire)
        assertNotNull(rx.openInto(wire, l1000, outPt))
        val (w744, l744) = seal(744L)
        assertNull("diff == 256 after jump must be rejected", rx.openInto(w744, l744, outPt))
        val (w745, l745) = seal(745L)
        assertNotNull("diff == 255 after jump must be accepted", rx.openInto(w745, l745, outPt))
    }

    @Test
    fun congestionController_raisesBitrateCeilingTo80Mbps() {
        val cc = GamingCongestionController(initialBitrateBps = 80_000_000)
        assertEquals(80_000_000, cc.targetBitrateBps)
        assertEquals(80_000_000, cc.recommendedBitrateBps)

        cc.setTargetBitrateKbps(100_000)
        assertEquals(80_000_000, cc.targetBitrateBps)

        cc.resetBitrateKbps(60_000)
        assertEquals(60_000_000, cc.targetBitrateBps)
        assertEquals(60_000_000, cc.recommendedBitrateBps)
    }
}
