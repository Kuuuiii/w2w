package com.w2w.app.media

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Process
import androidx.core.content.ContextCompat
import com.w2w.app.log.AppLogger
import com.w2w.app.protocol.AudioCodec
import com.w2w.app.protocol.AudioFrame
import com.w2w.app.protocol.AudioFrameHeader
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Host-side real-time internal playback audio capture (Android 10+ / API 29+).
 *
 * Uses `AudioPlaybackCaptureConfiguration.Builder(mediaProjection)` to capture `USAGE_MEDIA`,
 * `USAGE_GAME`, `USAGE_UNKNOWN`, and `USAGE_ASSISTANT` at 48 kHz stereo with dynamic 5 ms
 * (`240 samples/ch = 247 B` stereo ADPCM) or 10 ms (`480 samples/ch = 487 B` stereo ADPCM) frames.
 * Gracefully no-ops on API < 29 or when `RECORD_AUDIO` permission is not granted (never crashes).
 */
class HostAudioCapture {
    private val running = AtomicBoolean(false)
    private val seqCounter = AtomicLong(1L)
    private val lock = Any()

    private var audioRecord: AudioRecord? = null
    private var captureThread: Thread? = null

    @Volatile
    var activeFrameDurationUs: Int = DEFAULT_FRAME_DURATION_US
        private set

    val isCapturing: Boolean
        get() = running.get()

