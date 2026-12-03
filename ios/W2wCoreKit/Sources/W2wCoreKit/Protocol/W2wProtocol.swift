import Foundation

// MARK: - Protocol Errors

public enum W2wProtoError: Error, Equatable, LocalizedError, Sendable {
    case bufferTooShort(needed: Int, actual: Int)
    case invalidMagic(String)
    case unknownCodec(UInt8)
    case unknownAudioCodec(UInt8)
    case payloadTooLarge(limit: Int)
    case payloadLengthMismatch(declared: Int, actual: Int)
    case unsupportedVersion(UInt8)
    case invalidSignalPrefix(expected: String)
    case invalidField(String)
    case compressionFailed(String)
    case cryptoError(String)
    case jsonError(String)

    public var errorDescription: String? {
        switch self {
        case let .bufferTooShort(needed, actual):
            return "Buffer too short: needed \(needed) bytes, got \(actual)"
        case let .invalidMagic(desc):
            return "Invalid magic header: \(desc)"
        case let .unknownCodec(code):
            return "Unknown video codec identifier: \(code)"
        case let .unknownAudioCodec(code):
            return "Unknown audio codec identifier: \(code)"
        case let .payloadTooLarge(limit):
            return "Payload exceeds maximum limit of \(limit) bytes"
        case let .payloadLengthMismatch(declared, actual):
            return "Payload length mismatch: declared \(declared), actual \(actual)"
        case let .unsupportedVersion(version):
            return "Unsupported protocol version: \(version)"
        case let .invalidSignalPrefix(expected):
            return "Invalid offline signal prefix: expected '\(expected)'"
        case let .invalidField(message):
            return "Invalid protocol field: \(message)"
        case let .compressionFailed(message):
            return "Compression/decompression failed: \(message)"
        case let .cryptoError(message):
            return "Cryptographic error: \(message)"
        case let .jsonError(message):
            return "JSON codec error: \(message)"
        }
    }
}

// MARK: - Wire Constants & Capability Bitmasks

public enum W2wProtocol {
    public static let protocolVersion: UInt8 = 1
    public static let lanDiscoveryPort: UInt16 = 47820
    public static let lanMulticastAddrV4: String = "239.255.47.82"
    public static let defaultSignalPort: UInt16 = 47821
    public static let offlineSignalPrefix: String = "w2w1:"

    public static let mediaFrameMagic: [UInt8] = [0x57, 0x32]      // "W2"
    public static let mediaChunkMagic: [UInt8] = [0x57, 0x43]      // "WC"
    public static let controlStreamMagic: [UInt8] = [0x57, 0x4B]   // "WK"
    public static let audioFrameMagic: [UInt8] = [0x57, 0x41]      // "WA"
    public static let udpMediaMagic: [UInt8] = [0x57, 0x32, 0x55]  // "W2U"
    public static let udpInputMagic: [UInt8] = [0x57, 0x32, 0x49]  // "W2I"

    public static let mediaFrameHeaderLen: Int = 24
    public static let mediaChunkHeaderLen: Int = 12
    public static let controlStreamHeaderLen: Int = 6
    public static let audioFrameHeaderLen: Int = 20

    public static let maxMediaFramePayload: Int = 32 * 1024 * 1024
    public static let maxAudioFramePayload: Int = 65_536
    public static let maxControlPayload: Int = 256 * 1024
    public static let maxInflatedSignalBytes: Int = 256 * 1024

    // Frame header flags (aligned with crates/w2w-proto/src/media.rs)
    public static let frameFlagKeyframe: UInt8 = 0x01
    public static let frameFlagRotationShift: UInt8 = 1
    public static let frameFlagRotationMask: UInt8 = 0x06
    public static let frameFlagGamingMode: UInt8 = 0x08

    // Capability bitmask (bit 0..10, aligned with crates/w2w-proto/src/control.rs)
    public static let capKeyframeRequest: UInt32 = 1 << 0
    public static let capDisplayInfo: UInt32 = 1 << 1
    public static let capLowLatency: UInt32 = 1 << 2
    public static let capUdpMedia: UInt32 = 1 << 3
    public static let capBinaryInput: UInt32 = 1 << 4
    public static let capFec: UInt32 = 1 << 5
    public static let capGaming240Hz: UInt32 = 1 << 6
    public static let capCodecHevc: UInt32 = 1 << 7
    public static let capIntraRefresh: UInt32 = 1 << 8
    public static let capHdr10: UInt32 = 1 << 9
    public static let capAudio: UInt32 = 1 << 10

