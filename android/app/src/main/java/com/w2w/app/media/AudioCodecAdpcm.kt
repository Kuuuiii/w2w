package com.w2w.app.media

/**
 * Clean-room, zero-allocation Intel/DVI IMA-ADPCM stereo & mono block encoder/decoder,
 * wire-compatible byte-for-byte with Rust `w2w-proto::audio`.
 *
 * Self-contained packet block format (packet-loss resilient — every block resets predictor & index):
 * - Header: `channels * 4` bytes; for each channel `ch`:
 *   - `[ch*4 .. ch*4+2]`: `predictor` (`i16` little-endian = sample 0 of channel `ch`)
 *   - `[ch*4 + 2]`:       `stepIndex` (`u8`, clamped `0..88`)
 *   - `[ch*4 + 3]`:       `reserved` (`0`)
 * - Body for remaining `N - 1` samples per channel:
 *   - Stereo (`channels == 2`): `N - 1` bytes, where each byte packs `low nibble = ch0`, `high nibble = ch1`.
 *     For 480 samples/ch stereo (10 ms @ 48 kHz), encoded size = `8 + 479 = 487` bytes.
 *   - Mono (`channels == 1`): `(N - 1 + 1) / 2` bytes (`low nibble = sample 1+2k`, `high nibble = sample 2+2k`).
 */
class AudioCodecAdpcm {
    private val encStepIndices = IntArray(2)

    fun reset() {
        encStepIndices[0] = 0
        encStepIndices[1] = 0
    }

    /**
     * Encodes interleaved 16-bit PCM into [out] starting at [outOffset] with zero heap allocations.
     * Returns exact number of bytes written.
     */
    fun encodeInto(
        pcm: ShortArray,
        samplesPerChannel: Int,
        channels: Int,
        out: ByteArray,
        outOffset: Int = 0
    ): Int {
        require(channels == 1 || channels == 2) { "channels must be 1 or 2" }
        require(samplesPerChannel >= 1) { "samplesPerChannel must be >= 1" }
        require(pcm.size >= samplesPerChannel * channels) { "PCM buffer too small" }
        val needed = encodedSizeBytes(samplesPerChannel, channels)
        require(out.size - outOffset >= needed) { "Output buffer requires $needed bytes" }

        if (channels == 2) {
            var predL = pcm[0].toInt()
            var predR = pcm[1].toInt()
            var idxL = encStepIndices[0].coerceIn(0, 88)
            var idxR = encStepIndices[1].coerceIn(0, 88)

            // Channel 0 header
            out[outOffset] = (predL and 0xFF).toByte()
            out[outOffset + 1] = ((predL ushr 8) and 0xFF).toByte()
            out[outOffset + 2] = idxL.toByte()
            out[outOffset + 3] = 0
            // Channel 1 header
            out[outOffset + 4] = (predR and 0xFF).toByte()
            out[outOffset + 5] = ((predR ushr 8) and 0xFF).toByte()
            out[outOffset + 6] = idxR.toByte()
            out[outOffset + 7] = 0

            var cursor = outOffset + 8
            for (i in 1 until samplesPerChannel) {
                // Encode ch0
                val sL = pcm[i * 2].toInt()
                val stepL = STEP_TABLE[idxL]
                var diffL = sL - predL
                var nibL = 0
                if (diffL < 0) {
                    nibL = 8
                    diffL = -diffL
                }
                var vpdiffL = stepL shr 3
                if (diffL >= stepL) {
                    nibL = nibL or 4
                    diffL -= stepL
                    vpdiffL += stepL
                }
                val halfL = stepL shr 1
                if (diffL >= halfL) {
                    nibL = nibL or 2
                    diffL -= halfL
                    vpdiffL += halfL
                }
                val quarterL = stepL shr 2
                if (diffL >= quarterL) {
                    nibL = nibL or 1
                    vpdiffL += quarterL
                }
                predL = (if ((nibL and 8) != 0) predL - vpdiffL else predL + vpdiffL).coerceIn(-32768, 32767)
                idxL = (idxL + INDEX_TABLE[nibL]).coerceIn(0, 88)

                // Encode ch1
                val sR = pcm[i * 2 + 1].toInt()
                val stepR = STEP_TABLE[idxR]
                var diffR = sR - predR
                var nibR = 0
                if (diffR < 0) {
                    nibR = 8
                    diffR = -diffR
                }
                var vpdiffR = stepR shr 3
                if (diffR >= stepR) {
                    nibR = nibR or 4
                    diffR -= stepR
                    vpdiffR += stepR
                }
                val halfR = stepR shr 1
                if (diffR >= halfR) {
                    nibR = nibR or 2
                    diffR -= halfR
                    vpdiffR += halfR
                }
                val quarterR = stepR shr 2
                if (diffR >= quarterR) {
                    nibR = nibR or 1
                    vpdiffR += quarterR
                }
                predR = (if ((nibR and 8) != 0) predR - vpdiffR else predR + vpdiffR).coerceIn(-32768, 32767)
                idxR = (idxR + INDEX_TABLE[nibR]).coerceIn(0, 88)

                out[cursor++] = ((nibL and 0x0F) or ((nibR and 0x0F) shl 4)).toByte()
            }

            encStepIndices[0] = idxL
            encStepIndices[1] = idxR
            return needed
        } else {
            var pred = pcm[0].toInt()
            var idx = encStepIndices[0].coerceIn(0, 88)

            out[outOffset] = (pred and 0xFF).toByte()
            out[outOffset + 1] = ((pred ushr 8) and 0xFF).toByte()
            out[outOffset + 2] = idx.toByte()
            out[outOffset + 3] = 0

            var cursor = outOffset + 4
            var sampleIdx = 1
            while (sampleIdx < samplesPerChannel) {
                val s0 = pcm[sampleIdx++].toInt()
                val step0 = STEP_TABLE[idx]
                var diff0 = s0 - pred
                var nib0 = 0
                if (diff0 < 0) {
                    nib0 = 8
                    diff0 = -diff0
                }
                var vp0 = step0 shr 3
                if (diff0 >= step0) {
                    nib0 = nib0 or 4
                    diff0 -= step0
                    vp0 += step0
                }
                if (diff0 >= (step0 shr 1)) {
                    nib0 = nib0 or 2
                    diff0 -= (step0 shr 1)
                    vp0 += (step0 shr 1)
                }
                if (diff0 >= (step0 shr 2)) {
                    nib0 = nib0 or 1
                    vp0 += (step0 shr 2)
                }
                pred = (if ((nib0 and 8) != 0) pred - vp0 else pred + vp0).coerceIn(-32768, 32767)
                idx = (idx + INDEX_TABLE[nib0]).coerceIn(0, 88)

                var nib1 = 0
                if (sampleIdx < samplesPerChannel) {
                    val s1 = pcm[sampleIdx++].toInt()
                    val step1 = STEP_TABLE[idx]
                    var diff1 = s1 - pred
                    if (diff1 < 0) {
                        nib1 = 8
                        diff1 = -diff1
                    }
                    var vp1 = step1 shr 3
                    if (diff1 >= step1) {
                        nib1 = nib1 or 4
                        diff1 -= step1
                        vp1 += step1
                    }
                    if (diff1 >= (step1 shr 1)) {
                        nib1 = nib1 or 2
                        diff1 -= (step1 shr 1)
                        vp1 += (step1 shr 1)
                    }
                    if (diff1 >= (step1 shr 2)) {
                        nib1 = nib1 or 1
                        vp1 += (step1 shr 2)
                    }
                    pred = (if ((nib1 and 8) != 0) pred - vp1 else pred + vp1).coerceIn(-32768, 32767)
                    idx = (idx + INDEX_TABLE[nib1]).coerceIn(0, 88)
                }

                out[cursor++] = ((nib0 and 0x0F) or ((nib1 and 0x0F) shl 4)).toByte()
            }

            encStepIndices[0] = idx
            return needed
        }
    }

