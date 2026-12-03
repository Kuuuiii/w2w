import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import UIKit
import VideoToolbox
import W2wCoreKit

/// Hardware-accelerated zero-copy H.264 / HEVC video decoder & low-latency renderer
/// feeding `AVSampleBufferDisplayLayer` directly, with JPEG `UIImage` fallback.
///
/// Converts Annex-B NAL streams (`00 00 01` / `00 00 00 01`) to AVCC/HVCC 4-byte length-prefixed
/// `CMSampleBuffer`s with `kCMSampleAttachmentKey_DisplayImmediately = true` so frames never queue up.
public final class VideoToolboxDecoder: @unchecked Sendable {
    public let displayLayer: AVSampleBufferDisplayLayer

    private let decodeQueue = DispatchQueue(label: "com.w2w.videotoolbox-decoder", qos: .userInteractive)
    private var formatDescription: CMVideoFormatDescription?
    private var activeCodec: VideoCodec?

    // H.264 parameter sets
    private var h264Sps: Data?
    private var h264Pps: Data?

    // HEVC parameter sets
    private var hevcVps: Data?
    private var hevcSps: Data?
    private var hevcPps: Data?

    private var waitingForKeyframe: Bool = true
    private var lastKeyframeRequestTime: CFAbsoluteTime = 0

    public var onJpegFrame: ((UIImage) -> Void)?
    public var onRequestKeyframe: (() -> Void)?

    public init() {
        let layer = AVSampleBufferDisplayLayer()
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = UIColor.black.cgColor
        self.displayLayer = layer
    }

    public func setDisplayMode(_ mode: DisplayMode) {
        DispatchQueue.main.async { [weak self] in
            self?.displayLayer.videoGravity = (mode == .fill) ? .resizeAspectFill : .resizeAspect
        }
    }

    public func reset() {
        decodeQueue.async { [weak self] in
            guard let self else { return }
            self.formatDescription = nil
            self.activeCodec = nil
            self.h264Sps = nil
            self.h264Pps = nil
            self.hevcVps = nil
            self.hevcSps = nil
            self.hevcPps = nil
            self.waitingForKeyframe = true
            DispatchQueue.main.async {
                self.displayLayer.flushAndRemoveImage()
            }
        }
    }

    public func enqueueFrame(_ frame: MediaFrame) {
        decodeQueue.async { [weak self] in
            self?.processFrame(frame)
        }
    }

    private func processFrame(_ frame: MediaFrame) {
        switch frame.header.codec {
        case .jpeg:
            if let img = UIImage(data: frame.payload) {
                DispatchQueue.main.async { [weak self] in
                    self?.onJpegFrame?(img)
                }
            }
            return

        case .h264, .hevc:
            if activeCodec != frame.header.codec {
                activeCodec = frame.header.codec
                formatDescription = nil
                h264Sps = nil
                h264Pps = nil
                hevcVps = nil
                hevcSps = nil
                hevcPps = nil
                waitingForKeyframe = true
                DispatchQueue.main.async { [weak self] in
                    self?.displayLayer.flush()
                }
            }
            if frame.header.codec == .h264 {
                decodeH264(frame)
            } else {
                decodeHevc(frame)
            }

        default:
            break
        }
    }

    // MARK: - Annex-B NAL Unit Splitter

    private func extractAnnexBNals(from data: Data) -> [Data] {
        let bytes = Array(data)
        let count = bytes.count
        guard count >= 4 else { return [] }

        var nalStarts: [(start: Int, prefixLen: Int)] = []
        var i = 0
        while i + 3 <= count {
            if bytes[i] == 0x00 && bytes[i + 1] == 0x00 {
                if bytes[i + 2] == 0x01 {
                    nalStarts.append((i, 3))
                    i += 3
                    continue
                } else if i + 3 < count && bytes[i + 2] == 0x00 && bytes[i + 3] == 0x01 {
                    nalStarts.append((i, 4))
                    i += 4
                    continue
                }
            }
            i += 1
        }

        if nalStarts.isEmpty {
            return []
        }

        var nals: [Data] = []
        nals.reserveCapacity(nalStarts.count)
        for idx in 0..<nalStarts.count {
            let bodyStart = nalStarts[idx].start + nalStarts[idx].prefixLen
            let bodyEnd = (idx + 1 < nalStarts.count) ? nalStarts[idx + 1].start : count
            if bodyEnd > bodyStart {
                nals.append(Data(bytes[bodyStart..<bodyEnd]))
            }
        }
        return nals
    }