    public static let localCapabilities: UInt32 =
        capKeyframeRequest
        | capDisplayInfo
        | capLowLatency
        | capUdpMedia
        | capBinaryInput
        | capFec
        | capGaming240Hz
        | capCodecHevc
        | capIntraRefresh
        | capHdr10
        | capAudio

    // Keyboard modifiers (aligned with crates/w2w-proto/src/control.rs)
    public static let modShift: UInt8 = 0x01
    public static let modCtrl: UInt8 = 0x02
    public static let modAlt: UInt8 = 0x04
    public static let modMeta: UInt8 = 0x08

    // Mouse buttons (aligned with crates/w2w-proto/src/control.rs)
    public static let buttonLeft: UInt8 = 0
    public static let buttonRight: UInt8 = 1
    public static let buttonMiddle: UInt8 = 2

    public static func rotationDeg(fromFlags flags: UInt8) -> UInt16 {
        switch (flags & frameFlagRotationMask) >> frameFlagRotationShift {
        case 1: return 90
        case 2: return 180
        case 3: return 270
        default: return 0
        }
    }

    public static func flagsWithRotation(
        baseFlags: UInt8 = 0,
        rotationDeg: UInt16
    ) -> UInt8 {
        let quadrant = (((Int(rotationDeg) % 360) + 45) / 90) % 4
        let rotBits = UInt8(quadrant & 0x03) << frameFlagRotationShift
        return (baseFlags & ~frameFlagRotationMask) | rotBits
    }

    public static func makeFlags(
        keyframe: Bool,
        rotationDeg: UInt16 = 0,
        gamingMode: Bool = false
    ) -> UInt8 {
        var base: UInt8 = 0
        if keyframe { base |= frameFlagKeyframe }
        if gamingMode { base |= frameFlagGamingMode }
        return flagsWithRotation(baseFlags: base, rotationDeg: rotationDeg)
    }

    public static func randomHex(byteCount: Int) -> String {
        var bytes = [UInt8](repeating: 0, count: max(1, byteCount))
        for i in bytes.indices {
            bytes[i] = UInt8.random(in: 0...255)
        }
        return bytes.map { String(format: "%02x", $0) }.joined()
    }

    public static func randomSas4() -> String {
        String(format: "%04u", UInt32.random(in: 0..<10_000))
    }
}

// MARK: - Platform, Codecs & Shared Enums

public enum Platform: String, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case windows
    case linux
    case macos
    case android
    case ios

    public static var current: Platform {
        #if os(iOS)
        return .ios
        #elseif os(macOS)
        return .macos
        #else
        return .linux
        #endif
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        let raw = try container.decode(String.self).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        switch raw {
        case "windows": self = .windows
        case "linux": self = .linux
        case "macos", "darwin": self = .macos
        case "android": self = .android
        case "ios", "ipados": self = .ios
        default:
            throw DecodingError.dataCorruptedError(
                in: container,
                debugDescription: "Unknown platform: '\(raw)'"
            )
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(rawValue)
    }
}

public enum VideoCodec: UInt8, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case h264 = 1
    case jpeg = 2
    case rgba = 3
    case hevc = 4
    case av1 = 5

    public var wireName: String {
        switch self {
        case .h264: return "H264"
        case .jpeg: return "Jpeg"
        case .rgba: return "Rgba"
        case .hevc: return "Hevc"
        case .av1: return "Av1"
        }
    }

    public static func fromWireByte(_ value: UInt8) throws -> VideoCodec {
        guard let codec = VideoCodec(rawValue: value) else {
            throw W2wProtoError.unknownCodec(value)
        }
        return codec
    }

    public static func fromWireName(_ raw: String) -> VideoCodec? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "h264", "avc": return .h264
        case "jpeg", "jpg": return .jpeg
        case "rgba": return .rgba
        case "hevc", "h265": return .hevc
        case "av1": return .av1
        default: return nil
        }
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let str = try? container.decode(String.self), let parsed = VideoCodec.fromWireName(str) {
            self = parsed
            return
        }
        if let num = try? container.decode(UInt8.self), let parsed = VideoCodec(rawValue: num) {
            self = parsed
            return
        }
        throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid VideoCodec")
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(wireName)
    }
}

