import AVFoundation
import CoreMedia
import CoreVideo
import Darwin
import Foundation
import ReplayKit
import VideoToolbox
import W2wCoreKit

/// ReplayKit Broadcast Upload Extension for iOS/iPadOS Host Mode.
/// Captures system screen frames via `VTCompressionSession` (real-time low-latency H.264/HEVC)
/// and app/mic audio encoded to self-synchronizing IMA-ADPCM (`"WA"`), streaming over the
/// shared App Group Unix domain socket to the main `W2wApp` Host session.
final class SampleHandler: RPBroadcastSampleHandler {
    private static let appGroupIdentifier = "group.com.w2w.app.shared"
    private static let socketFileName = "w2w_broadcast.sock"

    private let encodeQueue = DispatchQueue(label: "com.w2w.broadcast.encode", qos: .userInteractive)
    private let ipcQueue = DispatchQueue(label: "com.w2w.broadcast.ipc", qos: .userInteractive)

    private var ipcFd: Int32 = -1
    private var compressionSession: VTCompressionSession?
    private var encodedWidth: Int32 = 0
    private var encodedHeight: Int32 = 0
    private var useHevc: Bool = false

    private var videoSeq: UInt32 = 1
    private var audioSeq: UInt32 = 1
    private let startTimeNs: UInt64 = DispatchTime.now().uptimeNanoseconds

    // Audio accumulation buffer (480 stereo samples = 960 Int16 values = 10ms @ 48kHz)
    private var pcmAccumulator: [Int16] = []
    private var adpcmEncoder = try! ImaAdpcmEncoder(channels: 2)
    private var lastAudioSampleRate: UInt16 = 48_000

