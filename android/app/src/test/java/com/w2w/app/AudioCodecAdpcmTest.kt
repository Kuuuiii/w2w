package com.w2w.app

import com.w2w.app.media.AudioCodecAdpcm
import com.w2w.app.protocol.AudioCodec
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.AudioFrameHeader
import com.w2w.app.protocol.W2wProtocol
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.PI
import kotlin.math.log10
import kotlin.math.sin

class AudioCodecAdpcmTest {

    private fun bytesToHex(bytes: ByteArray): String =
        bytes.joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    private fun computeSnrDb(original: ShortArray, decoded: ShortArray): Double {
        require(original.size == decoded.size)
        var signalPower = 0.0
        var noisePower = 0.0
        for (i in original.indices) {
            val s = original[i].toDouble()
            val e = s - decoded[i].toDouble()
            signalPower += s * s
            noisePower += e * e
        }
        if (noisePower <= 1e-9) return 100.0
        return 10.0 * log10(signalPower / noisePower)
    }

    @Test
    fun crossLanguageStereoVector_matchesRustExactBytesAndDecodedPcm() {
        val inputPcm = shortArrayOf(
            0, 1000, 120, 800, 350, 400, 900, -100,
            2100, -900, 4500, -2500, 8000, -5200, 12000, -9000,
            15000, -12000, 11000, -8000, 6000, -3000, 1000, 500,
            -2000, 3500, -6000, 7500, -3000, 4000, -500, 1000
        )
        val expectedHex = "00000000e8030000f7f7f7f7f7f7f7f7c65b2b1a3ba2b3"
        val expectedDecoded = shortArrayOf(
            0, 1000, 11, 989, 41, 959, 104, 896,
            240, 760, 533, 467, 1164, -164, 2521, -1521,
            5431, -4431, 10836, -8173, 5680, -2638, 993, 1045,
            -2050, 3053, -5924, 7313, -3408, 4546, -206, 1024
        )

        val encoder = AudioCodecAdpcm()
        val encoded = encoder.encode(inputPcm, samplesPerChannel = 16, channels = 2)
        assertEquals(23, encoded.size) // 8-byte stereo header + 15 nibble-pair bytes
        assertEquals(expectedHex, bytesToHex(encoded))

        val decoded = AudioCodecAdpcm.decode(encoded, samplesPerChannel = 16, channels = 2)
        assertArrayEquals(expectedDecoded, decoded)
    }

    @Test
    fun stereo480Samples_encodesToExact487BytesAndHighSnr() {
        val samplesPerChannel = 480
        val block0 = ShortArray(samplesPerChannel * 2)
        val block1 = ShortArray(samplesPerChannel * 2)
        for (i in 0 until samplesPerChannel) {
            block0[i * 2] = (sin(2.0 * PI * 440.0 * i / 48_000.0) * 20_000.0).toInt().toShort()
            block0[i * 2 + 1] = (sin(2.0 * PI * 880.0 * i / 48_000.0) * 18_000.0).toInt().toShort()
            val j = i + samplesPerChannel
            block1[i * 2] = (sin(2.0 * PI * 440.0 * j / 48_000.0) * 20_000.0).toInt().toShort()
            block1[i * 2 + 1] = (sin(2.0 * PI * 880.0 * j / 48_000.0) * 18_000.0).toInt().toShort()
        }

        val encoder = AudioCodecAdpcm()
        val encoded0 = encoder.encode(block0, samplesPerChannel = samplesPerChannel, channels = 2)
        assertEquals(487, encoded0.size) // 8-byte header + 479 nibble-pair bytes
        val decoded0 = AudioCodecAdpcm.decode(encoded0, samplesPerChannel = samplesPerChannel, channels = 2)
        assertEquals(block0[0], decoded0[0])
        assertEquals(block0[1], decoded0[1])
        val coldSnrDb = computeSnrDb(block0, decoded0)
        assertTrue("Expected cold-start stereo ADPCM SNR > 22 dB, got $coldSnrDb dB", coldSnrDb > 22.0)

        // Second block has adapted stepIndex -> steady-state SNR > 30 dB
        val encoded1 = encoder.encode(block1, samplesPerChannel = samplesPerChannel, channels = 2)
        assertEquals(487, encoded1.size)
        val decoded1 = AudioCodecAdpcm.decode(encoded1, samplesPerChannel = samplesPerChannel, channels = 2)
        val steadySnrDb = computeSnrDb(block1, decoded1)
        assertTrue("Expected steady-state stereo ADPCM SNR > 30 dB, got $steadySnrDb dB", steadySnrDb > 30.0)
    }