public enum AudioCodec: UInt8, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case pcm16 = 1
    case adpcm = 2
    case opus = 3

    public var wireName: String {
        switch self {
        case .pcm16: return "Pcm16"
        case .adpcm: return "Adpcm"
        case .opus: return "Opus"
        }
    }

    public static func fromWireByte(_ value: UInt8) throws -> AudioCodec {
        guard let codec = AudioCodec(rawValue: value) else {
            throw W2wProtoError.unknownAudioCodec(value)
        }
        return codec
    }

    public static func fromWireName(_ raw: String) -> AudioCodec? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "pcm16", "pcm": return .pcm16
        case "adpcm", "ima_adpcm", "ima-adpcm": return .adpcm
        case "opus": return .opus
        default: return nil
        }
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if let str = try? container.decode(String.self), let parsed = AudioCodec.fromWireName(str) {
            self = parsed
            return
        }
        if let num = try? container.decode(UInt8.self), let parsed = AudioCodec(rawValue: num) {
            self = parsed
            return
        }
        throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid AudioCodec")
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(wireName)
    }
}

public enum PointerAction: String, Codable, Equatable, Hashable, Sendable {
    case move
    case down
    case up
    case scroll
}

public enum AndroidNavButton: String, Codable, Equatable, Hashable, Sendable {
    case back
    case home
    case recents
    case powerDialog = "power_dialog"
    case notifications
}

public enum DiagnosticSeverity: String, Codable, Equatable, Hashable, Sendable {
    case info
    case warning
    case error
}

public struct DiagnosticTriplet: Codable, Equatable, Sendable {
    public let localNet: String
    public let remoteNet: String
    public let failureReason: String
    public let suggestedAction: String
    public let severity: DiagnosticSeverity

    enum CodingKeys: String, CodingKey {
        case localNet = "local_net"
        case remoteNet = "remote_net"
        case failureReason = "failure_reason"
        case suggestedAction = "suggested_action"
        case severity
    }

    public init(
        localNet: String,
        remoteNet: String,
        failureReason: String,
        suggestedAction: String,
        severity: DiagnosticSeverity = .error
    ) {
        self.localNet = localNet
        self.remoteNet = remoteNet
        self.failureReason = failureReason
        self.suggestedAction = suggestedAction
        self.severity = severity
    }
}

public enum ChannelKind: String, Codable, Equatable, Hashable, Sendable, Comparable {
    case overlay = "OVERLAY"
    case lan = "LAN"
    case ipv6 = "IPv6"
    case cellular = "CELLULAR"

    private var sortOrder: Int {
        switch self {
        case .overlay: return 0
        case .lan: return 1
        case .ipv6: return 2
        case .cellular: return 3
        }
    }

    public static func < (lhs: ChannelKind, rhs: ChannelKind) -> Bool {
        lhs.sortOrder < rhs.sortOrder
    }
}

// MARK: - ControlMessage (100% aligned with crates/w2w-proto/src/control.rs)