    override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
        if let preferHevc = setupInfo?["hevc"] as? Bool {
            useHevc = preferHevc
        }
        ipcQueue.async { [weak self] in
            self?.connectIpcSocket()
        }
    }

    override func broadcastPaused() {
        // Keep IPC and encoder alive for seamless resume
    }

    override func broadcastResumed() {
        // Next frame will naturally continue streaming
    }

    override func broadcastFinished() {
        encodeQueue.sync {
            self.teardownEncoder()
            self.pcmAccumulator.removeAll(keepingCapacity: false)
        }
        ipcQueue.sync {
            if self.ipcFd >= 0 {
                Darwin.close(self.ipcFd)
                self.ipcFd = -1
            }
        }
    }

    override func processSampleBuffer(_ sampleBuffer: CMSampleBuffer, with sampleBufferType: RPSampleBufferType) {
        switch sampleBufferType {
        case .video:
            guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
            let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
            let duration = CMSampleBufferGetDuration(sampleBuffer)
            encodeQueue.async { [weak self] in
                self?.encodeVideoFrame(pixelBuffer: pixelBuffer, pts: pts, duration: duration)
            }

        case .audioApp, .audioMic:
            encodeQueue.async { [weak self] in
                self?.processAudioSampleBuffer(sampleBuffer)
            }

        @unknown default:
            break
        }
    }

    // MARK: - VideoToolbox Real-Time Hardware Encoder

    private func encodeVideoFrame(pixelBuffer: CVPixelBuffer, pts: CMTime, duration: CMTime) {
        let rawW = Int32(CVPixelBufferGetWidth(pixelBuffer))
        let rawH = Int32(CVPixelBufferGetHeight(pixelBuffer))
        guard rawW > 0 && rawH > 0 else { return }

        // Cap long edge at 1280px to stay safely under ReplayKit's 50 MiB extension memory ceiling
        let (targetW, targetH) = computeCappedEvenDimensions(width: rawW, height: rawH, maxLongEdge: 1280)
        if compressionSession == nil || encodedWidth != targetW || encodedHeight != targetH {
            setupEncoder(width: targetW, height: targetH)
        }
        guard let session = compressionSession else { return }

        var flags: VTEncodeInfoFlags = []
        VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: pts,
            duration: duration,
            frameProperties: nil,
            sourceFrameRefcon: nil,
            infoFlagsOut: &flags
        )
    }

    private func setupEncoder(width: Int32, height: Int32) {
        teardownEncoder()

        let codecType: CMVideoCodecType = useHevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        let selfPtr = Unmanaged.passUnretained(self).toOpaque()
        var sessionOut: VTCompressionSession?

        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: codecType,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: Self.compressionOutputCallback,
            refcon: selfPtr,
            compressionSessionOut: &sessionOut
        )
        guard status == noErr, let session = sessionOut else { return }

        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(
            session,
            key: kVTCompressionPropertyKey_ProfileLevel,
            value: useHevc ? kVTProfileLevel_HEVC_Main_AutoLevel : kVTProfileLevel_H264_Main_AutoLevel
        )
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: 6_000_000))
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: NSNumber(value: 60))
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: NSNumber(value: 2.0))
        VTCompressionSessionPrepareToEncodeFrames(session)

        self.compressionSession = session
        self.encodedWidth = width
        self.encodedHeight = height
    }

    private func teardownEncoder() {
        if let session = compressionSession {
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(session)
            compressionSession = nil
        }
        encodedWidth = 0
        encodedHeight = 0
    }

    private static let compressionOutputCallback: VTCompressionOutputCallback = { refcon, _, status, _, sampleBuffer in
        guard status == noErr,
              let refcon,
              let sampleBuffer else {
            return
        }
        let handler = Unmanaged<SampleHandler>.fromOpaque(refcon).takeUnretainedValue()
        handler.handleEncodedSampleBuffer(sampleBuffer)
    }

    private func handleEncodedSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }

        var isKeyframe = true
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFDictionary.self)
            if let notSync = CFDictionaryGetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque()) {
                isKeyframe = !CFBooleanGetValue(unsafeBitCast(notSync, to: CFBoolean.self))
            }
        }

        var annexB = Data()
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]

        // Prepend VPS/SPS/PPS parameter sets in Annex-B format on every keyframe
        if isKeyframe, let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) {
            if useHevc {
                var paramCount = 0
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    formatDesc, parameterSetIndex: 0, parameterSetPointerOut: nil,
                    parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil
                )
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size = 0
                    if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        formatDesc, parameterSetIndex: idx, parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr, size > 0 {
                        annexB.append(contentsOf: startCode)
                        annexB.append(ptr, count: size)
                    }
                }
            } else {
                var paramCount = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    formatDesc, parameterSetIndex: 0, parameterSetPointerOut: nil,
                    parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil
                )
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        formatDesc, parameterSetIndex: idx, parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr, size > 0 {
                        annexB.append(contentsOf: startCode)
                        annexB.append(ptr, count: size)
                    }
                }
            }
        }

        // Convert 4-byte length-prefixed AVCC/HVCC NAL units into Annex-B stream
        var totalLength = 0
        var rawPtr: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(dataBuffer, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalLength, dataPointerOut: &rawPtr) == kCMBlockBufferNoErr,
              let basePtr = rawPtr else {
            return
        }

        let u8Ptr = UnsafeRawPointer(basePtr).assumingMemoryBound(to: UInt8.self)
        var offset = 0
        while offset + 4 <= totalLength {
            let nalLen = (Int(u8Ptr[offset]) << 24)
                | (Int(u8Ptr[offset + 1]) << 16)
                | (Int(u8Ptr[offset + 2]) << 8)
                | Int(u8Ptr[offset + 3])
            offset += 4
            guard nalLen > 0 && offset + nalLen <= totalLength else { break }
            annexB.append(contentsOf: startCode)
            annexB.append(u8Ptr.advanced(by: offset), count: nalLen)
            offset += nalLen
        }

        guard !annexB.isEmpty else { return }

        let seq = videoSeq
        videoSeq &+= 1
        let tsMs = (DispatchTime.now().uptimeNanoseconds &- startTimeNs) / 1_000_000
        let codec: VideoCodec = useHevc ? .hevc : .h264

        if let frame = try? MediaFrame(
            codec: codec,
            keyframe: isKeyframe,
            width: UInt16(clamping: encodedWidth),
            height: UInt16(clamping: encodedHeight),
            seq: seq,
            timestampMs: tsMs,
            payload: annexB
        ), let wire = try? frame.encode() {
            sendToHostApp(wire)
        }
    }

    // MARK: - Audio Capture -> 48kHz Stereo IMA-ADPCM ("WA")

    private func processAudioSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(formatDesc) else {
            return
        }
        let asbd = asbdPtr.pointee
        let channels = max(1, Int(asbd.mChannelsPerFrame))
        let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
        let isBigEndian = (asbd.mFormatFlags & kAudioFormatFlagIsBigEndian) != 0
        let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
        let rate = UInt16(clamping: Int(asbd.mSampleRate.rounded()))
        if rate > 0 { lastAudioSampleRate = rate }

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
        var totalBytes = 0
        var dataPtr: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(blockBuffer, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &totalBytes, dataPointerOut: &dataPtr) == kCMBlockBufferNoErr,
              let basePtr = dataPtr, totalBytes > 0 else {
            return
        }

        let raw = UnsafeRawPointer(basePtr)
        var stereoPcm: [Int16] = []

        if isFloat && asbd.mBitsPerChannel == 32 {
            let floatCount = totalBytes / 4
            let floats = raw.assumingMemoryBound(to: Float.self)
            let frames = floatCount / channels
            stereoPcm.reserveCapacity(frames * 2)
            for i in 0..<frames {
                let lVal: Float
                let rVal: Float
                if channels >= 2 {
                    if isNonInterleaved {
                        lVal = floats[i]
                        rVal = floats[frames + i]
                    } else {
                        lVal = floats[i * channels]
                        rVal = floats[i * channels + 1]
                    }
                } else {
                    lVal = floats[i]
                    rVal = lVal
                }
                stereoPcm.append(Int16(clamping: Int((max(-1.0, min(1.0, lVal)) * 32767.0).rounded())))
                stereoPcm.append(Int16(clamping: Int((max(-1.0, min(1.0, rVal)) * 32767.0).rounded())))
            }
        } else if !isFloat && asbd.mBitsPerChannel == 16 {
            let sampleCount = totalBytes / 2
            let u16s = raw.assumingMemoryBound(to: UInt16.self)
            let frames = sampleCount / channels
            stereoPcm.reserveCapacity(frames * 2)
            for i in 0..<frames {
                let readSample = { (idx: Int) -> Int16 in
                    let v = isBigEndian ? UInt16(bigEndian: u16s[idx]) : UInt16(littleEndian: u16s[idx])
                    return Int16(bitPattern: v)
                }
                if channels >= 2 {
                    if isNonInterleaved {
                        stereoPcm.append(readSample(i))
                        stereoPcm.append(readSample(frames + i))
                    } else {
                        stereoPcm.append(readSample(i * channels))
                        stereoPcm.append(readSample(i * channels + 1))
                    }
                } else {
                    let s = readSample(i)
                    stereoPcm.append(s)
                    stereoPcm.append(s)
                }
            }
        }

        guard !stereoPcm.isEmpty else { return }
        pcmAccumulator.append(contentsOf: stereoPcm)

        let blockSamples = 480 * 2 // 10ms @ 48kHz stereo
        while pcmAccumulator.count >= blockSamples {
            let chunk = Array(pcmAccumulator.prefix(blockSamples))
            pcmAccumulator.removeFirst(blockSamples)

            if let adpcm = try? adpcmEncoder.encodeBlock(chunk) {
                let seq = audioSeq
                audioSeq &+= 1
                let tsMsLow = UInt32(truncatingIfNeeded: (DispatchTime.now().uptimeNanoseconds &- startTimeNs) / 1_000_000)
                if let audioFrame = try? AudioFrame(
                    codec: .adpcm,
                    channels: 2,
                    sampleRateHz: lastAudioSampleRate,
                    samplesPerChannel: 480,
                    seq: seq,
                    timestampMsLow: tsMsLow,
                    payload: adpcm
                ), let wire = try? audioFrame.encode() {
                    sendToHostApp(wire)
                }
            }
        }
    }

    // MARK: - App Group Unix Domain Socket Client

    private func connectIpcSocket() {
        guard ipcFd < 0,
              let container = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: Self.appGroupIdentifier) else {
            return
        }
        let path = container.appendingPathComponent(Self.socketFileName).path
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return }

        var noSigPipe: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        let maxLen = MemoryLayout.size(ofValue: addr.sun_path) - 1
        guard bytes.count <= maxLen else {
            Darwin.close(fd)
            return
        }
        withUnsafeMutablePointer(to: &addr.sun_path) { ptr in
            ptr.withMemoryRebound(to: UInt8.self, capacity: maxLen + 1) { dst in
                for i in 0..<bytes.count { dst[i] = bytes[i] }
                dst[bytes.count] = 0
            }
        }

        let res = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.connect(fd, sa, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        if res == 0 {
            self.ipcFd = fd
        } else {
            Darwin.close(fd)
        }
    }

    private func sendToHostApp(_ data: Data) {
        ipcQueue.async { [weak self] in
            guard let self else { return }
            if self.ipcFd < 0 {
                self.connectIpcSocket()
            }
            guard self.ipcFd >= 0 else { return }

            var offset = 0
            let total = data.count
            data.withUnsafeBytes { raw in
                guard let base = raw.baseAddress else { return }
                while offset < total {
                    let written = Darwin.write(self.ipcFd, base.advanced(by: offset), total - offset)
                    if written <= 0 {
                        Darwin.close(self.ipcFd)
                        self.ipcFd = -1
                        return
                    }
                    offset += written
                }
            }
        }
    }

    private func computeCappedEvenDimensions(width: Int32, height: Int32, maxLongEdge: Int32) -> (Int32, Int32) {
        let longEdge = max(width, height)
        if longEdge <= maxLongEdge {
            return (width & ~1, height & ~1)
        }
        let scale = Double(maxLongEdge) / Double(longEdge)
        let w = max(2, Int32((Double(width) * scale).rounded()) & ~1)
        let h = max(2, Int32((Double(height) * scale).rounded()) & ~1)
        return (w, h)
    }
}
