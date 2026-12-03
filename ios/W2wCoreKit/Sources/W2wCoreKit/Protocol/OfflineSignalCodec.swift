import Compression
import CryptoKit
import Foundation

// MARK: - LAN Discovery Beacon (UDP 47820)

public struct LanBeacon: Codable, Equatable, Sendable {
    public var v: UInt8
    public var deviceId: String
    public var deviceName: String
    public var platform: Platform
    public var signalPort: UInt16
    public var hostReady: Bool
    public var overlayIps: [String]
    public var pubkeyFp: String?

    enum CodingKeys: String, CodingKey {
        case v
        case deviceId = "device_id"
        case deviceName = "device_name"
        case platform
        case signalPort = "signal_port"
        case listenPort = "listen_port"
        case hostReady = "host_ready"
        case overlayIps = "overlay_ips"
        case pubkeyFp = "pubkey_fp"
    }

    public init(
        v: UInt8 = W2wProtocol.protocolVersion,
        deviceId: String,
        deviceName: String,
        platform: Platform = .current,
        signalPort: UInt16,
        hostReady: Bool,
        overlayIps: [String] = [],
        pubkeyFp: String? = nil
    ) {
        self.v = v
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.platform = platform
        self.signalPort = signalPort
        self.hostReady = hostReady
        self.overlayIps = overlayIps
        self.pubkeyFp = pubkeyFp
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.v = try c.decodeIfPresent(UInt8.self, forKey: .v) ?? W2wProtocol.protocolVersion
        self.deviceId = try c.decode(String.self, forKey: .deviceId)
        self.deviceName = try c.decode(String.self, forKey: .deviceName)
        self.platform = try c.decode(Platform.self, forKey: .platform)
        if let port = try c.decodeIfPresent(UInt16.self, forKey: .signalPort) {
            self.signalPort = port
        } else if let legacyPort = try c.decodeIfPresent(UInt16.self, forKey: .listenPort) {
            self.signalPort = legacyPort
        } else {
            self.signalPort = W2wProtocol.defaultSignalPort
        }
        self.hostReady = try c.decodeIfPresent(Bool.self, forKey: .hostReady) ?? false
        self.overlayIps = try c.decodeIfPresent([String].self, forKey: .overlayIps) ?? []
        self.pubkeyFp = try c.decodeIfPresent(String.self, forKey: .pubkeyFp)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(v, forKey: .v)
        try c.encode(deviceId, forKey: .deviceId)
        try c.encode(deviceName, forKey: .deviceName)
        try c.encode(platform, forKey: .platform)
        try c.encode(signalPort, forKey: .signalPort)
        try c.encode(hostReady, forKey: .hostReady)
        try c.encode(overlayIps, forKey: .overlayIps)
        if let fp = pubkeyFp, !fp.isEmpty {
            try c.encode(fp, forKey: .pubkeyFp)
        }
    }
}

// MARK: - Compact Offline Signal & SDP Candidate Parser

public enum SignalRole: String, Codable, Equatable, Hashable, Sendable {
    case offer
    case answer
}

public struct IceCandidateInfo: Codable, Equatable, Hashable, Sendable {
    public let ip: String
    public let port: UInt16
    public let kind: String
    public let transport: String

    public init(ip: String, port: UInt16, kind: String = "lan", transport: String = "tcp") {
        self.ip = ip
        self.port = port
        self.kind = kind
        self.transport = transport
    }
}

public struct SdpMin: Codable, Equatable, Sendable {
    public var iceUfrag: String
    public var icePwd: String
    public var dtlsFingerprint: String
    public var candidates: [IceCandidateInfo]

    enum CodingKeys: String, CodingKey {
        case iceUfrag = "ice_ufrag"
        case icePwd = "ice_pwd"
        case dtlsFingerprint = "dtls_fingerprint"
        case candidates
    }

