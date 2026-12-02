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

/**
 * Controller-side low-latency real-time audio playback engine (API 26+).
 *
 * Uses `AudioTrack.PERFORMANCE_MODE_LOW_LATENCY` with a ~30 ms jitter buffer and pre-allocated
 * PCM decode scratch buffer to decode incoming `ADPCM` or `PCM16` [AudioFrame]s with zero steady-state GC.
 */
class ControllerAudioPlayer {
    private val lock = Any()

    @Volatile
    private var muted: Boolean = false

    private var audioTrack: AudioTrack? = null
    private var configuredSampleRate: Int = 0
    private var configuredChannels: Int = 0
    private var pcmScratch: ShortArray = ShortArray(480 * 2)

    val isMuted: Boolean
        get() = muted

    fun setMuted(mute: Boolean) {
        muted = mute
        synchronized(lock) {
            val track = audioTrack ?: return
            if (mute) {
                runCatching { track.pause(); track.flush() }
            } else {
                runCatching { track.play() }
            }
        }
    }

    fun playFrame(frame: AudioFrame) {
        if (muted) return
        val hdr = frame.header
        val channels = hdr.channels
        val sampleRate = hdr.sampleRateHz
        val samplesPerChannel = hdr.samplesPerChannel
        if (channels !in 1..2 || sampleRate !in 8_000..96_000 || samplesPerChannel <= 0) return

        val totalSamples = samplesPerChannel * channels
        synchronized(lock) {
            if (muted) return
            val track = ensureTrackLocked(sampleRate, channels) ?: return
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

            if (decodedSamples > 0) {
                runCatching {
                    track.write(pcmScratch, 0, decodedSamples, AudioTrack.WRITE_NON_BLOCKING)
                }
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

        runCatching { track.play() }
        audioTrack = track
        configuredSampleRate = sampleRateHz
        configuredChannels = channels
        AppLogger.i("AudioPlayer", "Started low-latency AudioTrack (${sampleRateHz}Hz, ch=$channels, buf=${bufferBytes}B)")
        return track
    }

    fun stop() {
        synchronized(lock) {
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
        if (track != null) {
            runCatching { track.pause() }
            runCatching { track.flush() }
            runCatching { track.stop() }
            runCatching { track.release() }
        }
    }
}