    @SuppressLint("MissingPermission")
    fun start(
        context: Context,
        mediaProjection: MediaProjection,
        frameDurationUs: Int = DEFAULT_FRAME_DURATION_US,
        onCaptureStopped: (() -> Unit)? = null,
        onAudioFrame: (AudioFrame) -> Unit
    ): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            AppLogger.i("AudioCapture", "AudioPlaybackCapture skipped: requires Android 10 (API 29)+")
            return false
        }
        val hasPerm = ContextCompat.checkSelfPermission(
            context,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        if (!hasPerm) {
            AppLogger.w(
                "AudioCapture",
                "Missing RECORD_AUDIO permission; cannot start AudioPlaybackCapture (video-only sharing)"
            )
            return false
        }

        val normalizedDurationUs = normalizeFrameDurationUs(frameDurationUs)
        val samplesPerChannel = samplesPerChannelForDurationUs(normalizedDurationUs)
        val frameBytes = samplesPerChannel * CHANNELS * 2
        val expectedAdpcmBytes = AudioCodecAdpcm.encodedSizeBytes(samplesPerChannel, CHANNELS)

        synchronized(lock) {
            stopLocked()
            val record = runCatching {
                val captureConfig = AudioPlaybackCaptureConfiguration.Builder(mediaProjection)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                    .addMatchingUsage(AudioAttributes.USAGE_GAME)
                    .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                    .addMatchingUsage(AudioAttributes.USAGE_ASSISTANT)
                    .build()

                val audioFormat = AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(SAMPLE_RATE_HZ)
                    .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                    .build()

                val minBuf = AudioRecord.getMinBufferSize(
                    SAMPLE_RATE_HZ,
                    AudioFormat.CHANNEL_IN_STEREO,
                    AudioFormat.ENCODING_PCM_16BIT
                )
                if (minBuf <= 0) {
                    throw IllegalStateException("AudioRecord.getMinBufferSize failed ($minBuf)")
                }
                val targetBuf = maxOf(minBuf, frameBytes * 4)

                AudioRecord.Builder()
                    .setAudioFormat(audioFormat)
                    .setBufferSizeInBytes(targetBuf)
                    .setAudioPlaybackCaptureConfig(captureConfig)
                    .build()
            }.onFailure { err ->
                AppLogger.e(
                    "AudioCapture",
                    "AudioRecord init failed (${err::class.java.simpleName}: ${err.message}); continuing video-only"
                )
            }.getOrNull() ?: return false

            if (record.state != AudioRecord.STATE_INITIALIZED) {
                AppLogger.e(
                    "AudioCapture",
                    "AudioRecord not initialized (state=${record.state}); continuing video-only"
                )
                runCatching { record.release() }
                return false
            }

            val started = runCatching {
                record.startRecording()
                if (record.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
                    throw IllegalStateException("recordingState=${record.recordingState} after startRecording()")
                }
                true
            }.onFailure { err ->
                AppLogger.e(
                    "AudioCapture",
                    "AudioRecord.startRecording failed (${err::class.java.simpleName}: ${err.message})"
                )
                runCatching { record.release() }
            }.getOrDefault(false)
            if (!started) return false

            audioRecord = record
            activeFrameDurationUs = normalizedDurationUs
            running.set(true)
            captureThread = Thread({
                runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO) }
                captureLoop(
                    record = record,
                    samplesPerChannel = samplesPerChannel,
                    durationUs = normalizedDurationUs,
                    onCaptureStopped = onCaptureStopped,
                    onAudioFrame = onAudioFrame
                )
            }, "w2w-audio-capture").apply { start() }
            AppLogger.i(
                "AudioCapture",
                "Started 48kHz stereo ADPCM playback capture (${normalizedDurationUs / 1000}ms frames, " +
                    "${samplesPerChannel} samples/ch, ${expectedAdpcmBytes}B/pkt)"
            )
            return true
        }
    }

    private fun captureLoop(
        record: AudioRecord,
        samplesPerChannel: Int,
        durationUs: Int,
        onCaptureStopped: (() -> Unit)?,
        onAudioFrame: (AudioFrame) -> Unit
    ) {
        val pcmBuf = ShortArray(samplesPerChannel * CHANNELS)
        val encodedScratch = ByteArray(AudioCodecAdpcm.encodedSizeBytes(samplesPerChannel, CHANNELS))
        val encoder = AudioCodecAdpcm()
        var loggedFirstFrame = false
        val reportEveryFrames = (5_000_000 / durationUs).coerceAtLeast(1) // ~5s (1000 @ 5ms, 500 @ 10ms)
        var windowFrames = 0
        var windowNonzeroFrames = 0
        var windowPeakAbs = 0

        try {
            while (running.get()) {
                var filled = 0
                while (filled < pcmBuf.size && running.get()) {
                    val read = runCatching {
                        record.read(pcmBuf, filled, pcmBuf.size - filled, AudioRecord.READ_BLOCKING)
                    }.getOrElse { AudioRecord.ERROR_INVALID_OPERATION }

                    if (read == AudioRecord.ERROR_INVALID_OPERATION || read == AudioRecord.ERROR_DEAD_OBJECT) {
                        AppLogger.w("AudioCapture", "AudioRecord fatal read error ($read); exiting capture loop")
                        running.set(false)
                        return
                    }
                    if (read == 0) {
                        if (!running.get()) return
                        try {
                            Thread.sleep(2L)
                        } catch (_: InterruptedException) {
                            return
                        }
                        continue
                    }
                    if (read < 0) {
                        AppLogger.w("AudioCapture", "AudioRecord transient read error ($read)")
                        if (!running.get()) return
                        try {
                            Thread.sleep(2L)
                        } catch (_: InterruptedException) {
                            return
                        }
                        break
                    }
                    filled += read
                }
                if (!running.get() || filled < pcmBuf.size) continue

                var framePeakAbs = 0
                for (i in pcmBuf.indices) {
                    val sample = pcmBuf[i].toInt()
                    val absSample = if (sample < 0) -sample else sample
                    if (absSample > framePeakAbs) framePeakAbs = absSample
                }

                val encodedLen = encoder.encodeInto(
                    pcm = pcmBuf,
                    samplesPerChannel = samplesPerChannel,
                    channels = CHANNELS,
                    out = encodedScratch,
                    outOffset = 0
                )
                val payload = encodedScratch.copyOf(encodedLen)
                val seq = seqCounter.getAndIncrement()
                val header = AudioFrameHeader(
                    codec = AudioCodec.ADPCM.code,
                    channels = CHANNELS,
                    sampleRateHz = SAMPLE_RATE_HZ,
                    samplesPerChannel = samplesPerChannel,
                    seq = seq,
                    timestampMsLow = System.currentTimeMillis() and 0xFFFFFFFFL,
                    payloadLen = encodedLen
                )
                if (!loggedFirstFrame) {
                    loggedFirstFrame = true
                    AppLogger.i(
                        "AudioCapture",
                        "First audio frame sent (seq=$seq, ${durationUs / 1000}ms, ${samplesPerChannel} samples/ch, ${encodedLen}B ADPCM, peakAbs=$framePeakAbs)"
                    )
                }
                windowFrames++
                if (framePeakAbs > 0) {
                    windowNonzeroFrames++
                    if (framePeakAbs > windowPeakAbs) {
                        windowPeakAbs = framePeakAbs
                    }
                }
                if (windowFrames >= reportEveryFrames) {
                    if (windowPeakAbs == 0) {
                        AppLogger.w(
                            "AudioCapture",
                            "Audio PCM telemetry (~5s): frames=$windowFrames, peakAbs=0, nonzeroFrames=0 " +
                                "(all-zero PCM: media silent, app opted out of AudioPlaybackCapture, or OS background audio silencing)"
                        )
                    } else {
                        AppLogger.i(
                            "AudioCapture",
                            "Audio PCM telemetry (~5s): frames=$windowFrames, peakAbs=$windowPeakAbs, nonzeroFrames=$windowNonzeroFrames"
                        )
                    }
                    windowFrames = 0
                    windowNonzeroFrames = 0
                    windowPeakAbs = 0
                }
                onAudioFrame(AudioFrame(header, payload))
            }
        } finally {
            if (!running.get()) {
                onCaptureStopped?.invoke()
            }
        }
    }

    fun stop() {
        synchronized(lock) {
            stopLocked()
        }
    }

    private fun stopLocked() {
        val wasRunning = running.getAndSet(false)
        val rec = audioRecord
        audioRecord = null
        if (rec != null) {
            runCatching { rec.stop() }
        }
        val thread = captureThread
        captureThread = null
        thread?.interrupt()
        if (thread != null && thread !== Thread.currentThread()) {
            runCatching { thread.join(250L) }
        }
        if (rec != null) {
            runCatching { rec.release() }
        }
        if (wasRunning) {
            AppLogger.i("AudioCapture", "Stopped host audio capture")
        }
    }

    companion object {
        const val SAMPLE_RATE_HZ: Int = 48_000
        const val CHANNELS: Int = 2
        const val FRAME_DURATION_5MS_US: Int = 5_000
        const val FRAME_DURATION_10MS_US: Int = 10_000
        const val DEFAULT_FRAME_DURATION_US: Int = FRAME_DURATION_10MS_US
        const val SAMPLES_PER_CHANNEL_5MS: Int = 240 // 5 ms @ 48 kHz -> 247 B stereo ADPCM
        const val SAMPLES_PER_CHANNEL_10MS: Int = 480 // 10 ms @ 48 kHz -> 487 B stereo ADPCM
        const val SAMPLES_PER_CHANNEL: Int = SAMPLES_PER_CHANNEL_10MS

        fun normalizeFrameDurationUs(durationUs: Int): Int =
            if (durationUs <= FRAME_DURATION_5MS_US) FRAME_DURATION_5MS_US else FRAME_DURATION_10MS_US

        fun samplesPerChannelForDurationUs(durationUs: Int): Int =
            if (durationUs <= FRAME_DURATION_5MS_US) SAMPLES_PER_CHANNEL_5MS else SAMPLES_PER_CHANNEL_10MS
    }
}

