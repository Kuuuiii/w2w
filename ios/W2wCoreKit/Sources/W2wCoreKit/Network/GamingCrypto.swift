import CryptoKit
import Foundation

// MARK: - Ephemeral P-256 ECDH Keypair

public struct GamingKeypair: Sendable {
    private let privateKey: P256.KeyAgreement.PrivateKey
    public let publicKeySec1: Data

    /// Generate a fresh ephemeral P-256 keypair using Apple CryptoKit CSPRNG.
    public init() {
        let key = P256.KeyAgreement.PrivateKey()
        self.privateKey = key
        self.publicKeySec1 = key.publicKey.x963Representation
    }

    /// Construct a keypair from an explicit 32-byte big-endian P-256 scalar (used for deterministic vectors).
    public init(secretBytes32: Data) throws {
        guard secretBytes32.count == 32 else {
            throw W2wProtoError.cryptoError("P-256 secret scalar must be 32 bytes, got \(secretBytes32.count)")
        }
        do {
            let key = try P256.KeyAgreement.PrivateKey(rawRepresentation: secretBytes32)
            self.privateKey = key
            self.publicKeySec1 = key.publicKey.x963Representation
        } catch {
            throw W2wProtoError.cryptoError("Invalid P-256 secret scalar: \(error.localizedDescription)")
        }
    }

    /// Standard Base64 encoding of the 65-byte uncompressed SEC1 public key (`0x04 || X(32) || Y(32)`).
    public var publicKeySec1B64: String {
        publicKeySec1.base64EncodedString()
    }

    /// Compute the 32-byte raw P-256 ECDH shared secret against a peer's 65-byte uncompressed SEC1 key.
    public func diffieHellman(peerPublicKeySec1: Data) throws -> Data {
        guard peerPublicKeySec1.count == 65, peerPublicKeySec1[peerPublicKeySec1.startIndex] == 0x04 else {
            throw W2wProtoError.cryptoError("Peer P-256 public key must be 65-byte uncompressed SEC1 (0x04 prefix)")
        }
        do {
            let peerPub = try P256.KeyAgreement.PublicKey(x963Representation: peerPublicKeySec1)
            let shared = try privateKey.sharedSecretFromKeyAgreement(with: peerPub)
            return shared.withUnsafeBytes { Data($0) }
        } catch {
            throw W2wProtoError.cryptoError("P-256 ECDH key agreement failed: \(error.localizedDescription)")
        }
    }

    /// Decode a peer's Base64 SEC1 public key and compute `(sharedSecret32, peerPubSec1)`.
    public func diffieHellman(peerPublicKeySec1B64: String) throws -> (sharedSecret32: Data, peerPubSec1: Data) {
        let peerSec1 = try GamingCrypto.decodePublicKeySec1B64(peerPublicKeySec1B64)
        let shared = try diffieHellman(peerPublicKeySec1: peerSec1)
        return (shared, peerSec1)
    }
}

// MARK: - Bidirectional Session Keys & RFC 5869 HKDF-SHA256

public struct GamingSessionKeys: Equatable, Sendable {
    public let hostToCtrlKey: Data   // 16 bytes
    public let hostToCtrlSalt: Data  // 4 bytes
    public let ctrlToHostKey: Data   // 16 bytes
    public let ctrlToHostSalt: Data  // 4 bytes

    public init(hostToCtrlKey: Data, hostToCtrlSalt: Data, ctrlToHostKey: Data, ctrlToHostSalt: Data) {
        self.hostToCtrlKey = hostToCtrlKey
        self.hostToCtrlSalt = hostToCtrlSalt
        self.ctrlToHostKey = ctrlToHostKey
        self.ctrlToHostSalt = ctrlToHostSalt
    }

    /// `(txCipher, rxCipher)` for the Host role (`tx = host_to_ctrl`, `rx = ctrl_to_host`).
    public func hostCiphers() throws -> (tx: GamingCipher, rx: GamingCipher) {
        (
            try GamingCipher(key: hostToCtrlKey, salt: hostToCtrlSalt),
            try GamingCipher(key: ctrlToHostKey, salt: ctrlToHostSalt)
        )
    }

    /// `(txCipher, rxCipher)` for the Controller role (`tx = ctrl_to_host`, `rx = host_to_ctrl`).
    public func controllerCiphers() throws -> (tx: GamingCipher, rx: GamingCipher) {
        (
            try GamingCipher(key: ctrlToHostKey, salt: ctrlToHostSalt),
            try GamingCipher(key: hostToCtrlKey, salt: hostToCtrlSalt)
        )
    }
}

public enum GamingCrypto {
    private static let hkdfSaltPrefix = Data("w2w-gaming-v1:".utf8)
    private static let hkdfInfoPrefix = Data("w2w-udp-keys-v1".utf8)