    public init(
        iceUfrag: String = "",
        icePwd: String = "",
        dtlsFingerprint: String = "",
        candidates: [IceCandidateInfo] = []
    ) {
        self.iceUfrag = iceUfrag
        self.icePwd = icePwd
        self.dtlsFingerprint = dtlsFingerprint
        self.candidates = candidates
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.iceUfrag = try c.decodeIfPresent(String.self, forKey: .iceUfrag) ?? ""
        self.icePwd = try c.decodeIfPresent(String.self, forKey: .icePwd) ?? ""
        self.dtlsFingerprint = try c.decodeIfPresent(String.self, forKey: .dtlsFingerprint) ?? ""
        self.candidates = try c.decodeIfPresent([IceCandidateInfo].self, forKey: .candidates) ?? []
    }

    public static func parse(fromSdpOrJson raw: String) -> SdpMin {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("{"), let data = trimmed.data(using: .utf8),
           let parsed = try? JSONDecoder().decode(SdpMin.self, from: data) {
            return parsed
        }
        var ufrag = ""
        var pwd = ""
        var fp = ""
        var candidates: [IceCandidateInfo] = []

        for line in trimmed.split(whereSeparator: \.isNewline) {
            let l = line.trimmingCharacters(in: .whitespaces)
            if l.hasPrefix("a=ice-ufrag:") {
                ufrag = String(l.dropFirst("a=ice-ufrag:".count)).trimmingCharacters(in: .whitespaces)
            } else if l.hasPrefix("a=ice-pwd:") {
                pwd = String(l.dropFirst("a=ice-pwd:".count)).trimmingCharacters(in: .whitespaces)
            } else if l.hasPrefix("a=fingerprint:") {
                fp = String(l.dropFirst("a=fingerprint:".count)).trimmingCharacters(in: .whitespaces)
            } else if l.hasPrefix("a=candidate:") {
                let body = String(l.dropFirst("a=candidate:".count)).trimmingCharacters(in: .whitespaces)
                let parts = body.split(whereSeparator: \.isWhitespace)
                if parts.count >= 6, let port = UInt16(parts[5]), port > 0 {
                    let proto = String(parts[2]).lowercased()
                    let ip = String(parts[4])
                    let kind: String
                    if ip.hasPrefix("100.") || ip.lowercased().hasPrefix("fd7a:115c:a1e0:") {
                        kind = "overlay"
                    } else if ip.contains(":") {
                        kind = "ipv6"
                    } else {
                        kind = "lan"
                    }
                    candidates.append(IceCandidateInfo(ip: ip, port: port, kind: kind, transport: proto))
                }
            }
        }
        return SdpMin(iceUfrag: ufrag, icePwd: pwd, dtlsFingerprint: fp, candidates: candidates)
    }
}

public struct CompactSignal: Codable, Equatable, Sendable {
    public var v: UInt8
    public var role: SignalRole
    public var sessionId: String
    public var deviceName: String
    public var platform: Platform
    public var sasNonce: String
    public var sdpOrOffer: String

    enum CodingKeys: String, CodingKey {
        case v
        case role
        case sessionId = "session_id"
        case deviceName = "device_name"
        case platform
        case sasNonce = "sas_nonce"
        case sdpOrOffer = "sdp_or_offer"
    }

    public init(
        v: UInt8 = W2wProtocol.protocolVersion,
        role: SignalRole,
        sessionId: String,
        deviceName: String,
        platform: Platform = .current,
        sasNonce: String,
        sdpOrOffer: String
    ) {
        self.v = v
        self.role = role
        self.sessionId = sessionId
        self.deviceName = deviceName
        self.platform = platform
        self.sasNonce = sasNonce
        self.sdpOrOffer = sdpOrOffer
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.v = try c.decodeIfPresent(UInt8.self, forKey: .v) ?? W2wProtocol.protocolVersion
        self.role = try c.decode(SignalRole.self, forKey: .role)
        self.sessionId = try c.decode(String.self, forKey: .sessionId)
        self.deviceName = try c.decode(String.self, forKey: .deviceName)
        self.platform = try c.decode(Platform.self, forKey: .platform)
        self.sasNonce = try c.decode(String.self, forKey: .sasNonce)
        self.sdpOrOffer = try c.decode(String.self, forKey: .sdpOrOffer)
    }

