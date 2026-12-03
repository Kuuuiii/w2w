import Darwin
import Foundation

/// Encrypted UDP Gaming Mode transport (`W2U` media/FEC/NACK/feedback/probe/audio + `W2I` binary input)
/// with 1000ms bidirectional reachability probe and automatic graceful fallback to TCP.
///
/// Uses a non-blocking dual-stack / IPv4/IPv6 BSD UDP socket tuned with 2 MiB buffers and `IPTOS_LOWDELAY`
/// so it integrates seamlessly with both `localhost` loopback unit tests and live LAN/Overlay networks.
public final class GamingUdpClient: @unchecked Sendable {
    public let isHost: Bool
    public let localKeypair: GamingKeypair
    public private(set) var localPort: UInt16 = 0

    private let ioQueue = DispatchQueue(label: "com.w2w.gaming-udp", qos: .userInteractive)
    private let sessionEpochNs: UInt64 = DispatchTime.now().uptimeNanoseconds

    private var socketFd: Int32 = -1
    private var readSource: DispatchSourceRead?
    private var feedbackTimer: DispatchSourceTimer?

    private var peerStorage = sockaddr_storage()
    private var peerLen: socklen_t = 0
    private var hasPeer: Bool = false

    private var txCipher: GamingCipher?
    private var rxCipher: GamingCipher?
    private let reassembler = UdpMediaReassembler()
    private let retransmitRing = UdpRetransmitRing()

    private let probeLock = NSLock()
    private var pendingProbeNonce: UInt64 = 0
    private var probeSemaphore: DispatchSemaphore?
    private var verified: Bool = false
    private var closed: Bool = false

    // Receiver telemetry for 50Hz FeedbackPacket
    private var lastFrameSeq: UInt32 = 0
    private var lastEchoedTsUs: UInt64 = 0
    private var lastRecvLocalUs: UInt64 = 0
    private var prevSenderTsUs: UInt64 = 0
    private var prevRecvLocalUs: UInt64 = 0
    private var lastRecvDeltaUs: Int32 = 0
    private var receivedBytesInWindow: UInt64 = 0
    private var pendingIdrRequest: Bool = false
    private var inputSeq: UInt32 = 1

    public private(set) var lastRttUs: UInt64 = 1_000

    public var isActiveAndVerified: Bool {
        probeLock.lock()
        defer { probeLock.unlock() }
        return verified && !closed
    }

    public var onMediaFrame: ((MediaFrame) -> Void)?
    public var onAudioFrame: ((AudioFrame) -> Void)?
    public var onBinaryInput: ((GamingInputPacket) -> Void)?
    public var onRttUpdatedMs: ((Int64) -> Void)?
    public var onIdrRequested: (() -> Void)?

    public init(isHost: Bool, bindIPv6: Bool = false) throws {
        self.isHost = isHost
        self.localKeypair = GamingKeypair()
        try bindSocket(ipv6: bindIPv6)
    }

    deinit {
        close()
    }

    public func nowMonotonicUs() -> UInt64 {
        let nowNs = DispatchTime.now().uptimeNanoseconds
        return (nowNs >= sessionEpochNs ? (nowNs - sessionEpochNs) : 0) / 1_000
    }

