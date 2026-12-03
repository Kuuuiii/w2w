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
 * `USAGE_GAME`, and `USAGE_UNKNOWN` at 48 kHz stereo (10 ms = 480 samples/ch), encodes with
 * zero-alloc IMA-ADPCM (`487 B` per frame), and delivers [AudioFrame]s.
 * Gracefully no-ops on API < 29 or when `RECORD_AUDIO` permission is not granted (never crashes).
 */
class HostAudioCapture {
    private val running = AtomicBoolean(false)
    private val seqCounter = AtomicLong(1L)
    private val lock = Any()

    private var audioRecord: AudioRecord? = null
    private var captureThread: Thread? = null

    val isCapturing: Boolean
        get() = running.get()

    @SuppressLint("MissingPermission")
    fun start(
        context: Context,
        mediaProjection: MediaProjection,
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
            AppLogger.i("AudioCapture", "RECORD_AUDIO permission not granted; continuing video-only sharing")
            return false
        }

        synchronized(lock) {
            stopLocked()
            val record = runCatching {
                val captureConfig = AudioPlaybackCaptureConfiguration.Builder(mediaProjection)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                    .addMatchingUsage(AudioAttributes.USAGE_GAME)
                    .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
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
                ).coerceAtLeast(FRAME_BYTES * 2)
                val targetBuf = maxOf(minBuf, FRAME_BYTES * 4)

                AudioRecord.Builder()
                    .setAudioFormat(audioFormat)
                    .setBufferSizeInBytes(targetBuf)
                    .setAudioPlaybackCaptureConfig(captureConfig)
                    .build()
            }.onFailure { err ->
                AppLogger.w("AudioCapture", "AudioRecord init failed (${err.message}); continuing video-only")
            }.getOrNull() ?: return false

            if (record.state != AudioRecord.STATE_INITIALIZED) {
                AppLogger.w("AudioCapture", "AudioRecord not initialized; continuing video-only")
                runCatching { record.release() }
                return false
            }

            val started = runCatching {
                record.startRecording()
                true
            }.onFailure { err ->
                AppLogger.w("AudioCapture", "AudioRecord.startRecording failed: ${err.message}")
                runCatching { record.release() }
            }.getOrDefault(false)
            if (!started) return false

            audioRecord = record
            running.set(true)
            captureThread = Thread({
                Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
                captureLoop(record, onAudioFrame)
            }, "w2w-audio-capture").apply { start() }
            AppLogger.i("AudioCapture", "Started 48kHz stereo ADPCM playback capture (10ms frames, 487B/pkt)")
            return true
        }
    }

    private fun captureLoop(record: AudioRecord, onAudioFrame: (AudioFrame) -> Unit) {
        val pcmBuf = ShortArray(SAMPLES_PER_CHANNEL * CHANNELS)
        val encodedScratch = ByteArray(AudioCodecAdpcm.encodedSizeBytes(SAMPLES_PER_CHANNEL, CHANNELS))
        val encoder = AudioCodecAdpcm()

        while (running.get()) {
            var filled = 0
            while (filled < pcmBuf.size && running.get()) {
                val read = runCatching {
                    record.read(pcmBuf, filled, pcmBuf.size - filled, AudioRecord.READ_BLOCKING)
                }.getOrElse { -1 }
                if (read <= 0) {
                    if (!running.get()) return
                    break
                }
                filled += read
            }
            if (!running.get() || filled < pcmBuf.size) continue

            val encodedLen = encoder.encodeInto(
                pcm = pcmBuf,
                samplesPerChannel = SAMPLES_PER_CHANNEL,
                channels = CHANNELS,
                out = encodedScratch,
                outOffset = 0
            )
            val payload = encodedScratch.copyOf(encodedLen)
            val header = AudioFrameHeader(
                codec = AudioCodec.ADPCM.code,
                channels = CHANNELS,
                sampleRateHz = SAMPLE_RATE_HZ,
                samplesPerChannel = SAMPLES_PER_CHANNEL,
                seq = seqCounter.getAndIncrement(),
                timestampMsLow = System.currentTimeMillis() and 0xFFFFFFFFL,
                payloadLen = encodedLen
            )
            onAudioFrame(AudioFrame(header, payload))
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
        const val SAMPLES_PER_CHANNEL: Int = 480 // 10 ms @ 48 kHz
        private const val FRAME_BYTES: Int = SAMPLES_PER_CHANNEL * CHANNELS * 2
    }
}

internal enum class AudioWatermarkAction {
    WRITE,
    DROP_FRAME,
    FLUSH_AND_WRITE
}

/**
 * Tracks `AudioTrack` total written PCM frames against 32-bit unsigned `playbackHeadPosition`
 * (with wrap-around handling) to keep end-to-end playback queueing bounded to ~20–40 ms.
 */
internal class AudioWatermarkTracker(
    private val dropThresholdMs: Long = 60L,
    private val flushThresholdMs: Long = 120L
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
 * - Decouples network RX from `AudioTrack.write` via a bounded 4-frame queue (drop-oldest on burst)
 *   and a dedicated `THREAD_PRIORITY_URGENT_AUDIO` playback thread so TCP/UDP read loops never stall.
 * - Continuously tracks `totalFramesWritten` vs 32-bit `AudioTrack.playbackHeadPosition` to drop
 *   stale frames above 60 ms and flush above 120 ms, clamping audio latency to ~20–40 ms.
 */
class ControllerAudioPlayer {
    private val trackLock = Any()
    private val lifecycleLock = Any()
    private val frameQueue = ArrayBlockingQueue<AudioFrame>(MAX_QUEUED_FRAMES)
    private val watermark = AudioWatermarkTracker(
        dropThresholdMs = DROP_WATERMARK_MS,
        flushThresholdMs = FLUSH_WATERMARK_MS
    )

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
                }
                AudioWatermarkAction.WRITE -> Unit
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
        // ~30 ms low-latency jitter buffer
        val jitterBufBytes = (sampleRateHz * channels * 2 * 30) / 1000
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
        if (track != null) {
            runCatching { track.pause() }
            runCatching { track.flush() }
            runCatching { track.stop() }
            runCatching { track.release() }
        }
    }

    companion object {
        private const val MAX_QUEUED_FRAMES = 4
        private const val DROP_WATERMARK_MS = 60L
        private const val FLUSH_WATERMARK_MS = 120L
        private const val MAX_PARTIAL_WRITE_RETRIES = 2
    }
}