/**
 * Lightweight linear fade-out Packet Loss Concealment (PLC) synthesizer.
 * When `incomingSeq > lastSeq + 1`, generates up to 3 smooth fade-out concealment blocks
 * (`0.75 -> 0.50 -> 0.25`) from the last valid decoded PCM frame before playing the fresh frame.
 */
internal class AudioPlcConcealer {
    private var lastSeq: Long = -1L
    private var lastSamples: Int = 0
    private var lastChannels: Int = 0
    private var lastSampleRate: Int = 0
    private var lastBlock = ShortArray(480 * 2)
    private var plcScratch = ShortArray(480 * 2)

    fun reset() {
        lastSeq = -1L
        lastSamples = 0
        lastChannels = 0
        lastSampleRate = 0
    }

    /**
     * Checks whether packets were lost before [incomingSeq] and emits up to [MAX_CONCEAL_PACKETS]
     * linear fade-out PCM frames (`0.75`, `0.50`, `0.25`) to [onConcealFrame].
     * Returns the number of concealment frames synthesized.
     */
    fun concealGapIfNeeded(
        incomingSeq: Long,
        sampleRateHz: Int,
        channels: Int,
        onConcealFrame: (pcm: ShortArray, sampleCount: Int) -> Unit
    ): Int {
        if (lastSeq < 0L ||
            incomingSeq <= lastSeq + 1L ||
            lastSamples <= 0 ||
            lastChannels != channels ||
            lastSampleRate != sampleRateHz
        ) {
            return 0
        }
        val missing = (incomingSeq - lastSeq - 1L).coerceAtMost(MAX_CONCEAL_PACKETS.toLong()).toInt()
        if (plcScratch.size < lastSamples) {
            plcScratch = ShortArray(lastSamples)
        }
        val denom = (lastSamples - 1).coerceAtLeast(1).toFloat()
        for (pktIdx in 0 until missing) {
            val startGain = 1.0f - (pktIdx * 0.25f) // 1.00, 0.75, 0.50
            val endGain = 0.75f - (pktIdx * 0.25f) // 0.75, 0.50, 0.25
            val gainDelta = endGain - startGain
            for (i in 0 until lastSamples) {
                val gain = startGain + (gainDelta * (i / denom))
                plcScratch[i] = (lastBlock[i] * gain).toInt().coerceIn(-32768, 32767).toShort()
            }
            onConcealFrame(plcScratch, lastSamples)
        }
        return missing
    }