    fun encode(pcm: ShortArray, samplesPerChannel: Int, channels: Int): ByteArray {
        val out = ByteArray(encodedSizeBytes(samplesPerChannel, channels))
        encodeInto(pcm, samplesPerChannel, channels, out, 0)
        return out
    }

    companion object {
        val STEP_TABLE: IntArray = intArrayOf(
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17,
            19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
            50, 55, 60, 66, 73, 80, 88, 97, 107, 118,
            130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
            337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
            876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
            2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358,
            5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
            15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767
        )

        val INDEX_TABLE: IntArray = intArrayOf(
            -1, -1, -1, -1, 2, 4, 6, 8,
            -1, -1, -1, -1, 2, 4, 6, 8
        )

        fun encodedSizeBytes(samplesPerChannel: Int, channels: Int): Int {
            require(channels == 1 || channels == 2) { "channels must be 1 or 2" }
            require(samplesPerChannel >= 1) { "samplesPerChannel must be >= 1" }
            val header = channels * 4
            val rem = samplesPerChannel - 1
            return if (channels == 2) {
                header + rem
            } else {
                header + (rem + 1) / 2
            }
        }

        /**
         * Stateless self-syncing zero-allocation IMA-ADPCM block decoder.
         * Returns total interleaved PCM samples written (`samplesPerChannel * channels`), or `0` on invalid input.
         */
        fun decodeInto(
            adpcm: ByteArray,
            inOffset: Int,
            inLen: Int,
            samplesPerChannel: Int,
            channels: Int,
            outPcm: ShortArray
        ): Int {
            if ((channels != 1 && channels != 2) || samplesPerChannel < 1) return 0
            val expectedBytes = encodedSizeBytes(samplesPerChannel, channels)
            if (inLen < expectedBytes || inOffset < 0 || inOffset + expectedBytes > adpcm.size) return 0
            val totalSamples = samplesPerChannel * channels
            if (outPcm.size < totalSamples) return 0

            if (channels == 2) {
                var predL = (((adpcm[inOffset + 1].toInt() and 0xFF) shl 8) or
                    (adpcm[inOffset].toInt() and 0xFF)).toShort().toInt()
                var idxL = (adpcm[inOffset + 2].toInt() and 0xFF).coerceIn(0, 88)
                var predR = (((adpcm[inOffset + 5].toInt() and 0xFF) shl 8) or
                    (adpcm[inOffset + 4].toInt() and 0xFF)).toShort().toInt()
                var idxR = (adpcm[inOffset + 6].toInt() and 0xFF).coerceIn(0, 88)

                outPcm[0] = predL.toShort()
                outPcm[1] = predR.toShort()

                var cursor = inOffset + 8
                for (i in 1 until samplesPerChannel) {
                    val packed = adpcm[cursor++].toInt() and 0xFF
                    val nibL = packed and 0x0F
                    val nibR = (packed ushr 4) and 0x0F

                    val stepL = STEP_TABLE[idxL]
                    var vpL = stepL shr 3
                    if ((nibL and 4) != 0) vpL += stepL
                    if ((nibL and 2) != 0) vpL += (stepL shr 1)
                    if ((nibL and 1) != 0) vpL += (stepL shr 2)
                    predL = (if ((nibL and 8) != 0) predL - vpL else predL + vpL).coerceIn(-32768, 32767)
                    idxL = (idxL + INDEX_TABLE[nibL]).coerceIn(0, 88)

                    val stepR = STEP_TABLE[idxR]
                    var vpR = stepR shr 3
                    if ((nibR and 4) != 0) vpR += stepR
                    if ((nibR and 2) != 0) vpR += (stepR shr 1)
                    if ((nibR and 1) != 0) vpR += (stepR shr 2)
                    predR = (if ((nibR and 8) != 0) predR - vpR else predR + vpR).coerceIn(-32768, 32767)
                    idxR = (idxR + INDEX_TABLE[nibR]).coerceIn(0, 88)

                    outPcm[i * 2] = predL.toShort()
                    outPcm[i * 2 + 1] = predR.toShort()
                }
                return totalSamples
            } else {
                var pred = (((adpcm[inOffset + 1].toInt() and 0xFF) shl 8) or
                    (adpcm[inOffset].toInt() and 0xFF)).toShort().toInt()
                var idx = (adpcm[inOffset + 2].toInt() and 0xFF).coerceIn(0, 88)
                outPcm[0] = pred.toShort()

                var cursor = inOffset + 4
                var sampleIdx = 1
                while (sampleIdx < samplesPerChannel) {
                    val packed = adpcm[cursor++].toInt() and 0xFF
                    val nib0 = packed and 0x0F
                    val step0 = STEP_TABLE[idx]
                    var vp0 = step0 shr 3
                    if ((nib0 and 4) != 0) vp0 += step0
                    if ((nib0 and 2) != 0) vp0 += (step0 shr 1)
                    if ((nib0 and 1) != 0) vp0 += (step0 shr 2)
                    pred = (if ((nib0 and 8) != 0) pred - vp0 else pred + vp0).coerceIn(-32768, 32767)
                    idx = (idx + INDEX_TABLE[nib0]).coerceIn(0, 88)
                    outPcm[sampleIdx++] = pred.toShort()

                    if (sampleIdx < samplesPerChannel) {
                        val nib1 = (packed ushr 4) and 0x0F
                        val step1 = STEP_TABLE[idx]
                        var vp1 = step1 shr 3
                        if ((nib1 and 4) != 0) vp1 += step1
                        if ((nib1 and 2) != 0) vp1 += (step1 shr 1)
                        if ((nib1 and 1) != 0) vp1 += (step1 shr 2)
                        pred = (if ((nib1 and 8) != 0) pred - vp1 else pred + vp1).coerceIn(-32768, 32767)
                        idx = (idx + INDEX_TABLE[nib1]).coerceIn(0, 88)
                        outPcm[sampleIdx++] = pred.toShort()
                    }
                }
                return totalSamples
            }
        }

        fun decode(adpcm: ByteArray, samplesPerChannel: Int, channels: Int): ShortArray {
            val out = ShortArray(samplesPerChannel * channels)
            decodeInto(adpcm, 0, adpcm.size, samplesPerChannel, channels, out)
            return out
        }
    }
}
