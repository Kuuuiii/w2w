package com.w2w.app

import com.w2w.app.media.AudioCodecAdpcm
import com.w2w.app.media.AudioPlcConcealer
import com.w2w.app.media.HostAudioCapture
import com.w2w.app.network.GamingUdpProtocol
import com.w2w.app.network.GamingUdpTransport
import com.w2w.app.protocol.AudioCodec
import com.w2w.app.protocol.AudioFrameHeader
import com.w2w.app.protocol.ControlMessage
import com.w2w.app.protocol.DisplayEntry
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.ui.viewer.CapturedMouseState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.sin

class ProtocolV14WireTest {

    @Test
    fun capabilitiesBits11To22_andDynamicLocalCapsProbeAndBit31Safety() {
        assertEquals(1 shl 11, W2wProtocol.CAP_CODEC_AV1)
        assertEquals(1 shl 12, W2wProtocol.CAP_CHROMA_444)
        assertEquals(1 shl 13, W2wProtocol.CAP_FEC_RS)
        assertEquals(1 shl 14, W2wProtocol.CAP_AUDIO_OPUS)
        assertEquals(1 shl 15, W2wProtocol.CAP_BIDIR_MIC)
        assertEquals(1 shl 16, W2wProtocol.CAP_GAMEPAD)
        assertEquals(1 shl 17, W2wProtocol.CAP_GAMEPAD_RUMBLE)
        assertEquals(1 shl 18, W2wProtocol.CAP_MULTI_MONITOR)
        assertEquals(1 shl 19, W2wProtocol.CAP_TCP_AEAD)
        assertEquals(1 shl 20, W2wProtocol.CAP_STAGE_TELEMETRY)
        assertEquals(1 shl 21, W2wProtocol.CAP_COLOR_METADATA)
        assertEquals(1 shl 22, W2wProtocol.CAP_SUBFRAME_SLICE)

        assertEquals(0x10, W2wProtocol.FRAME_FLAG_INTRA_REFRESH)
        assertEquals(0x20, W2wProtocol.FRAME_FLAG_HDR10_PQ)
        assertEquals(0x40, W2wProtocol.FRAME_FLAG_CHROMA_444)

        val caps64WithHevc = W2wProtocol.computeLocalCapabilities(hevcSupported = true, is64BitAbi = true)
        assertTrue((caps64WithHevc and W2wProtocol.CAP_CODEC_HEVC) != 0)
        assertTrue((caps64WithHevc and W2wProtocol.CAP_FEC_RS) != 0)
        assertTrue((caps64WithHevc and W2wProtocol.CAP_TCP_AEAD) != 0)
        assertTrue((caps64WithHevc and W2wProtocol.CAP_STAGE_TELEMETRY) != 0)
        assertTrue((caps64WithHevc and W2wProtocol.CAP_COLOR_METADATA) != 0)
        assertEquals(0, caps64WithHevc and W2wProtocol.CAP_HDR10)
        assertEquals(0, caps64WithHevc and W2wProtocol.CAP_INTRA_REFRESH)
        assertEquals(0, caps64WithHevc and W2wProtocol.CAP_SUBFRAME_SLICE)
        assertTrue("Bit 31 must never be set (positive signed int)", caps64WithHevc >= 0)

        val caps32NoHevc = W2wProtocol.computeLocalCapabilities(hevcSupported = false, is64BitAbi = false)
        assertEquals(0, caps32NoHevc and W2wProtocol.CAP_CODEC_HEVC)
        assertEquals(0, caps32NoHevc and W2wProtocol.CAP_FEC_RS)

        // Parsing JSON where a hostile/future sender sets bit 31 (0x8008_0001 = 2148007937) must NOT produce negative caps
        val jsonWithBit31 = """{"type":"auth_request","controller_name":"PC","controller_platform":"windows","sas_code":"1234","caps":2148007937}"""
        val parsedReq = ControlMessage.fromJsonString(jsonWithBit31) as ControlMessage.AuthRequest
        assertTrue("Parsed caps must be non-negative (bit 31 masked)", parsedReq.caps >= 0)
        assertEquals(0x0008_0001, parsedReq.caps)

        val decJsonWithBit31 = """{"type":"auth_decision","accepted":true,"caps":4294967295}"""
        val parsedDec = ControlMessage.fromJsonString(decJsonWithBit31) as ControlMessage.AuthDecision
        assertEquals(0x7FFF_FFFF, parsedDec.caps)
    }