    fun recordDecodedFrame(seq: Long, sampleRateHz: Int, channels: Int, pcm: ShortArray, sampleCount: Int) {
        if (sampleCount <= 0) return
        if (lastBlock.size < sampleCount) {
            lastBlock = ShortArray(sampleCount)
        }
        System.arraycopy(pcm, 0, lastBlock, 0, sampleCount)
        lastSamples = sampleCount
        lastChannels = channels
        lastSampleRate = sampleRateHz
        lastSeq = seq
    }

    companion object {
        const val MAX_CONCEAL_PACKETS = 3
    }
}

internal enum class AudioWatermarkAction {
    WRITE,
    DROP_FRAME,
    FLUSH_AND_WRITE
}

/**
 * Tracks `AudioTrack` total written PCM frames against 32-bit unsigned `playbackHeadPosition`
 * (with wrap-around handling) to keep end-to-end playback queueing bounded to ~15–40 ms.
 */
internal class AudioWatermarkTracker(
    private val dropThresholdMs: Long = 40L,
    private val flushThresholdMs: Long = 80L
) {
    var totalFramesWritten: Long = 0L
        private set
    private var lastRawHead32: Long = 0L
    private var headWrapCount: Long = 0L

    fun reset() {
        totalFramesWritten = 0L
        lastRawHead32 = 0L
        headWrapCount = 0L
    }

    fun recordFramesWritten(frames: Long) {
        if (frames > 0L) {
            totalFramesWritten += frames
        }
    }

    fun computeQueuedMs(rawPlaybackHeadPosition: Int, sampleRateHz: Int): Long {
        if (sampleRateHz <= 0) return 0L
        val rawHead = rawPlaybackHeadPosition.toLong() and 0xFFFFFFFFL
        if (rawHead < lastRawHead32 && (lastRawHead32 - rawHead) > 0x80000000L) {
            headWrapCount++
        }
        lastRawHead32 = rawHead
        val totalFramesPlayed = (headWrapCount shl 32) + rawHead
        val queuedFrames = (totalFramesWritten - totalFramesPlayed).coerceAtLeast(0L)
        return (queuedFrames * 1000L) / sampleRateHz.toLong()
    }

    fun evaluate(rawPlaybackHeadPosition: Int, sampleRateHz: Int): AudioWatermarkAction {
        val queuedMs = computeQueuedMs(rawPlaybackHeadPosition, sampleRateHz)
        return when {
            queuedMs > flushThresholdMs -> AudioWatermarkAction.FLUSH_AND_WRITE
            queuedMs > dropThresholdMs -> AudioWatermarkAction.DROP_FRAME
            else -> AudioWatermarkAction.WRITE
        }
    }
}

/**
 * Controller-side low-latency real-time audio playback engine (API 26+).
 *
 * - Decouples network RX from `AudioTrack.write` via a bounded 6-frame queue (drop-oldest on burst)
 *   and a dedicated `THREAD_PRIORITY_URGENT_AUDIO` playback thread so TCP/UDP read loops never stall.
 * - Tuned for 5 ms & 10 ms frames: 20 ms jitter buffer, 40 ms drop watermark, 80 ms flush watermark.
 * - Synthesizes up to 3 linear fade-out PLC frames (`0.75 -> 0.50 -> 0.25`) on packet sequence gaps.
 */
class ControllerAudioPlayer {
    private val trackLock = Any()
    private val lifecycleLock = Any()
    private val frameQueue = ArrayBlockingQueue<AudioFrame>(MAX_QUEUED_FRAMES)
    private val watermark = AudioWatermarkTracker(
        dropThresholdMs = DROP_WATERMARK_MS,
        flushThresholdMs = FLUSH_WATERMARK_MS
    )
    private val plc = AudioPlcConcealer()