    private func bindSocket(ipv6: Bool) throws {
        let family = ipv6 ? AF_INET6 : AF_INET
        let fd = Darwin.socket(family, SOCK_DGRAM, IPPROTO_UDP)
        guard fd >= 0 else {
            throw W2wProtoError.cryptoError("Failed to create UDP socket: errno=\(errno)")
        }

        let nonBlock: Int32 = fcntl(fd, F_GETFL, 0) | O_NONBLOCK
        _ = fcntl(fd, F_SETFL, nonBlock)

        var bufSize: Int32 = 2 * 1024 * 1024
        setsockopt(fd, SOL_SOCKET, SO_RCVBUF, &bufSize, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDBUF, &bufSize, socklen_t(MemoryLayout<Int32>.size))

        if !ipv6 {
            var tos: Int32 = 0x10 // IPTOS_LOWDELAY
            setsockopt(fd, IPPROTO_IP, IP_TOS, &tos, socklen_t(MemoryLayout<Int32>.size))

            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_addr.s_addr = INADDR_ANY.bigEndian
            addr.sin_port = 0

            let bindRes = withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
            guard bindRes == 0 else {
                Darwin.close(fd)
                throw W2wProtoError.cryptoError("Failed to bind IPv4 UDP socket: errno=\(errno)")
            }

            var boundAddr = sockaddr_in()
            var len = socklen_t(MemoryLayout<sockaddr_in>.size)
            _ = withUnsafeMutablePointer(to: &boundAddr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.getsockname(fd, sa, &len)
                }
            }
            self.localPort = UInt16(bigEndian: boundAddr.sin_port)
        } else {
            var v6Only: Int32 = 0
            setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v6Only, socklen_t(MemoryLayout<Int32>.size))

            var addr = sockaddr_in6()
            addr.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
            addr.sin6_family = sa_family_t(AF_INET6)
            addr.sin6_addr = in6addr_any
            addr.sin6_port = 0