    // MARK: - H.264 (AVC) Decode Path

    private func decodeH264(_ frame: MediaFrame) {
        let nals = extractAnnexBNals(from: frame.payload)
        guard !nals.isEmpty else { return }

        var videoNals: [Data] = []
        var paramsChanged = false
        var hasIdr = frame.header.isKeyframe

        for nal in nals {
            guard let firstByte = nal.first else { continue }
            let nalType = firstByte & 0x1F
            switch nalType {
            case 7: // SPS
                if h264Sps != nal {
                    h264Sps = nal
                    paramsChanged = true
                }
            case 8: // PPS
                if h264Pps != nal {
                    h264Pps = nal
                    paramsChanged = true
                }
            case 5: // IDR slice
                hasIdr = true
                videoNals.append(nal)
            case 1, 2, 3, 4: // Non-IDR VCL slice
                videoNals.append(nal)
            default:
                break
            }
        }

        if (paramsChanged || formatDescription == nil), let sps = h264Sps, let pps = h264Pps {
            formatDescription = createH264FormatDescription(sps: sps, pps: pps)
        }

        guard let fmt = formatDescription, !videoNals.isEmpty else {
            requestKeyframeIfNeeded()
            return
        }
        if waitingForKeyframe && !hasIdr {
            requestKeyframeIfNeeded()
            return
        }
        waitingForKeyframe = false

        enqueueLengthPrefixedNals(videoNals, formatDescription: fmt, timestampMs: frame.header.timestampMs)
    }