    private val running = AtomicBoolean(false)

    @Volatile
    private var muted: Boolean = false

    private var playThread: Thread? = null
    private var audioTrack: AudioTrack? = null
    private var configuredSampleRate: Int = 0
    private var configuredChannels: Int = 0
    private var pcmScratch: ShortArray = ShortArray(480 * 2)

    val isMuted: Boolean
        get() = muted

    fun setMuted(mute: Boolean) {
        muted = mute
        if (mute) {
            frameQueue.clear()
        }
        synchronized(trackLock) {
            if (mute) {
                plc.reset()
            }
            val track = audioTrack ?: return
            if (mute) {
                runCatching { track.pause(); track.flush() }
                watermark.reset()
            } else {
                runCatching { track.play() }
            }
        }
    }

    fun playFrame(frame: AudioFrame) {
        if (muted) return
        val hdr = frame.header
        if (hdr.channels !in 1..2 || hdr.sampleRateHz !in 8_000..96_000 || hdr.samplesPerChannel <= 0) {
            return
        }
        ensurePlaybackThreadRunning()
        // Non-blocking enqueue: drop oldest buffered frame if burst arrives so RX thread never blocks
        if (!frameQueue.offer(frame)) {
            frameQueue.poll()
            frameQueue.offer(frame)
        }
    }