    @Test
    fun mono480Samples_encodesToExact244BytesAndHighSnr() {
        val samplesPerChannel = 480
        val pcm = ShortArray(samplesPerChannel) { i ->
            (sin(2.0 * PI * 520.0 * i / 48_000.0) * 22_000.0).toInt().toShort()
        }

        val encoder = AudioCodecAdpcm()
        val encoded = encoder.encode(pcm, samplesPerChannel = samplesPerChannel, channels = 1)
        assertEquals(244, encoded.size) // 4-byte header + ceil(479 / 2) = 240 bytes

        val decoded = AudioCodecAdpcm.decode(encoded, samplesPerChannel = samplesPerChannel, channels = 1)
        assertEquals(pcm.size, decoded.size)
        assertEquals(pcm[0], decoded[0])

        val snrDb = computeSnrDb(pcm, decoded)
        assertTrue("Expected mono ADPCM SNR > 25 dB, got $snrDb dB", snrDb > 25.0)
    }

    @Test
    fun packetLossSelfSync_droppedBlockDoesNotCorruptNextBlock() {
        val encoder = AudioCodecAdpcm()
        val blocks = (0 until 3).map { blockIdx ->
            ShortArray(480 * 2) { idx ->
                val globalSample = blockIdx * 480 + (idx / 2)
                val freq = if (idx % 2 == 0) 440.0 else 660.0
                (sin(2.0 * PI * freq * globalSample / 48_000.0) * 20_000.0).toInt().toShort()
            }
        }

        val encoded0 = encoder.encode(blocks[0], 480, 2)
        encoder.encode(blocks[1], 480, 2) // Simulate packet #1 dropped on the wire!
        val encoded2 = encoder.encode(blocks[2], 480, 2)

        val decoded0 = AudioCodecAdpcm.decode(encoded0, 480, 2)
        val decoded2 = AudioCodecAdpcm.decode(encoded2, 480, 2)

        assertEquals(blocks[2][0], decoded2[0])
        assertEquals(blocks[2][1], decoded2[1])
        assertTrue(computeSnrDb(blocks[0], decoded0) > 25.0)
        assertTrue("Block #2 after dropped packet #1 must self-sync with SNR > 25 dB", computeSnrDb(blocks[2], decoded2) > 25.0)
    }

    @Test
    fun audioFrameHeader_exact20ByteBigEndianWaWireFormat() {
        val payload = ByteArray(487) { ((it * 29 + 7) and 0xFF).toByte() }
        val header = AudioFrameHeader(
            codec = AudioCodec.ADPCM.code,
            channels = 2,
            sampleRateHz = 48_000,
            samplesPerChannel = 480,
            seq = 0x01020304L,
            timestampMsLow = 0x11223344L,
            payloadLen = payload.size
        )
        val frame = AudioFrame(header, payload)
        val wire = frame.encode()

        assertEquals(W2wProtocol.AUDIO_FRAME_HEADER_SIZE + 487, wire.size)
        assertEquals('W'.code.toByte(), wire[0])
        assertEquals('A'.code.toByte(), wire[1])
        assertEquals(2.toByte(), wire[2])
        assertEquals(2.toByte(), wire[3])
        assertEquals(0xBB.toByte(), wire[4])
        assertEquals(0x80.toByte(), wire[5])
        assertEquals(0x01.toByte(), wire[6])
        assertEquals(0xE0.toByte(), wire[7])
        assertArrayEquals(byteArrayOf(0x01, 0x02, 0x03, 0x04), wire.copyOfRange(8, 12))
        assertArrayEquals(byteArrayOf(0x11, 0x22, 0x33, 0x44), wire.copyOfRange(12, 16))
        assertArrayEquals(byteArrayOf(0x00, 0x00, 0x01, 0xE7.toByte()), wire.copyOfRange(16, 20))

        val decoded = AudioFrame.decode(wire)
        assertEquals(frame, decoded)
        assertEquals(AudioCodec.ADPCM, decoded.header.audioCodec)
    }
}