    @Test
    fun newControlMessagesV14_roundTripCleanly() {
        val messages = listOf(
            ControlMessage.DisplayCapabilities(
                maxWidth = 2560,
                maxHeight = 1440,
                maxRefreshHz = 240,
                supportsHevc = true,
                supportsHdr10 = true,
                encCodecs = W2wProtocol.CODEC_BIT_H264 or W2wProtocol.CODEC_BIT_HEVC,
                decCodecs = W2wProtocol.CODEC_BIT_H264 or W2wProtocol.CODEC_BIT_HEVC or W2wProtocol.CODEC_BIT_AV1,
                hdr10Display = true,
                supportsGdrEnc = false,
                supportsGdrDec = true,
                gamepadBackend = "vigem"
            ),
            ControlMessage.DisplayList(
                displays = listOf(
                    DisplayEntry(0, "Primary OLED", 2560, 1440, 240, isPrimary = true, isHdr = true),
                    DisplayEntry(1, "Side IPS", 1920, 1080, 60, isPrimary = false, isHdr = false)
                ),
                activeDisplayId = 0
            ),
            ControlMessage.SelectDisplay(displayId = 1),
            ControlMessage.DisplaySwitchResult(displayId = 1, success = true, reason = null),
            ControlMessage.DisplaySwitchResult(displayId = 2, success = false, reason = "display_not_found"),
            ControlMessage.VideoColorMetadata(
                colorPrimaries = 9,
                transferCharacteristics = 16,
                matrixCoefficients = 9,
                fullRange = true,
                bitDepth = 10,
                maxCll = 1000,
                maxFall = 400
            ),
            ControlMessage.AudioConfig(
                enabled = true,
                sampleRateHz = 48_000,
                channels = 2,
                codec = AudioCodec.ADPCM,
                frameDurationMs = 5,
                frameDurationUs = 5_000
            )
        )
        for (msg in messages) {
            val encoded = msg.toJsonString()
            val decoded = ControlMessage.fromJsonString(encoded)
            assertEquals(msg, decoded)
        }
    }