    private fun ensurePlaybackThreadRunning() {
        if (running.get() && playThread?.isAlive == true) return
        synchronized(lifecycleLock) {
            if (running.get() && playThread?.isAlive == true) return
            running.set(true)
            playThread = Thread({
                runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO) }
                playbackLoop()
            }, "w2w-audio-player").apply {
                isDaemon = true
                start()
            }
        }
    }

    private fun playbackLoop() {
        while (running.get()) {
            val frame = try {
                frameQueue.poll(50L, TimeUnit.MILLISECONDS)
            } catch (_: InterruptedException) {
                if (!running.get()) break
                continue
            } ?: continue

            if (muted) {
                frameQueue.clear()
                continue
            }
            renderFrameOnPlaybackThread(frame)
        }
    }

    private fun renderFrameOnPlaybackThread(frame: AudioFrame) {
        val hdr = frame.header
        val channels = hdr.channels
        val sampleRate = hdr.sampleRateHz
        val samplesPerChannel = hdr.samplesPerChannel
        val totalSamples = samplesPerChannel * channels

        synchronized(trackLock) {
            if (muted || !running.get()) return
            val track = ensureTrackLocked(sampleRate, channels) ?: return

            when (watermark.evaluate(track.playbackHeadPosition, sampleRate)) {
                AudioWatermarkAction.DROP_FRAME -> return
                AudioWatermarkAction.FLUSH_AND_WRITE -> {
                    runCatching {
                        track.pause()
                        track.flush()
                        track.play()
                    }
                    watermark.reset()
                    plc.reset()
                }
                AudioWatermarkAction.WRITE -> Unit
            }

            // Smooth linear fade-out PLC for up to 3 missing packets before writing the newly arrived frame
            plc.concealGapIfNeeded(hdr.seq, sampleRate, channels) { concealPcm, concealSamples ->
                writePcmLocked(track, concealPcm, concealSamples, channels)
            }

            if (pcmScratch.size < totalSamples) {
                pcmScratch = ShortArray(maxOf(totalSamples, pcmScratch.size * 2))
            }

            val decodedSamples = when (hdr.audioCodec) {
                AudioCodec.ADPCM -> {
                    AudioCodecAdpcm.decodeInto(
                        adpcm = frame.payload,
                        inOffset = 0,
                        inLen = frame.header.payloadLen.coerceAtMost(frame.payload.size),
                        samplesPerChannel = samplesPerChannel,
                        channels = channels,
                        outPcm = pcmScratch
                    )
                }

                AudioCodec.PCM16 -> {
                    val bytesAvailable = frame.header.payloadLen.coerceAtMost(frame.payload.size)
                    val sampleCount = minOf(totalSamples, bytesAvailable / 2)
                    for (i in 0 until sampleCount) {
                        val lo = frame.payload[i * 2].toInt() and 0xFF
                        val hi = frame.payload[i * 2 + 1].toInt() and 0xFF
                        pcmScratch[i] = ((hi shl 8) or lo).toShort()
                    }
                    sampleCount
                }

                else -> 0
            }

            // Keep sample count aligned to channel frame boundaries
            val alignedSamples = (decodedSamples / channels) * channels
            if (alignedSamples > 0) {
                writePcmLocked(track, pcmScratch, alignedSamples, channels)
                plc.recordDecodedFrame(hdr.seq, sampleRate, channels, pcmScratch, alignedSamples)
            }
        }
    }

    private fun writePcmLocked(track: AudioTrack, pcm: ShortArray, sampleCount: Int, channels: Int) {
        var offset = 0
        var retries = 0
        while (offset < sampleCount && running.get() && !muted) {
            val remaining = sampleCount - offset
            val written = runCatching {
                track.write(pcm, offset, remaining, AudioTrack.WRITE_NON_BLOCKING)
            }.getOrElse { -1 }

            if (written > 0) {
                offset += written
                val framesWritten = written / channels
                watermark.recordFramesWritten(framesWritten.toLong())
            } else if (written == 0) {
                if (retries >= MAX_PARTIAL_WRITE_RETRIES) {
                    break
                }
                retries++
                try {
                    Thread.sleep(2L)
                } catch (_: InterruptedException) {
                    break
                }
            } else {
                // Dead audio server or invalid state: release so next frame recreates cleanly
                AppLogger.w("AudioPlayer", "AudioTrack.write error ($written); resetting track")
                releaseTrackLocked()
                break
            }
        }
    }

    private fun ensureTrackLocked(sampleRateHz: Int, channels: Int): AudioTrack? {
        val existing = audioTrack
        if (existing != null &&
            existing.state == AudioTrack.STATE_INITIALIZED &&
            configuredSampleRate == sampleRateHz &&
            configuredChannels == channels
        ) {
            if (existing.playState != AudioTrack.PLAYSTATE_PLAYING) {
                runCatching { existing.play() }
            }
            return existing
        }

        releaseTrackLocked()

        val channelOut = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val minBuf = AudioTrack.getMinBufferSize(
            sampleRateHz,
            channelOut,
            AudioFormat.ENCODING_PCM_16BIT
        ).coerceAtLeast(1024)
        // ~20 ms low-latency jitter buffer (tuned for 5ms & 10ms frames)
        val jitterBufBytes = (sampleRateHz * channels * 2 * JITTER_BUFFER_MS) / 1000
        val bufferBytes = maxOf(minBuf, jitterBufBytes)

        val track = runCatching {
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_GAME)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                .build()
            val format = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(sampleRateHz)
                .setChannelMask(channelOut)
                .build()
            AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setBufferSizeInBytes(bufferBytes)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                .build()
        }.onFailure { err ->
            AppLogger.w("AudioPlayer", "Failed to create AudioTrack (${sampleRateHz}Hz ch=$channels): ${err.message}")
        }.getOrNull() ?: return null

        if (track.state != AudioTrack.STATE_INITIALIZED) {
            runCatching { track.release() }
            return null
        }

        watermark.reset()
        plc.reset()
        runCatching { track.play() }
        audioTrack = track
        configuredSampleRate = sampleRateHz
        configuredChannels = channels
        AppLogger.i("AudioPlayer", "Started low-latency AudioTrack (${sampleRateHz}Hz, ch=$channels, buf=${bufferBytes}B)")
        return track
    }

    fun stop() {
        val threadToJoin: Thread?
        synchronized(lifecycleLock) {
            running.set(false)
            threadToJoin = playThread
            playThread = null
        }
        frameQueue.clear()
        threadToJoin?.interrupt()
        if (threadToJoin != null && threadToJoin !== Thread.currentThread()) {
            runCatching { threadToJoin.join(250L) }
        }
        synchronized(trackLock) {
            releaseTrackLocked()
        }
    }

    fun release() {
        stop()
    }

    private fun releaseTrackLocked() {
        val track = audioTrack
        audioTrack = null
        configuredSampleRate = 0
        configuredChannels = 0
        watermark.reset()
        plc.reset()
        if (track != null) {
            runCatching { track.pause() }
            runCatching { track.flush() }
            runCatching { track.stop() }
            runCatching { track.release() }
        }
    }

    companion object {
        private const val MAX_QUEUED_FRAMES = 6
        private const val JITTER_BUFFER_MS = 20
        private const val DROP_WATERMARK_MS = 40L
        private const val FLUSH_WATERMARK_MS = 80L
        private const val MAX_PARTIAL_WRITE_RETRIES = 2
    }
}