    /// Decode a Base64-encoded (with or without padding) 65-byte uncompressed SEC1 P-256 public key.
    public static func decodePublicKeySec1B64(_ b64: String) throws -> Data {
        var trimmed = b64.trimmingCharacters(in: .whitespacesAndNewlines)
        let rem = trimmed.count % 4
        if rem == 2 {
            trimmed.append("==")
        } else if rem == 3 {
            trimmed.append("=")
        }
        guard let raw = Data(base64Encoded: trimmed) else {
            throw W2wProtoError.cryptoError("Invalid Base64 in pubkey_sec1_b64")
        }
        guard raw.count == 65, raw[raw.startIndex] == 0x04 else {
            throw W2wProtoError.cryptoError("Decoded SEC1 public key must be 65 bytes starting with 0x04, got len=\(raw.count)")
        }
        return raw
    }

    /// Derive directional AES-128-GCM keys and 4-byte nonce salts using RFC 5869 HKDF-SHA256,
    /// byte-identical with Rust `crates/w2w-core/src/gaming_udp/crypto.rs` and Android `GamingCrypto.kt`:
    /// - `salt = "w2w-gaming-v1:" || sasCode`
    /// - `info = "w2w-udp-keys-v1" || hostPubSec1[65] || ctrlPubSec1[65]`
    /// - `okm  = HKDF-SHA256(ikm = sharedSecret32, salt, info, len = 40)`
    public static func deriveSessionKeys(
        sharedSecret32: Data,
        sasCode: String,
        hostPubSec1: Data,
        ctrlPubSec1: Data
    ) throws -> GamingSessionKeys {
        guard sharedSecret32.count == 32 else {
            throw W2wProtoError.cryptoError("sharedSecret32 must be 32 bytes")
        }
        guard hostPubSec1.count == 65 && ctrlPubSec1.count == 65 else {
            throw W2wProtoError.cryptoError("hostPubSec1 and ctrlPubSec1 must each be 65 bytes")
        }

        var salt = Data(capacity: hkdfSaltPrefix.count + sasCode.utf8.count)
        salt.append(hkdfSaltPrefix)
        salt.append(Data(sasCode.utf8))

        var info = Data(capacity: hkdfInfoPrefix.count + 65 + 65)
        info.append(hkdfInfoPrefix)
        info.append(hostPubSec1)
        info.append(ctrlPubSec1)

        let derived = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: SymmetricKey(data: sharedSecret32),
            salt: salt,
            info: info,
            outputByteCount: 40
        )
        let okm = derived.withUnsafeBytes { Data($0) }

        return GamingSessionKeys(
            hostToCtrlKey: Data(okm[0..<16]),
            hostToCtrlSalt: Data(okm[16..<20]),
            ctrlToHostKey: Data(okm[20..<36]),
            ctrlToHostSalt: Data(okm[36..<40])
        )
    }

    /// Convenience key agreement + HKDF derivation from local keypair and peer Base64 SEC1 public key.
    public static func deriveSessionKeys(
        localKeypair: GamingKeypair,
        peerPublicKeySec1B64: String,
        sasCode: String,
        isHost: Bool
    ) throws -> GamingSessionKeys {
        let (shared32, peerSec1) = try localKeypair.diffieHellman(peerPublicKeySec1B64: peerPublicKeySec1B64)
        let hostPub = isHost ? localKeypair.publicKeySec1 : peerSec1
        let ctrlPub = isHost ? peerSec1 : localKeypair.publicKeySec1
        return try deriveSessionKeys(
            sharedSecret32: shared32,
            sasCode: sasCode,
            hostPubSec1: hostPub,
            ctrlPubSec1: ctrlPub
        )
    }
}

// MARK: - AES-128-GCM Datagram Cipher + 64-Packet Sliding-Window Anti-Replay

/// Directional AES-128-GCM datagram cipher with 12-byte AAD (`UdpEnvelopeHeader`)
/// and a 64-packet sliding-window anti-replay filter.
///
/// Nonce layout (12 bytes): `salt[0..4] || packet_seq.to_be_bytes()[0..8]`.
public final class GamingCipher: @unchecked Sendable {
    private let key: SymmetricKey
    private let salt: [UInt8]
    private var nextTxSeq: UInt64 = 1
    private var rxInitialized: Bool = false
    private var highestRxSeq: UInt64 = 0
    private var rxWindowBitmap: UInt64 = 0
    private let lock = NSLock()

    public init(key: Data, salt: Data) throws {
        guard key.count == 16 else {
            throw W2wProtoError.cryptoError("AES-128-GCM key must be 16 bytes, got \(key.count)")
        }
        guard salt.count == 4 else {
            throw W2wProtoError.cryptoError("Nonce salt must be 4 bytes, got \(salt.count)")
        }
        self.key = SymmetricKey(data: key)
        self.salt = Array(salt)
    }

    public var currentNextTxSeq: UInt64 {
        lock.lock()
        defer { lock.unlock() }
        return nextTxSeq
    }

    public var currentHighestRxSeq: UInt64? {
        lock.lock()
        defer { lock.unlock() }
        return rxInitialized ? highestRxSeq : nil
    }