    private fun bytesToHex(bytes: ByteArray): String =
        bytes.joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    @Test
    fun rustGoldenHexVectors_allSixBinaryWirePacketsMatchByteForByte() {
        // 1. RsFecParityHeader (18B BE)
        val rsHdr = GamingUdpProtocol.RsFecParityHeader(
            frameSeq = 0x01020304L,
            groupIdx = 1,
            totalGroups = 2,
            kGroup = 16,
            pGroup = 4,
            parityIdx = 3,
            rsProfile = 0,
            dataShardsTotal = 32,
            parityLen = 1146,
            lastShardLen = 512,
            strideLen = 1146
        )
        val rsBuf = ByteArray(18)
        assertEquals(18, GamingUdpProtocol.encodeRsFecParityHeader(rsBuf, rsHdr))
        assertEquals("010203040102100403000020047a0200047a", bytesToHex(rsBuf))
        assertEquals(rsHdr, GamingUdpProtocol.decodeRsFecParityHeader(rsBuf, 18))

        // 2. GamepadRumblePacket (12B BE) + >2000ms clamp check
        val rumble = GamingUdpProtocol.GamepadRumblePacket(
            padIdx = 1,
            flags = 0,
            lowMotor = 0x8000,
            highMotor = 0x4000,
            ltMotor = 0x1234,
            rtMotor = 0x5678,
            durationMs = 1500
        )
        val rumbleBuf = ByteArray(12)
        assertEquals(12, GamingUdpProtocol.encodeGamepadRumble(rumbleBuf, rumble))
        assertEquals("0100800040001234567805dc", bytesToHex(rumbleBuf))
        assertEquals(rumble, GamingUdpProtocol.decodeGamepadRumble(rumbleBuf, 12))

        val rumbleOver = rumble.copy(durationMs = 9999)
        GamingUdpProtocol.encodeGamepadRumble(rumbleBuf, rumbleOver)
        assertEquals(2000, GamingUdpProtocol.decodeGamepadRumble(rumbleBuf, 12)!!.durationMs)
        GamingUdpProtocol.putU16(rumbleBuf, 10, 60_000)
        assertEquals(2000, GamingUdpProtocol.decodeGamepadRumble(rumbleBuf, 12)!!.durationMs)

        // 3. FrameTelemetryPacket (14B BE)
        val tel = GamingUdpProtocol.FrameTelemetryPacket(
            frameSeq = 0x00000100L,
            captureUs = 450,
            encodeUs = 1200,
            hostQueueUs = 80,
            encBitrateKbps = 45000L
        )
        val telBuf = ByteArray(14)
        assertEquals(14, GamingUdpProtocol.encodeFrameTelemetry(telBuf, tel))
        assertEquals("0000010001c204b000500000afc8", bytesToHex(telBuf))
        assertEquals(tel, GamingUdpProtocol.decodeFrameTelemetry(telBuf, 14))

        // 4. MediaSliceHeader (30B BE)
        val sliceHdr = GamingUdpProtocol.MediaSliceDataHeader(
            frameSeq = 7L,
            shardIdx = 0,
            dataShards = 4,
            parityShards = 0,
            codec = W2wProtocol.CODEC_HEVC,
            flags = 0x38,
            width = 2560,
            height = 1440,
            timestampUs = 0x100000L,
            shardLen = 1024,
            sliceIdx = 3,
            totalSlices = 4,
            sliceFlags = 0x03,
            reserved = 0
        )
        val sliceBuf = ByteArray(30)
        assertEquals(30, GamingUdpProtocol.encodeMediaSliceHeader(sliceBuf, sliceHdr))
        assertEquals("0000000700000004000004380a0005a00000000000100000040003040300", bytesToHex(sliceBuf))
        assertEquals(sliceHdr, GamingUdpProtocol.decodeMediaSliceHeader(sliceBuf, 30))

        // 5. GamepadState (24B BE)
        val gp = GamingUdpProtocol.BinaryInputEvent.GamepadState(
            inputSeq = 10L,
            tsUsLow = 123456L,
            buttons = 0xA55A,
            lt = 200,
            rt = 255,
            lx = (-32000).toShort(),
            ly = 16000.toShort(),
            rx = 0.toShort(),
            ry = (-1234).toShort(),
            padIdx = 1,
            flags = 0x01
        )
        val gpBuf = ByteArray(24)
        val opcode = GamingUdpProtocol.encodeBinaryInput(gpBuf, gp)
        assertEquals(GamingUdpProtocol.INPUT_GAMEPAD_STATE, opcode)
        assertEquals("0000000a0001e240a55ac8ff83003e800000fb2e01010000", bytesToHex(gpBuf))
        assertEquals(gp, GamingUdpProtocol.decodeBinaryInput(opcode, gpBuf, 24))

        // 6. 5ms Stereo AudioFrameHeader (20B BE)
        val audioHdr = AudioFrameHeader(
            codec = AudioCodec.ADPCM.code,
            channels = 2,
            sampleRateHz = 48_000,
            samplesPerChannel = 240,
            seq = 42L,
            timestampMsLow = 100_000L,
            payloadLen = 247
        )
        val audioHdrBytes = audioHdr.encode()
        assertEquals("57410202bb8000f00000002a000186a0000000f7", bytesToHex(audioHdrBytes))
        assertEquals(audioHdr, AudioFrameHeader.decode(audioHdrBytes, 0))
    }