public enum ControlMessage: Equatable, Sendable {
    case authRequest(controllerName: String, controllerPlatform: Platform, sasCode: String, caps: UInt32 = 0)
    case authDecision(accepted: Bool, reason: String? = nil, caps: UInt32 = 0)
    case pointerEvent(action: PointerAction, xNorm: Float, yNorm: Float, button: UInt8 = W2wProtocol.buttonLeft, deltaY: Float = 0)
    case keyEvent(keyCode: UInt32, pressed: Bool, modifiers: UInt8 = 0)
    case androidNavAction(action: AndroidNavButton)
    case ping(seq: UInt64, sentMs: UInt64)
    case pong(seq: UInt64, echoedMs: UInt64)
    case disconnect(reason: String)
    case frameAck(seq: UInt32, receivedMs: UInt64)
    case requestKeyframe
    case displayInfo(
        width: UInt16,
        height: UInt16,
        rotationDeg: UInt16,
        contentLeft: Float = 0,
        contentTop: Float = 0,
        contentRight: Float = 1,
        contentBottom: Float = 1
    )
    case displayCapabilities(
        maxWidth: UInt16,
        maxHeight: UInt16,
        maxRefreshHz: UInt16,
        supportsHevc: Bool,
        supportsHdr10: Bool
    )
    case gamingChannelOffer(
        udpPort: UInt16,
        pubkeySec1B64: String,
        preferredCodec: VideoCodec,
        targetFps: UInt16,
        targetBitrateKbps: UInt32,
        gamingMode: Bool
    )
    case gamingChannelAccept(
        udpPort: UInt16,
        pubkeySec1B64: String,
        selectedCodec: VideoCodec,
        acceptedFps: UInt16,
        accepted: Bool
    )
    case gamingModeConfig(
        enabled: Bool,
        targetFps: UInt16,
        targetBitrateKbps: UInt32,
        preferredCodec: VideoCodec
    )
    case audioConfig(
        enabled: Bool,
        sampleRateHz: UInt16 = 48_000,
        channels: UInt8 = 2,
        codec: AudioCodec = .adpcm,
        frameDurationMs: UInt16 = 10
    )

    public var isInputInjection: Bool {
        switch self {
        case .pointerEvent, .keyEvent, .androidNavAction:
            return true
        default:
            return false
        }
    }

    public func validate() throws {
        switch self {
        case let .pointerEvent(_, xNorm, yNorm, _, deltaY):
            guard xNorm.isFinite, (0.0...1.0).contains(xNorm) else {
                throw W2wProtoError.invalidField("x_norm out of 0.0..=1.0 range: \(xNorm)")
            }
            guard yNorm.isFinite, (0.0...1.0).contains(yNorm) else {
                throw W2wProtoError.invalidField("y_norm out of 0.0..=1.0 range: \(yNorm)")
            }
            guard deltaY.isFinite else {
                throw W2wProtoError.invalidField("delta_y must be finite: \(deltaY)")
            }

        case let .authRequest(controllerName, _, sasCode, _):
            guard !controllerName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw W2wProtoError.invalidField("controller_name must not be empty")
            }
            guard sasCode.count == 4, sasCode.utf8.allSatisfy({ $0 >= 0x30 && $0 <= 0x39 }) else {
                throw W2wProtoError.invalidField("sas_code must be exactly 4 ASCII digits, got '\(sasCode)'")
            }

        case let .displayInfo(_, _, _, contentLeft, contentTop, contentRight, contentBottom):
            let bounds: [(String, Float)] = [
                ("content_left", contentLeft),
                ("content_top", contentTop),
                ("content_right", contentRight),
                ("content_bottom", contentBottom),
            ]
            for (name, val) in bounds {
                guard val.isFinite, (0.0...1.0).contains(val) else {
                    throw W2wProtoError.invalidField("\(name) out of 0.0..=1.0 range: \(val)")
                }
            }
            guard contentLeft <= contentRight else {
                throw W2wProtoError.invalidField("content_left (\(contentLeft)) > content_right (\(contentRight))")
            }
            guard contentTop <= contentBottom else {
                throw W2wProtoError.invalidField("content_top (\(contentTop)) > content_bottom (\(contentBottom))")
            }

        case let .displayCapabilities(maxWidth, maxHeight, maxRefreshHz, _, _):
            guard maxWidth > 0, maxHeight > 0 else {
                throw W2wProtoError.invalidField("display capabilities dimensions must be non-zero")
            }
            guard maxRefreshHz > 0 else {
                throw W2wProtoError.invalidField("max_refresh_hz must be non-zero")
            }

        case let .gamingChannelOffer(udpPort, pubkeySec1B64, _, targetFps, targetBitrateKbps, _):
            guard udpPort > 0 else {
                throw W2wProtoError.invalidField("gaming_channel_offer udp_port must be non-zero")
            }
            guard !pubkeySec1B64.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw W2wProtoError.invalidField("gaming_channel_offer pubkey_sec1_b64 must not be empty")
            }
            guard targetFps > 0 else {
                throw W2wProtoError.invalidField("gaming_channel_offer target_fps must be non-zero")
            }
            guard targetBitrateKbps > 0 else {
                throw W2wProtoError.invalidField("gaming_channel_offer target_bitrate_kbps must be non-zero")
            }