    public var parsedSdpMin: SdpMin {
        SdpMin.parse(fromSdpOrJson: sdpOrOffer)
    }

    public func validate() throws {
        guard v == W2wProtocol.protocolVersion else {
            throw W2wProtoError.unsupportedVersion(v)
        }
        guard !sessionId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw W2wProtoError.invalidField("session_id must not be empty")
        }
        guard !deviceName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw W2wProtoError.invalidField("device_name must not be empty")
        }
        guard !sasNonce.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw W2wProtoError.invalidField("sas_nonce must not be empty")
        }
        guard !sdpOrOffer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            throw W2wProtoError.invalidField("sdp_or_offer must not be empty")
        }
    }
}

// MARK: - Offline Signal Codec ("w2w1:" + raw deflate + base64url) & 4-digit SAS

public enum OfflineSignalCodec {

    /// Compute a deterministic, order-independent 4-digit SAS verification code (`"0000"`...`"9999"`),
    /// matching `crates/w2w-proto::compute_sas_code` byte-for-byte:
    /// `SHA-256("w2w-sas-v1:" || min(a, b) || ":" || max(a, b))[0..4] BE u32 % 10_000`.
    public static func computeSasCode(_ nonceA: String, _ nonceB: String) -> String {
        let aBytes = Array(nonceA.utf8)
        let bBytes = Array(nonceB.utf8)
        let (first, second): ([UInt8], [UInt8]) = bBytes.lexicographicallyPrecedes(aBytes)
            ? (bBytes, aBytes)
            : (aBytes, bBytes)

        var hasher = SHA256()
        hasher.update(data: Data("w2w-sas-v1:".utf8))
        hasher.update(data: Data(first))
        hasher.update(data: Data(":".utf8))
        hasher.update(data: Data(second))
        let digest = Array(hasher.finalize())

        let num = (UInt32(digest[0]) << 24)
            | (UInt32(digest[1]) << 16)
            | (UInt32(digest[2]) << 8)
            | UInt32(digest[3])
        return String(format: "%04u", num % 10_000)
    }

    /// Encode a `CompactSignal` into `w2w1:<base64url_nopad(raw_deflate(json))>`.
    public static func encodeSignal(_ signal: CompactSignal) throws -> String {
        try signal.validate()
        let jsonData: Data
        do {
            jsonData = try JSONEncoder().encode(signal)
        } catch {
            throw W2wProtoError.jsonError(error.localizedDescription)
        }
        let compressed = try rawDeflate(jsonData)
        return W2wProtocol.offlineSignalPrefix + base64UrlEncodeNoPad(compressed)
    }

    /// Decode a `w2w1:...` offline signal code (tolerating chat/QR whitespace and zlib-wrapped fallback).
    public static func decodeSignal(_ code: String) throws -> CompactSignal {
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix(W2wProtocol.offlineSignalPrefix) else {
            throw W2wProtoError.invalidSignalPrefix(expected: W2wProtocol.offlineSignalPrefix)
        }
        let payloadPart = String(trimmed.dropFirst(W2wProtocol.offlineSignalPrefix.count))
        let cleaned = payloadPart.filter { !$0.isWhitespace }
        guard let compressed = base64UrlDecode(cleaned) else {
            throw W2wProtoError.invalidField("Invalid base64url payload in offline signal code")
        }

        let inflated = try inflateAuto(compressed, maxOutputBytes: W2wProtocol.maxInflatedSignalBytes)
        let signal: CompactSignal
        do {
            signal = try JSONDecoder().decode(CompactSignal.self, from: inflated)
        } catch {
            throw W2wProtoError.jsonError(error.localizedDescription)
        }
        try signal.validate()
        return signal
    }

    // MARK: - Base64URL (RFC 4648 §5, no padding)