    private func createH264FormatDescription(sps: Data, pps: Data) -> CMVideoFormatDescription? {
        var formatDesc: CMVideoFormatDescription?
        sps.withUnsafeBytes { spsRaw in
            pps.withUnsafeBytes { ppsRaw in
                guard let spsPtr = spsRaw.bindMemory(to: UInt8.self).baseAddress,
                      let ppsPtr = ppsRaw.bindMemory(to: UInt8.self).baseAddress else { return }
                let pointers: [UnsafePointer<UInt8>] = [spsPtr, ppsPtr]
                let sizes: [Int] = [sps.count, pps.count]
                let status = pointers.withUnsafeBufferPointer { ptrBuf in
                    sizes.withUnsafeBufferPointer { sizeBuf in
                        CMVideoFormatDescriptionCreateFromH264ParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 2,
                            parameterSetPointers: ptrBuf.baseAddress!,
                            parameterSetSizes: sizeBuf.baseAddress!,
                            nalUnitHeaderLength: 4,
                            formatDescriptionOut: &formatDesc
                        )
                    }
                }
                if status != noErr {
                    formatDesc = nil
                }
            }
        }
        return formatDesc
    }

    // MARK: - H.265 (HEVC) Decode Path

    private func decodeHevc(_ frame: MediaFrame) {
        let nals = extractAnnexBNals(from: frame.payload)
        guard !nals.isEmpty else { return }

        var videoNals: [Data] = []
        var paramsChanged = false
        var hasIdr = frame.header.isKeyframe

        for nal in nals {
            guard let firstByte = nal.first else { continue }
            let nalType = (firstByte >> 1) & 0x3F
            switch nalType {
            case 32: // VPS
                if hevcVps != nal {
                    hevcVps = nal
                    paramsChanged = true
                }
            case 33: // SPS
                if hevcSps != nal {
                    hevcSps = nal
                    paramsChanged = true
                }
            case 34: // PPS
                if hevcPps != nal {
                    hevcPps = nal
                    paramsChanged = true
                }
            case 19, 20, 21: // IDR_W_RADL, IDR_N_LP, CRA_NUT
                hasIdr = true
                videoNals.append(nal)
            case 0...9: // Trailing / leading VCL slices
                videoNals.append(nal)
            default:
                break
            }
        }

        if (paramsChanged || formatDescription == nil),
           let vps = hevcVps, let sps = hevcSps, let pps = hevcPps {
            formatDescription = createHevcFormatDescription(vps: vps, sps: sps, pps: pps)
        }

        guard let fmt = formatDescription, !videoNals.isEmpty else {
            requestKeyframeIfNeeded()
            return
        }
        if waitingForKeyframe && !hasIdr {
            requestKeyframeIfNeeded()
            return
        }
        waitingForKeyframe = false

        enqueueLengthPrefixedNals(videoNals, formatDescription: fmt, timestampMs: frame.header.timestampMs)
    }

    private func createHevcFormatDescription(vps: Data, sps: Data, pps: Data) -> CMVideoFormatDescription? {
        var formatDesc: CMVideoFormatDescription?
        vps.withUnsafeBytes { vpsRaw in
            sps.withUnsafeBytes { spsRaw in
                pps.withUnsafeBytes { ppsRaw in
                    guard let vpsPtr = vpsRaw.bindMemory(to: UInt8.self).baseAddress,
                          let spsPtr = spsRaw.bindMemory(to: UInt8.self).baseAddress,
                          let ppsPtr = ppsRaw.bindMemory(to: UInt8.self).baseAddress else { return }
                    let pointers: [UnsafePointer<UInt8>] = [vpsPtr, spsPtr, ppsPtr]
                    let sizes: [Int] = [vps.count, sps.count, pps.count]
                    let status = pointers.withUnsafeBufferPointer { ptrBuf in
                        sizes.withUnsafeBufferPointer { sizeBuf in
                            CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                                allocator: kCFAllocatorDefault,
                                parameterSetCount: 3,
                                parameterSetPointers: ptrBuf.baseAddress!,
                                parameterSetSizes: sizeBuf.baseAddress!,
                                nalUnitHeaderLength: 4,
                                extensions: nil,
                                formatDescriptionOut: &formatDesc
                            )
                        }
                    }
                    if status != noErr {
                        formatDesc = nil
                    }
                }
            }
        }
        return formatDesc
    }

    // MARK: - AVCC/HVCC CMSampleBuffer Construction & Immediate Display

    private func enqueueLengthPrefixedNals(
        _ nals: [Data],
        formatDescription: CMVideoFormatDescription,
        timestampMs: UInt64
    ) {
        let totalLength = nals.reduce(0) { $0 + 4 + $1.count }
        var avccBuffer = Data(capacity: totalLength)
        for nal in nals {
            var bigLen = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &bigLen) { avccBuffer.append(contentsOf: $0) }
            avccBuffer.append(nal)
        }

        var blockBuffer: CMBlockBuffer?
        let createStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalLength,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalLength,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        guard createStatus == kCMBlockBufferNoErr, let block = blockBuffer else { return }

        let copyStatus = avccBuffer.withUnsafeBytes { rawBuf -> OSStatus in
            guard let base = rawBuf.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: block,
                offsetIntoDestination: 0,
                dataLength: totalLength
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return }

        var sampleSize = totalLength
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: Int64(timestampMs), timescale: 1000),
            decodeTimeStamp: .invalid
        )

        var sampleBuffer: CMSampleBuffer?
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: block,
            formatDescription: formatDescription,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sbStatus == noErr, let buffer = sampleBuffer else { return }

        // Force zero-buffering immediate presentation
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(buffer, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
        }

        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if self.displayLayer.status == .failed {
                self.displayLayer.flush()
                self.decodeQueue.async {
                    self.waitingForKeyframe = true
                    self.requestKeyframeIfNeeded()
                }
                return
            }
            if self.displayLayer.isReadyForMoreMediaData {
                self.displayLayer.enqueue(buffer)
            }
        }
    }

    private func requestKeyframeIfNeeded() {
        let now = CFAbsoluteTimeGetCurrent()
        if now - lastKeyframeRequestTime >= 0.5 {
            lastKeyframeRequestTime = now
            onRequestKeyframe?()
        }
    }
}
