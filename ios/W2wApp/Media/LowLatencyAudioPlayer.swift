import AVFoundation
import Foundation
import W2wCoreKit

/// Real-time 48 kHz stereo low-latency audio player powered by `AVAudioEngine` + `AVAudioPlayerNode`.
/// Decodes incoming `"WA"` IMA-ADPCM or PCM16 frames and enforces a bounded scheduling queue
/// (dropping stale packets above 4 queued buffers = 40 ms) to prevent audio drift.
public final class LowLatencyAudioPlayer: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let playerNode = AVAudioPlayerNode()
    private let adpcmDecoder = ImaAdpcmDecoder()
    private let audioQueue = DispatchQueue(label: "com.w2w.audio-player", qos: .userInteractive)

    private var activeFormat: AVAudioFormat?
    private var isStarted: Bool = false
    private var isMuted: Bool = false

    private let bufferCountLock = NSLock()
    private var scheduledBuffers: Int = 0
    private let maxScheduledBuffers: Int = 4 // 4 × 10 ms = 40 ms cap

    public init() {}

    deinit {
        stop()
    }

    public func setMuted(_ muted: Bool) {
        audioQueue.async { [weak self] in
            self?.isMuted = muted
            self?.playerNode.volume = muted ? 0.0 : 1.0
        }
    }

    public func start(sampleRate: Double = 48_000, channels: AVAudioChannelCount = 2) {
        audioQueue.async { [weak self] in
            self?.startOnQueue(sampleRate: sampleRate, channels: channels)
        }
    }

    public func stop() {
        audioQueue.async { [weak self] in
            guard let self, self.isStarted else { return }
            self.playerNode.stop()
            self.engine.stop()
            self.isStarted = false
            self.bufferCountLock.lock()
            self.scheduledBuffers = 0
            self.bufferCountLock.unlock()
        }
    }

    public func enqueueAudioFrame(_ frame: AudioFrame) {
        audioQueue.async { [weak self] in
            guard let self, !self.isMuted else { return }

            let rate = Double(frame.header.sampleRateHz)
            let ch = AVAudioChannelCount(frame.header.channels)
            if !self.isStarted || self.activeFormat?.sampleRate != rate || self.activeFormat?.channelCount != ch {
                self.startOnQueue(sampleRate: rate, channels: ch)
            }
            guard let format = self.activeFormat else { return }

            // Drop stale packets if playback queue exceeds 40 ms cap to eliminate drift
            self.bufferCountLock.lock()
            let currentQueued = self.scheduledBuffers
            self.bufferCountLock.unlock()
            if currentQueued >= self.maxScheduledBuffers {
                return
            }

            let pcm16: [Int16]
            switch frame.header.codec {
            case .adpcm:
                guard let decoded = try? self.adpcmDecoder.decodeBlock(
                    channels: frame.header.channels,
                    samplesPerChannel: Int(frame.header.samplesPerChannel),
                    src: frame.payload
                ) else { return }
                pcm16 = decoded

            case .pcm16:
                let sampleCount = frame.payload.count / 2
                var samples = [Int16](repeating: 0, count: sampleCount)
                frame.payload.withUnsafeBytes { raw in
                    let bytes = raw.bindMemory(to: UInt8.self)
                    for i in 0..<sampleCount {
                        let lo = UInt16(bytes[i * 2])
                        let hi = UInt16(bytes[i * 2 + 1]) << 8
                        samples[i] = Int16(bitPattern: lo | hi)
                    }
                }
                pcm16 = samples

            case .opus:
                return
            }

            let framesPerChannel = pcm16.count / Int(ch)
            guard framesPerChannel > 0,
                  let pcmBuffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(framesPerChannel)) else {
                return
            }
            pcmBuffer.frameLength = AVAudioFrameCount(framesPerChannel)

            guard let channelData = pcmBuffer.floatChannelData else { return }
            let scale: Float = 1.0 / 32768.0
            if ch == 2 {
                let left = channelData[0]
                let right = channelData[1]
                for i in 0..<framesPerChannel {
                    left[i] = Float(pcm16[i * 2]) * scale
                    right[i] = Float(pcm16[i * 2 + 1]) * scale
                }
            } else {
                let mono = channelData[0]
                for i in 0..<framesPerChannel {
                    mono[i] = Float(pcm16[i]) * scale
                }
            }

            self.bufferCountLock.lock()
            self.scheduledBuffers += 1
            self.bufferCountLock.unlock()

            self.playerNode.scheduleBuffer(pcmBuffer) { [weak self] in
                guard let self else { return }
                self.bufferCountLock.lock()
                self.scheduledBuffers = max(0, self.scheduledBuffers - 1)
                self.bufferCountLock.unlock()
            }

            if !self.playerNode.isPlaying {
                self.playerNode.play()
            }
        }
    }

    private func startOnQueue(sampleRate: Double, channels: AVAudioChannelCount) {
        if isStarted {
            playerNode.stop()
            engine.stop()
            engine.detach(playerNode)
            isStarted = false
        }

        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.playback, mode: .gameChat, options: [.mixWithOthers])
            try session.setPreferredSampleRate(sampleRate)
            try session.setPreferredIOBufferDuration(0.010) // 10 ms low-latency hardware buffer
            try session.setActive(true)
        } catch {
            AppLogger.shared.warn("Audio", "AVAudioSession low-latency config failed: \(error.localizedDescription)")
        }

        guard let format = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: sampleRate,
            channels: channels,
            interleaved: false
        ) else { return }

        engine.attach(playerNode)
        engine.connect(playerNode, to: engine.mainMixerNode, format: format)
        playerNode.volume = isMuted ? 0.0 : 1.0

        do {
            try engine.start()
            playerNode.play()
            activeFormat = format
            isStarted = true
            bufferCountLock.lock()
            scheduledBuffers = 0
            bufferCountLock.unlock()
        } catch {
            AppLogger.shared.error("Audio", "AVAudioEngine start failed: \(error.localizedDescription)")
        }
    }
}