    @Test
    fun audio5msAdpcm247Bytes_andLinearFadeOutPlcConcealer() {
        val samplesPerCh = HostAudioCapture.samplesPerChannelForDurationUs(5_000)
        assertEquals(240, samplesPerCh)
        assertEquals(247, AudioCodecAdpcm.encodedSizeBytes(samplesPerCh, 2))

        val pcm = ShortArray(samplesPerCh * 2) { i ->
            (sin(2.0 * PI * 440.0 * (i / 2) / 48_000.0) * 18_000.0).toInt().toShort()
        }
        val enc = AudioCodecAdpcm().encode(pcm, samplesPerCh, 2)
        assertEquals(247, enc.size)
        val dec = AudioCodecAdpcm.decode(enc, samplesPerCh, 2)
        assertEquals(pcm.size, dec.size)
        assertEquals(pcm[0], dec[0])
        assertEquals(pcm[1], dec[1])

        // Test AudioPlcConcealer: constant +10000 PCM block with a 5-packet gap -> emits capped 3 fade-out blocks
        val plc = AudioPlcConcealer()
        val refBlock = ShortArray(samplesPerCh * 2) { 10_000.toShort() }
        plc.recordDecodedFrame(seq = 10L, sampleRateHz = 48_000, channels = 2, pcm = refBlock, sampleCount = refBlock.size)

        val emittedEnds = mutableListOf<Int>()
        val count = plc.concealGapIfNeeded(incomingSeq = 16L, sampleRateHz = 48_000, channels = 2) { concealed, len ->
            assertEquals(refBlock.size, len)
            emittedEnds.add(concealed[len - 1].toInt())
        }
        assertEquals("PLC must cap concealment at 3 missing packets", 3, count)
        // Expected end-of-block levels: 0.75 * 10000 = 7500, 0.50 * 10000 = 5000, 0.25 * 10000 = 2500
        assertTrue(abs(emittedEnds[0] - 7500) <= 5)
        assertTrue(abs(emittedEnds[1] - 5000) <= 5)
        assertTrue(abs(emittedEnds[2] - 2500) <= 5)
        assertTrue(emittedEnds[0] > emittedEnds[1] && emittedEnds[1] > emittedEnds[2])

        // Consecutive packet (no gap) emits 0 concealment frames
        assertEquals(0, plc.concealGapIfNeeded(incomingSeq = 11L, sampleRateHz = 48_000, channels = 2) { _, _ -> })
    }

    @Test
    fun loopbackUdpTransport_frameTelemetry0x0CRoundTrip() = runBlocking {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        val hostUdp = GamingUdpTransport(isHost = true)
        val ctrlUdp = GamingUdpTransport(isHost = false)
        try {
            val localhost = InetAddress.getLoopbackAddress()
            hostUdp.configurePeer(localhost, ctrlUdp.localPort, ctrlUdp.localKeyPair.pubkeySec1B64, "9012")
            ctrlUdp.configurePeer(localhost, hostUdp.localPort, hostUdp.localKeyPair.pubkeySec1B64, "9012")

            val telLatch = CountDownLatch(1)
            val gotTel = AtomicReference<GamingUdpProtocol.FrameTelemetryPacket?>(null)
            hostUdp.startLoops(scope = scope)
            ctrlUdp.startLoops(
                scope = scope,
                onFrameTelemetry = { t ->
                    gotTel.set(t)
                    telLatch.countDown()
                }
            )
            assertTrue(ctrlUdp.probeReachability(300L))
            assertTrue(hostUdp.probeReachability(300L))

            val sentTel = GamingUdpProtocol.FrameTelemetryPacket(
                frameSeq = 42L, captureUs = 980, encodeUs = 1850, hostQueueUs = 210, encBitrateKbps = 45_000L
            )
            assertTrue(hostUdp.sendFrameTelemetry(sentTel))
            assertTrue(telLatch.await(1, TimeUnit.SECONDS))
            assertEquals(sentTel, gotTel.get())
        } finally {
            hostUdp.close()
            ctrlUdp.close()
            scope.cancel()
        }
    }

    @Test
    fun capturedMouseState_preservesSubPixelFractionalDeltaAt1000Hz() {
        val state = CapturedMouseState()
        val (dx1, dy1) = state.coalesceRelativeDelta(0.4f, -0.4f)
        assertEquals(0, dx1)
        assertEquals(0, dy1)
        val (dx2, dy2) = state.coalesceRelativeDelta(0.4f, -0.4f)
        assertEquals(0, dx2)
        assertEquals(0, dy2)
        val (dx3, dy3) = state.coalesceRelativeDelta(0.4f, -0.4f)
        assertEquals(1, dx3)
        assertEquals(-1, dy3)
    }
}