    private func makeNonce(seq: UInt64) throws -> AES.GCM.Nonce {
        var iv = [UInt8](repeating: 0, count: 12)
        iv[0] = salt[0]
        iv[1] = salt[1]
        iv[2] = salt[2]
        iv[3] = salt[3]
        BigEndianIO.writeU64(seq, to: &iv, at: 4)
        return try AES.GCM.Nonce(data: iv)
    }

    /// Seal `plaintext` into a complete UDP datagram: `header(12) || ciphertext || tag(16)`.
    public func seal(magic: [UInt8], packetType: UInt8, plaintext: Data) throws -> Data {
        guard plaintext.count <= GamingUdpConstants.maxPlaintextLen else {
            throw W2wProtoError.cryptoError("plaintext_len \(plaintext.count) exceeds max \(GamingUdpConstants.maxPlaintextLen)")
        }

        let seq: UInt64 = try {
            lock.lock()
            defer { lock.unlock() }
            let current = nextTxSeq
            guard current < UInt64.max else {
                throw W2wProtoError.cryptoError("UDP packet_seq exhausted")
            }
            nextTxSeq = current + 1
            return current
        }()

        let header = UdpEnvelopeHeader(magic: magic, packetType: packetType, packetSeq: seq)
        let aad = try header.encode()
        let nonce = try makeNonce(seq: seq)

        let sealed: AES.GCM.SealedBox
        do {
            sealed = try AES.GCM.seal(plaintext, using: key, nonce: nonce, authenticating: aad)
        } catch {
            throw W2wProtoError.cryptoError("AES-128-GCM seal failed: \(error.localizedDescription)")
        }

        var out = Data(capacity: GamingUdpConstants.envelopeHeaderLen + plaintext.count + GamingUdpConstants.gcmTagLen)
        out.append(aad)
        out.append(sealed.ciphertext)
        out.append(sealed.tag)
        return out
    }

    /// Authenticate and decrypt an incoming UDP datagram while enforcing the 64-packet sliding-window anti-replay check.
    /// Replay state is NEVER mutated if AES-GCM authentication fails.
    public func open(datagram: Data) throws -> (header: UdpEnvelopeHeader, plaintext: Data) {
        let minLen = GamingUdpConstants.envelopeHeaderLen + GamingUdpConstants.gcmTagLen
        guard datagram.count >= minLen && datagram.count <= GamingUdpConstants.maxDatagramLen else {
            throw W2wProtoError.cryptoError("Invalid UDP datagram length: \(datagram.count)")
        }

        let aadStart = datagram.startIndex
        let aadEnd = aadStart + GamingUdpConstants.envelopeHeaderLen
        let aad = datagram[aadStart..<aadEnd]
        let header = try UdpEnvelopeHeader.decode(Data(aad))

        lock.lock()
        let allowed = checkReplayAllowedUnlocked(seq: header.packetSeq)
        lock.unlock()
        guard allowed else {
            throw W2wProtoError.cryptoError("Replayed or stale UDP packet_seq \(header.packetSeq)")
        }

        let tagStart = datagram.endIndex - GamingUdpConstants.gcmTagLen
        let ciphertext = datagram[aadEnd..<tagStart]
        let tag = datagram[tagStart..<datagram.endIndex]
        let nonce = try makeNonce(seq: header.packetSeq)

        let plaintext: Data
        do {
            let box = try AES.GCM.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
            plaintext = try AES.GCM.open(box, using: key, authenticating: aad)
        } catch {
            throw W2wProtoError.cryptoError("AES-128-GCM authentication failed")
        }

        lock.lock()
        // Re-check under lock in case of concurrent open calls
        guard checkReplayAllowedUnlocked(seq: header.packetSeq) else {
            lock.unlock()
            throw W2wProtoError.cryptoError("Concurrent replay of UDP packet_seq \(header.packetSeq)")
        }
        commitReplaySeqUnlocked(seq: header.packetSeq)
        lock.unlock()

        return (header, plaintext)
    }

    private func checkReplayAllowedUnlocked(seq: UInt64) -> Bool {
        if !rxInitialized { return true }
        if seq > highestRxSeq { return true }
        let diff = highestRxSeq - seq
        if diff >= 64 { return false }
        return (rxWindowBitmap & (UInt64(1) << diff)) == 0
    }

    private func commitReplaySeqUnlocked(seq: UInt64) {
        if !rxInitialized {
            rxInitialized = true
            highestRxSeq = seq
            rxWindowBitmap = 1
            return
        }
        if seq > highestRxSeq {
            let diff = seq - highestRxSeq
            if diff >= 64 {
                rxWindowBitmap = 1
            } else {
                rxWindowBitmap = (rxWindowBitmap << diff) | 1
            }
            highestRxSeq = seq
        } else {
            let diff = highestRxSeq - seq
            if diff < 64 {
                rxWindowBitmap |= (UInt64(1) << diff)
            }
        }
    }
}