    public static func base64UrlEncodeNoPad(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    public static func base64UrlDecode(_ str: String) -> Data? {
        var b64 = str
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        let remainder = b64.count % 4
        if remainder == 2 {
            b64.append("==")
        } else if remainder == 3 {
            b64.append("=")
        } else if remainder == 1 {
            return nil
        }
        return Data(base64Encoded: b64)
    }

    // MARK: - RFC 1951 Raw Deflate via Apple Compression Framework

    /// Apple's `COMPRESSION_ZLIB` implements RFC 1951 raw deflate (no zlib header/trailer),
    /// matching Rust `flate2::write::DeflateEncoder` and Android `Deflater(nowrap = true)`.
    public static func rawDeflate(_ input: Data) throws -> Data {
        try processCompression(input: input, operation: COMPRESSION_STREAM_ENCODE, maxOutputBytes: nil)
    }

    /// Inflate raw RFC 1951 deflate; automatically strips a 2-byte zlib header + 4-byte Adler-32 trailer
    /// if the peer sent a zlib-wrapped stream (matching Android `inflateAuto`).
    public static func inflateAuto(_ input: Data, maxOutputBytes: Int = W2wProtocol.maxInflatedSignalBytes) throws -> Data {
        do {
            return try processCompression(input: input, operation: COMPRESSION_STREAM_DECODE, maxOutputBytes: maxOutputBytes)
        } catch let rawError {
            // Check for valid RFC 1950 zlib header: CM == 8 (deflate) and (CMF*256 + FLG) % 31 == 0
            if input.count > 6 {
                let cmf = input[input.startIndex]
                let flg = input[input.startIndex + 1]
                let isDeflate = (cmf & 0x0F) == 8
                let headerCheck = ((UInt16(cmf) << 8) | UInt16(flg)) % 31 == 0
                if isDeflate && headerCheck {
                    let stripped = input.subdata(in: (input.startIndex + 2)..<(input.endIndex - 4))
                    return try processCompression(input: stripped, operation: COMPRESSION_STREAM_DECODE, maxOutputBytes: maxOutputBytes)
                }
            }
            throw rawError
        }
    }

    private static func processCompression(
        input: Data,
        operation: compression_stream_operation,
        maxOutputBytes: Int?
    ) throws -> Data {
        var stream = compression_stream(
            dst_ptr: UnsafeMutablePointer<UInt8>.allocate(capacity: 1),
            dst_size: 0,
            src_ptr: UnsafePointer<UInt8>(bitPattern: 1)!,
            src_size: 0,
            state: nil
        )
        let dummyDst = stream.dst_ptr
        defer { dummyDst.deallocate() }

        let initStatus = compression_stream_init(&stream, operation, COMPRESSION_ZLIB)
        guard initStatus == COMPRESSION_STATUS_OK else {
            throw W2wProtoError.compressionFailed("compression_stream_init failed: \(initStatus)")
        }
        defer { compression_stream_destroy(&stream) }

        let chunkSize = 4096
        let dstBuffer = UnsafeMutablePointer<UInt8>.allocate(capacity: chunkSize)
        defer { dstBuffer.deallocate() }

        var output = Data()
        let flags = Int32(COMPRESSION_STREAM_FINALIZE.rawValue)

        try input.withUnsafeBytes { rawSrc in
            let basePtr = rawSrc.bindMemory(to: UInt8.self).baseAddress
            stream.src_ptr = basePtr ?? UnsafePointer<UInt8>(dummyDst)
            stream.src_size = input.count

            while true {
                stream.dst_ptr = dstBuffer
                stream.dst_size = chunkSize

                let status = compression_stream_process(&stream, flags)
                let produced = chunkSize - stream.dst_size
                if produced > 0 {
                    if let limit = maxOutputBytes, output.count + produced > limit {
                        throw W2wProtoError.payloadTooLarge(limit: limit)
                    }
                    output.append(dstBuffer, count: produced)
                }

                switch status {
                case COMPRESSION_STATUS_OK:
                    continue
                case COMPRESSION_STATUS_END:
                    return
                default:
                    throw W2wProtoError.compressionFailed("compression_stream_process error: \(status)")
                }
            }
        }

        if operation == COMPRESSION_STREAM_DECODE && output.isEmpty {
            throw W2wProtoError.compressionFailed("Decompressed stream is empty")
        }
        return output
    }
}