        case let .gamingChannelAccept(udpPort, pubkeySec1B64, _, acceptedFps, accepted):
            if accepted {
                guard udpPort > 0 else {
                    throw W2wProtoError.invalidField("accepted gaming_channel_accept udp_port must be non-zero")
                }
                guard !pubkeySec1B64.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                    throw W2wProtoError.invalidField("accepted gaming_channel_accept pubkey_sec1_b64 must not be empty")
                }
                guard acceptedFps > 0 else {
                    throw W2wProtoError.invalidField("accepted gaming_channel_accept accepted_fps must be non-zero")
                }
            }

        case let .gamingModeConfig(enabled, targetFps, targetBitrateKbps, _):
            if enabled {
                guard targetFps > 0 else {
                    throw W2wProtoError.invalidField("enabled gaming_mode_config target_fps must be non-zero")
                }
                guard targetBitrateKbps > 0 else {
                    throw W2wProtoError.invalidField("enabled gaming_mode_config target_bitrate_kbps must be non-zero")
                }
            }

        case let .audioConfig(enabled, sampleRateHz, channels, _, frameDurationMs):
            if enabled {
                guard sampleRateHz > 0 else {
                    throw W2wProtoError.invalidField("enabled audio_config sample_rate_hz must be non-zero")
                }
                guard channels == 1 || channels == 2 else {
                    throw W2wProtoError.invalidField("enabled audio_config channels must be 1 or 2, got \(channels)")
                }
                guard frameDurationMs >= 1 && frameDurationMs <= 100 else {
                    throw W2wProtoError.invalidField("enabled audio_config frame_duration_ms must be 1..=100, got \(frameDurationMs)")
                }
            }

        default:
            break
        }
    }

    public func toJsonData() throws -> Data {
        try validate()
        do {
            return try JSONEncoder().encode(self)
        } catch {
            throw W2wProtoError.jsonError(error.localizedDescription)
        }
    }

    public func toJsonString() throws -> String {
        let data = try toJsonData()
        guard let str = String(data: data, encoding: .utf8) else {
            throw W2wProtoError.jsonError("Failed to encode UTF-8 JSON string")
        }
        return str
    }

    public static func fromJsonData(_ data: Data) throws -> ControlMessage {
        guard let msg = try fromJsonTolerant(data) else {
            throw W2wProtoError.invalidField("Unknown control message type")
        }
        return msg
    }

    /// Equivalent to Rust `ControlMessage::from_json_tolerant`:
    /// - Returns `.some(msg)` for any known, valid message.
    /// - Returns `nil` when `"type"` is an unrecognized future string tag.
    /// - Throws on malformed JSON, missing string `"type"`, or field validation error.
    public static func fromJsonTolerant(_ data: Data) throws -> ControlMessage? {
        let rawObj: Any
        do {
            rawObj = try JSONSerialization.jsonObject(with: data, options: [])
        } catch {
            throw W2wProtoError.jsonError(error.localizedDescription)
        }
        guard let dict = rawObj as? [String: Any],
              let msgType = dict["type"] as? String else {
            throw W2wProtoError.invalidField("control message missing string 'type' field")
        }
        guard knownTypes.contains(msgType) else {
            return nil
        }
        let msg: ControlMessage
        do {
            msg = try JSONDecoder().decode(ControlMessage.self, from: data)
        } catch let protoErr as W2wProtoError {
            throw protoErr
        } catch {
            throw W2wProtoError.jsonError(error.localizedDescription)
        }
        try msg.validate()
        return msg
    }

    private static let knownTypes: Set<String> = [
        "auth_request",
        "auth_decision",
        "pointer_event",
        "key_event",
        "android_nav_action",
        "ping",
        "pong",
        "disconnect",
        "frame_ack",
        "request_keyframe",
        "display_info",
        "display_capabilities",
        "gaming_channel_offer",
        "gaming_channel_accept",
        "gaming_mode_config",
        "audio_config",
    ]
}