            let bindRes = withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in6>.size))
                }
            }
            guard bindRes == 0 else {
                Darwin.close(fd)
                throw W2wProtoError.cryptoError("Failed to bind IPv6 UDP socket: errno=\(errno)")
            }

            var boundAddr = sockaddr_in6()
            var len = socklen_t(MemoryLayout<sockaddr_in6>.size)
            _ = withUnsafeMutablePointer(to: &boundAddr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.getsockname(fd, sa, &len)
                }
            }
            self.localPort = UInt16(bigEndian: boundAddr.sin6_port)
        }

        self.socketFd = fd
    }

    /// Derive directional AES-128-GCM session keys via P-256 ECDH + HKDF-SHA256 bound to `sasCode`
    /// and configure the remote UDP peer address.
    public func configurePeer(
        host: String,
        port: UInt16,
        peerPubkeySec1B64: String,
        sasCode: String
    ) throws {
        let keys = try GamingCrypto.deriveSessionKeys(
            localKeypair: localKeypair,
            peerPublicKeySec1B64: peerPubkeySec1B64,
            sasCode: sasCode,
            isHost: isHost
        )
        let (tx, rx) = isHost ? try keys.hostCiphers() : try keys.controllerCiphers()

        let cleanHost = host.trimmingCharacters(in: CharacterSet(charactersIn: "[] "))
        var storage = sockaddr_storage()
        var addrLen: socklen_t = 0

        if cleanHost.contains(":") {
            var sa6 = sockaddr_in6()
            sa6.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
            sa6.sin6_family = sa_family_t(AF_INET6)
            sa6.sin6_port = port.bigEndian
            guard inet_pton(AF_INET6, cleanHost, &sa6.sin6_addr) == 1 else {
                throw W2wProtoError.invalidField("Invalid IPv6 peer address: \(cleanHost)")
            }
            withUnsafeBytes(of: sa6) { raw in
                withUnsafeMutableBytes(of: &storage) { dst in
                    dst.copyMemory(from: raw)
                }
            }
            addrLen = socklen_t(MemoryLayout<sockaddr_in6>.size)
        } else {
            var sa4 = sockaddr_in()
            sa4.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            sa4.sin_family = sa_family_t(AF_INET)
            sa4.sin_port = port.bigEndian
            guard inet_pton(AF_INET, cleanHost, &sa4.sin_addr) == 1 else {
                throw W2wProtoError.invalidField("Invalid IPv4 peer address: \(cleanHost)")
            }
            withUnsafeBytes(of: sa4) { raw in
                withUnsafeMutableBytes(of: &storage) { dst in
                    dst.copyMemory(from: raw)
                }
            }
            addrLen = socklen_t(MemoryLayout<sockaddr_in>.size)
        }

        ioQueue.sync {
            self.txCipher = tx
            self.rxCipher = rx
            self.peerStorage = storage
            self.peerLen = addrLen
            self.hasPeer = true
        }
    }

    public func startLoops() {
        ioQueue.async { [weak self] in
            guard let self, self.socketFd >= 0, self.readSource == nil else { return }
            let src = DispatchSource.makeReadSource(fileDescriptor: self.socketFd, queue: self.ioQueue)
            src.setEventHandler { [weak self] in
                self?.drainIncomingPackets()
            }
            src.resume()
            self.readSource = src

            if !self.isHost {
                let fbTimer = DispatchSource.makeTimerSource(queue: self.ioQueue)
                fbTimer.schedule(deadline: .now() + .milliseconds(20), repeating: .milliseconds(20))
                fbTimer.setEventHandler { [weak self] in
                    self?.sendPeriodicFeedback()
                }
                fbTimer.resume()
                self.feedbackTimer = fbTimer
            }
        }
    }

    /// Run a 1000ms bidirectional encrypted UDP reachability probe (`ProbePing` -> `ProbePong`).
    /// Returns `true` if UDP is verified reachable; otherwise caller seamlessly stays on TCP.
    public func probeReachability(timeoutMs: Int = 1000) -> Bool {
        let nonce = UInt64.random(in: 1...UInt64.max)
        let sem = DispatchSemaphore(value: 0)

        probeLock.lock()
        pendingProbeNonce = nonce
        probeSemaphore = sem
        probeLock.unlock()

        // Send 5 probes spaced across the probe window for resilience against Wi-Fi jitter / initial TCP burst
        let deadline = DispatchTime.now() + .milliseconds(timeoutMs)
        let attempts = 5
        let sliceMs = max(75, timeoutMs / attempts)
        for attempt in 0..<attempts {
            let probe = ProbePacket(nonce: nonce, sentUs: nowMonotonicUs())
            var pt = [UInt8](repeating: 0, count: GamingUdpConstants.probeLen)
            if (try? probe.encodeInto(&pt)) != nil {
                sendEncrypted(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.probePing.rawValue, plaintext: Data(pt))
            }
            let waitSlice = min(deadline, DispatchTime.now() + .milliseconds(attempt == attempts - 1 ? timeoutMs : sliceMs))
            if sem.wait(timeout: waitSlice) == .success {
                return true
            }
        }
        return isActiveAndVerified
    }

    // MARK: - Outgoing Video / Audio / Binary Input

    @discardableResult
    public func sendMediaFrame(_ frame: MediaFrame, fecRatio: Float = 0.15) -> Bool {
        guard !frame.payload.isEmpty else { return false }
        let strideLen = GamingUdpConstants.maxShardPayload
        let totalBytes = frame.payload.count
        let dataShards = (totalBytes + strideLen - 1) / strideLen
        guard dataShards <= GamingUdpConstants.maxShardsPerFrame else { return false }
        let parityShards = FecStripeBuilder.computeParityCount(dataShards: dataShards, fecRatio: fecRatio)
        let tsUs = nowMonotonicUs()

        ioQueue.async { [weak self] in
            guard let self, !self.closed else { return }
            self.retransmitRing.storeFrame(
                meta: RetransmitFrameMeta(
                    frameSeq: frame.header.seq,
                    codec: frame.header.codec.rawValue,
                    flags: frame.header.flags,
                    width: frame.header.width,
                    height: frame.header.height,
                    timestampUs: tsUs,
                    strideLen: UInt16(strideLen),
                    parityShards: UInt16(parityShards)
                ),
                data: frame.payload
            )

            for idx in 0..<dataShards {
                let start = idx * strideLen
                let end = min(start + strideLen, totalBytes)
                let slice = frame.payload.subdata(in: start..<end)
                let hdr = MediaDataHeader(
                    frameSeq: frame.header.seq,
                    shardIdx: UInt16(idx),
                    dataShards: UInt16(dataShards),
                    parityShards: UInt16(parityShards),
                    codec: frame.header.codec.rawValue,
                    flags: frame.header.flags,
                    width: frame.header.width,
                    height: frame.header.height,
                    timestampUs: tsUs,
                    shardLen: UInt16(slice.count)
                )
                var hdrBuf = [UInt8](repeating: 0, count: GamingUdpConstants.mediaDataHeaderLen)
                if (try? hdr.encodeInto(&hdrBuf)) != nil {
                    var pt = Data(capacity: hdrBuf.count + slice.count)
                    pt.append(contentsOf: hdrBuf)
                    pt.append(slice)
                    self.sendEncryptedOnQueue(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.mediaData.rawValue, plaintext: pt)
                }
            }

            for p in 0..<parityShards {
                if let (fecHdr, parityData) = try? FecStripeBuilder.buildParity(
                    frameSeq: frame.header.seq,
                    frameData: frame.payload,
                    strideLen: strideLen,
                    parityShards: parityShards,
                    parityIdx: p
                ) {
                    var hdrBuf = [UInt8](repeating: 0, count: GamingUdpConstants.fecHeaderLen)
                    if (try? fecHdr.encodeInto(&hdrBuf)) != nil {
                        var pt = Data(capacity: hdrBuf.count + parityData.count)
                        pt.append(contentsOf: hdrBuf)
                        pt.append(parityData)
                        self.sendEncryptedOnQueue(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.fecParity.rawValue, plaintext: pt)
                    }
                }
            }
        }
        return true
    }

    @discardableResult
    public func sendAudioFrame(_ frame: AudioFrame) -> Bool {
        guard let wire = try? frame.encode(), wire.count <= GamingUdpConstants.maxPlaintextLen else {
            return false
        }
        sendEncrypted(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.audioData.rawValue, plaintext: wire)
        return true
    }

    @discardableResult
    public func sendBinaryInput(_ packet: GamingInputPacket) -> Bool {
        var pt = [UInt8](repeating: 0, count: GamingUdpConstants.inputPayloadLen)
        guard (try? packet.encodeInto(&pt)) != nil else { return false }
        sendEncrypted(magic: W2wProtocol.udpInputMagic, packetType: packet.opcode.rawValue, plaintext: Data(pt))
        return true
    }

    @discardableResult
    public func sendMouseRel(dx: Int32, dy: Int32, buttonsMask: UInt8, changedMask: UInt8, wheelV: Int16 = 0, wheelH: Int16 = 0) -> Bool {
        let seq = nextInputSeq()
        let ts = UInt32(truncatingIfNeeded: nowMonotonicUs())
        return sendBinaryInput(.mouseRel(
            inputSeq: seq,
            tsUsLow: ts,
            dx: dx,
            dy: dy,
            buttonsMask: buttonsMask,
            changedMask: changedMask,
            wheelV: wheelV,
            wheelH: wheelH
        ))
    }

    @discardableResult
    public func sendKeyScan(hidUsage: UInt8, pressed: Bool, modifiers: UInt8, activeCount: UInt8, activeKeys: [UInt8]) -> Bool {
        let seq = nextInputSeq()
        let ts = UInt32(truncatingIfNeeded: nowMonotonicUs())
        return sendBinaryInput(.keyScan(
            inputSeq: seq,
            tsUsLow: ts,
            hidUsage: hidUsage,
            pressed: pressed,
            modifiers: modifiers,
            activeCount: activeCount,
            activeKeys: activeKeys
        ))
    }

    public func close() {
        ioQueue.sync {
            guard !closed else { return }
            closed = true
            feedbackTimer?.cancel()
            feedbackTimer = nil
            readSource?.cancel()
            readSource = nil
            if socketFd >= 0 {
                Darwin.close(socketFd)
                socketFd = -1
            }
        }
        probeLock.lock()
        verified = false
        probeSemaphore?.signal()
        probeSemaphore = nil
        probeLock.unlock()
    }

    // MARK: - Internal Send / Receive Loops

    private func nextInputSeq() -> UInt32 {
        probeLock.lock()
        defer { probeLock.unlock() }
        let seq = inputSeq
        inputSeq &+= 1
        return seq
    }

    private func sendEncrypted(magic: [UInt8], packetType: UInt8, plaintext: Data) {
        ioQueue.async { [weak self] in
            self?.sendEncryptedOnQueue(magic: magic, packetType: packetType, plaintext: plaintext)
        }
    }

    private func sendEncryptedOnQueue(magic: [UInt8], packetType: UInt8, plaintext: Data) {
        guard !closed, socketFd >= 0, hasPeer, let tx = txCipher else { return }
        guard let datagram = try? tx.seal(magic: magic, packetType: packetType, plaintext: plaintext) else { return }
        datagram.withUnsafeBytes { rawBuf in
            guard let base = rawBuf.baseAddress else { return }
            withUnsafePointer(to: &peerStorage) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    _ = Darwin.sendto(socketFd, base, datagram.count, 0, sa, peerLen)
                }
            }
        }
    }

    private func drainIncomingPackets() {
        var rxBuf = [UInt8](repeating: 0, count: 2048)
        while !closed && socketFd >= 0 {
            var srcAddr = sockaddr_storage()
            var srcLen = socklen_t(MemoryLayout<sockaddr_storage>.size)
            let n = withUnsafeMutablePointer(to: &srcAddr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.recvfrom(socketFd, &rxBuf, rxBuf.count, 0, sa, &srcLen)
                }
            }
            if n <= 0 { break }
            guard let rx = rxCipher else { continue }
            let datagram = Data(rxBuf.prefix(n))
            guard let (header, plaintext) = try? rx.open(datagram: datagram) else { continue }
            handleAuthenticatedPacket(header: header, plaintext: plaintext)
        }
    }

    private func handleAuthenticatedPacket(header: UdpEnvelopeHeader, plaintext: Data) {
        if header.isInputEnvelope {
            guard let op = try? GamingInputOpcode.fromWireByte(header.packetType),
                  let pkt = try? GamingInputPacket.decode(opcode: op, src: Array(plaintext)) else {
                return
            }
            onBinaryInput?(pkt)
            return
        }

        guard let pktType = try? UdpPacketType.fromWireByte(header.packetType) else { return }
        let ptArray = Array(plaintext)

        switch pktType {
        case .probePing:
            guard let probe = try? ProbePacket.decode(ptArray) else { return }
            probeLock.lock()
            verified = true
            probeLock.unlock()
            sendEncryptedOnQueue(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.probePong.rawValue, plaintext: plaintext)

        case .probePong:
            guard let probe = try? ProbePacket.decode(ptArray) else { return }
            let nowUs = nowMonotonicUs()
            let rtt = nowUs >= probe.sentUs ? (nowUs - probe.sentUs) : 0
            lastRttUs = rtt
            reassembler.rttUs = rtt
            onRttUpdatedMs?(Int64(rtt / 1_000))
            probeLock.lock()
            verified = true
            if probe.nonce == pendingProbeNonce {
                probeSemaphore?.signal()
            }
            probeLock.unlock()

        case .mediaData:
            guard let mdHdr = try? MediaDataHeader.decode(ptArray) else { return }
            let nowUs = nowMonotonicUs()
            receivedBytesInWindow &+= UInt64(plaintext.count)
            if mdHdr.frameSeq >= lastFrameSeq {
                if prevSenderTsUs > 0 && mdHdr.timestampUs > prevSenderTsUs && nowUs > prevRecvLocalUs {
                    let sendDt = Int64(mdHdr.timestampUs - prevSenderTsUs)
                    let recvDt = Int64(nowUs - prevRecvLocalUs)
                    lastRecvDeltaUs = Int32(clamping: recvDt - sendDt)
                }
                prevSenderTsUs = mdHdr.timestampUs
                prevRecvLocalUs = nowUs
                lastFrameSeq = mdHdr.frameSeq
                lastEchoedTsUs = mdHdr.timestampUs
                lastRecvLocalUs = nowUs
            }
            let payloadSlice = plaintext.subdata(in: GamingUdpConstants.mediaDataHeaderLen..<plaintext.count)
            let action = reassembler.pushDataShard(header: mdHdr, payload: payloadSlice)
            dispatchReassemblyAction(action)

        case .fecParity:
            guard let fecHdr = try? FecParityHeader.decode(ptArray) else { return }
            let payloadSlice = plaintext.subdata(in: GamingUdpConstants.fecHeaderLen..<plaintext.count)
            let action = reassembler.pushFecParity(header: fecHdr, payload: payloadSlice)
            dispatchReassemblyAction(action)

        case .nack:
            guard isHost, let nack = try? NackPacket.decode(ptArray) else { return }
            for shardIdx in nack.missing {
                if let (hdr, shardData) = retransmitRing.getShard(frameSeq: nack.frameSeq, shardIdx: shardIdx) {
                    var hdrBuf = [UInt8](repeating: 0, count: GamingUdpConstants.mediaDataHeaderLen)
                    if (try? hdr.encodeInto(&hdrBuf)) != nil {
                        var pt = Data(capacity: hdrBuf.count + shardData.count)
                        pt.append(contentsOf: hdrBuf)
                        pt.append(shardData)
                        sendEncryptedOnQueue(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.mediaData.rawValue, plaintext: pt)
                    }
                }
            }

        case .feedback:
            guard isHost, let fb = try? FeedbackPacket.decode(ptArray) else { return }
            let nowUs = nowMonotonicUs()
            if fb.echoedTsUs > 0 && nowUs >= fb.echoedTsUs {
                let rtt = nowUs - fb.echoedTsUs
                lastRttUs = rtt
                onRttUpdatedMs?(Int64(rtt / 1_000))
            }
            if fb.requestsIdr {
                onIdrRequested?()
            }

        case .audioData:
            guard let audioFrame = try? AudioFrame.decode(plaintext) else { return }
            onAudioFrame?(audioFrame)
        }
    }

    private func dispatchReassemblyAction(_ action: ReassemblyAction) {
        switch action {
        case .pending:
            break
        case let .completed(slotIdx):
            if let frame = reassembler.completedMediaFrame(slotIndex: slotIdx) {
                onMediaFrame?(frame)
            }
            reassembler.releaseSlot(slotIdx)
        case let .sendNack(nack):
            var pt = [UInt8](repeating: 0, count: nack.encodedLen)
            if (try? nack.encodeInto(&pt)) != nil {
                sendEncryptedOnQueue(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.nack.rawValue, plaintext: Data(pt))
            }
        case .requestIdr:
            pendingIdrRequest = true
            onIdrRequested?()
        }
    }

    private func sendPeriodicFeedback() {
        guard !closed, hasPeer, lastEchoedTsUs > 0 else { return }
        let bitrateKbps = UInt32(min(UInt64(UInt32.max), (receivedBytesInWindow * 8 * 50) / 1000))
        receivedBytesInWindow = 0
        let flags: UInt16 = pendingIdrRequest ? GamingUdpConstants.feedbackFlagRequestIdr : 0
        pendingIdrRequest = false

        let fb = FeedbackPacket(
            lastFrameSeq: lastFrameSeq,
            echoedTsUs: lastEchoedTsUs,
            recvDeltaUs: lastRecvDeltaUs,
            lossPermille: 0,
            recvBitrateKbps: bitrateKbps,
            flags: flags
        )
        var pt = [UInt8](repeating: 0, count: GamingUdpConstants.feedbackLen)
        if (try? fb.encodeInto(&pt)) != nil {
            sendEncryptedOnQueue(magic: W2wProtocol.udpMediaMagic, packetType: UdpPacketType.feedback.rawValue, plaintext: Data(pt))
        }
    }
}