extension ControlMessage: Codable {
    private enum CodingKeys: String, CodingKey {
        case type
        case controllerName = "controller_name"
        case controllerPlatform = "controller_platform"
        case sasCode = "sas_code"
        case caps
        case accepted
        case reason
        case action
        case xNorm = "x_norm"
        case yNorm = "y_norm"
        case button
        case deltaY = "delta_y"
        case keyCode = "key_code"
        case pressed
        case modifiers
        case seq
        case sentMs = "sent_ms"
        case echoedMs = "echoed_ms"
        case receivedMs = "received_ms"
        case width
        case height
        case rotationDeg = "rotation_deg"
        case contentLeft = "content_left"
        case contentTop = "content_top"
        case contentRight = "content_right"
        case contentBottom = "content_bottom"
        case maxWidth = "max_width"
        case maxHeight = "max_height"
        case maxRefreshHz = "max_refresh_hz"
        case supportsHevc = "supports_hevc"
        case supportsHdr10 = "supports_hdr10"
        case udpPort = "udp_port"
        case pubkeySec1B64 = "pubkey_sec1_b64"
        case preferredCodec = "preferred_codec"
        case selectedCodec = "selected_codec"
        case targetFps = "target_fps"
        case acceptedFps = "accepted_fps"
        case targetBitrateKbps = "target_bitrate_kbps"
        case gamingMode = "gaming_mode"
        case enabled
        case sampleRateHz = "sample_rate_hz"
        case channels
        case codec
        case frameDurationMs = "frame_duration_ms"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "auth_request":
            self = .authRequest(
                controllerName: try c.decode(String.self, forKey: .controllerName),
                controllerPlatform: try c.decode(Platform.self, forKey: .controllerPlatform),
                sasCode: try c.decode(String.self, forKey: .sasCode),
                caps: try c.decodeIfPresent(UInt32.self, forKey: .caps) ?? 0
            )
        case "auth_decision":
            self = .authDecision(
                accepted: try c.decode(Bool.self, forKey: .accepted),
                reason: try c.decodeIfPresent(String.self, forKey: .reason),
                caps: try c.decodeIfPresent(UInt32.self, forKey: .caps) ?? 0
            )
        case "pointer_event":
            self = .pointerEvent(
                action: try c.decode(PointerAction.self, forKey: .action),
                xNorm: try c.decode(Float.self, forKey: .xNorm),
                yNorm: try c.decode(Float.self, forKey: .yNorm),
                button: try c.decode(UInt8.self, forKey: .button),
                deltaY: try c.decode(Float.self, forKey: .deltaY)
            )
        case "key_event":
            self = .keyEvent(
                keyCode: try c.decode(UInt32.self, forKey: .keyCode),
                pressed: try c.decode(Bool.self, forKey: .pressed),
                modifiers: try c.decode(UInt8.self, forKey: .modifiers)
            )
        case "android_nav_action":
            self = .androidNavAction(
                action: try c.decode(AndroidNavButton.self, forKey: .action)
            )
        case "ping":
            self = .ping(
                seq: try c.decode(UInt64.self, forKey: .seq),
                sentMs: try c.decode(UInt64.self, forKey: .sentMs)
            )
        case "pong":
            let seq = try c.decode(UInt64.self, forKey: .seq)
            let echoed = try c.decodeIfPresent(UInt64.self, forKey: .echoedMs)
                ?? (try c.decode(UInt64.self, forKey: .sentMs))
            self = .pong(seq: seq, echoedMs: echoed)
        case "disconnect":
            self = .disconnect(reason: try c.decode(String.self, forKey: .reason))
        case "frame_ack":
            self = .frameAck(
                seq: try c.decode(UInt32.self, forKey: .seq),
                receivedMs: try c.decode(UInt64.self, forKey: .receivedMs)
            )
        case "request_keyframe":
            self = .requestKeyframe
        case "display_info":
            self = .displayInfo(
                width: try c.decode(UInt16.self, forKey: .width),
                height: try c.decode(UInt16.self, forKey: .height),
                rotationDeg: try c.decode(UInt16.self, forKey: .rotationDeg),
                contentLeft: try c.decodeIfPresent(Float.self, forKey: .contentLeft) ?? 0.0,
                contentTop: try c.decodeIfPresent(Float.self, forKey: .contentTop) ?? 0.0,
                contentRight: try c.decodeIfPresent(Float.self, forKey: .contentRight) ?? 1.0,
                contentBottom: try c.decodeIfPresent(Float.self, forKey: .contentBottom) ?? 1.0
            )
        case "display_capabilities":
            self = .displayCapabilities(
                maxWidth: try c.decode(UInt16.self, forKey: .maxWidth),
                maxHeight: try c.decode(UInt16.self, forKey: .maxHeight),
                maxRefreshHz: try c.decode(UInt16.self, forKey: .maxRefreshHz),
                supportsHevc: try c.decode(Bool.self, forKey: .supportsHevc),
                supportsHdr10: try c.decode(Bool.self, forKey: .supportsHdr10)
            )
        case "gaming_channel_offer":
            self = .gamingChannelOffer(
                udpPort: try c.decode(UInt16.self, forKey: .udpPort),
                pubkeySec1B64: try c.decode(String.self, forKey: .pubkeySec1B64),
                preferredCodec: try c.decode(VideoCodec.self, forKey: .preferredCodec),
                targetFps: try c.decode(UInt16.self, forKey: .targetFps),
                targetBitrateKbps: try c.decode(UInt32.self, forKey: .targetBitrateKbps),
                gamingMode: try c.decode(Bool.self, forKey: .gamingMode)
            )
        case "gaming_channel_accept":
            self = .gamingChannelAccept(
                udpPort: try c.decode(UInt16.self, forKey: .udpPort),
                pubkeySec1B64: try c.decode(String.self, forKey: .pubkeySec1B64),
                selectedCodec: try c.decode(VideoCodec.self, forKey: .selectedCodec),
                acceptedFps: try c.decode(UInt16.self, forKey: .acceptedFps),
                accepted: try c.decode(Bool.self, forKey: .accepted)
            )
        case "gaming_mode_config":
            self = .gamingModeConfig(
                enabled: try c.decode(Bool.self, forKey: .enabled),
                targetFps: try c.decode(UInt16.self, forKey: .targetFps),
                targetBitrateKbps: try c.decode(UInt32.self, forKey: .targetBitrateKbps),
                preferredCodec: try c.decode(VideoCodec.self, forKey: .preferredCodec)
            )
        case "audio_config":
            self = .audioConfig(
                enabled: try c.decode(Bool.self, forKey: .enabled),
                sampleRateHz: try c.decode(UInt16.self, forKey: .sampleRateHz),
                channels: try c.decode(UInt8.self, forKey: .channels),
                codec: try c.decode(AudioCodec.self, forKey: .codec),
                frameDurationMs: try c.decode(UInt16.self, forKey: .frameDurationMs)
            )
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .type,
                in: c,
                debugDescription: "Unknown ControlMessage type: '\(type)'"
            )
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .authRequest(controllerName, controllerPlatform, sasCode, caps):
            try c.encode("auth_request", forKey: .type)
            try c.encode(controllerName, forKey: .controllerName)
            try c.encode(controllerPlatform, forKey: .controllerPlatform)
            try c.encode(sasCode, forKey: .sasCode)
            try c.encode(caps, forKey: .caps)
        case let .authDecision(accepted, reason, caps):
            try c.encode("auth_decision", forKey: .type)
            try c.encode(accepted, forKey: .accepted)
            try c.encodeIfPresent(reason, forKey: .reason)
            try c.encode(caps, forKey: .caps)
        case let .pointerEvent(action, xNorm, yNorm, button, deltaY):
            try c.encode("pointer_event", forKey: .type)
            try c.encode(action, forKey: .action)
            try c.encode(xNorm, forKey: .xNorm)
            try c.encode(yNorm, forKey: .yNorm)
            try c.encode(button, forKey: .button)
            try c.encode(deltaY, forKey: .deltaY)
        case let .keyEvent(keyCode, pressed, modifiers):
            try c.encode("key_event", forKey: .type)
            try c.encode(keyCode, forKey: .keyCode)
            try c.encode(pressed, forKey: .pressed)
            try c.encode(modifiers, forKey: .modifiers)
        case let .androidNavAction(action):
            try c.encode("android_nav_action", forKey: .type)
            try c.encode(action, forKey: .action)
        case let .ping(seq, sentMs):
            try c.encode("ping", forKey: .type)
            try c.encode(seq, forKey: .seq)
            try c.encode(sentMs, forKey: .sentMs)
        case let .pong(seq, echoedMs):
            try c.encode("pong", forKey: .type)
            try c.encode(seq, forKey: .seq)
            try c.encode(echoedMs, forKey: .echoedMs)
        case let .disconnect(reason):
            try c.encode("disconnect", forKey: .type)
            try c.encode(reason, forKey: .reason)
        case let .frameAck(seq, receivedMs):
            try c.encode("frame_ack", forKey: .type)
            try c.encode(seq, forKey: .seq)
            try c.encode(receivedMs, forKey: .receivedMs)
        case .requestKeyframe:
            try c.encode("request_keyframe", forKey: .type)
        case let .displayInfo(width, height, rotationDeg, contentLeft, contentTop, contentRight, contentBottom):
            try c.encode("display_info", forKey: .type)
            try c.encode(width, forKey: .width)
            try c.encode(height, forKey: .height)
            try c.encode(rotationDeg, forKey: .rotationDeg)
            try c.encode(contentLeft, forKey: .contentLeft)
            try c.encode(contentTop, forKey: .contentTop)
            try c.encode(contentRight, forKey: .contentRight)
            try c.encode(contentBottom, forKey: .contentBottom)
        case let .displayCapabilities(maxWidth, maxHeight, maxRefreshHz, supportsHevc, supportsHdr10):
            try c.encode("display_capabilities", forKey: .type)
            try c.encode(maxWidth, forKey: .maxWidth)
            try c.encode(maxHeight, forKey: .maxHeight)
            try c.encode(maxRefreshHz, forKey: .maxRefreshHz)
            try c.encode(supportsHevc, forKey: .supportsHevc)
            try c.encode(supportsHdr10, forKey: .supportsHdr10)
        case let .gamingChannelOffer(udpPort, pubkeySec1B64, preferredCodec, targetFps, targetBitrateKbps, gamingMode):
            try c.encode("gaming_channel_offer", forKey: .type)
            try c.encode(udpPort, forKey: .udpPort)
            try c.encode(pubkeySec1B64, forKey: .pubkeySec1B64)
            try c.encode(preferredCodec, forKey: .preferredCodec)
            try c.encode(targetFps, forKey: .targetFps)
            try c.encode(targetBitrateKbps, forKey: .targetBitrateKbps)
            try c.encode(gamingMode, forKey: .gamingMode)
        case let .gamingChannelAccept(udpPort, pubkeySec1B64, selectedCodec, acceptedFps, accepted):
            try c.encode("gaming_channel_accept", forKey: .type)
            try c.encode(udpPort, forKey: .udpPort)
            try c.encode(pubkeySec1B64, forKey: .pubkeySec1B64)
            try c.encode(selectedCodec, forKey: .selectedCodec)
            try c.encode(acceptedFps, forKey: .acceptedFps)
            try c.encode(accepted, forKey: .accepted)
        case let .gamingModeConfig(enabled, targetFps, targetBitrateKbps, preferredCodec):
            try c.encode("gaming_mode_config", forKey: .type)
            try c.encode(enabled, forKey: .enabled)
            try c.encode(targetFps, forKey: .targetFps)
            try c.encode(targetBitrateKbps, forKey: .targetBitrateKbps)
            try c.encode(preferredCodec, forKey: .preferredCodec)
        case let .audioConfig(enabled, sampleRateHz, channels, codec, frameDurationMs):
            try c.encode("audio_config", forKey: .type)
            try c.encode(enabled, forKey: .enabled)
            try c.encode(sampleRateHz, forKey: .sampleRateHz)
            try c.encode(channels, forKey: .channels)
            try c.encode(codec, forKey: .codec)
            try c.encode(frameDurationMs, forKey: .frameDurationMs)
        }
    }
}
