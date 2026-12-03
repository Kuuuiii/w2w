import Foundation
import Network

// MARK: - TCP DirectStream Session ("WK" Control + "W2" Video + "WA" Audio)

/// Low-latency TCP multiplexed session built on Apple `Network.framework` (`TCP_NODELAY`),
/// wire-compatible with Rust `w2w-core` DirectStream and Android `P2pSession`.
public final class DirectStreamClient: @unchecked Sendable {
    public let remoteHost: String
    public let remotePort: UInt16
    public let channelKind: ChannelKind

    private let connection: NWConnection
    private let queue: DispatchQueue
    private var heartbeatTimer: DispatchSourceTimer?
    private var pingSeq: UInt64 = 1
    private var closed: Bool = false

    public var onConnected: (() -> Void)?
    public var onControlMessage: ((ControlMessage) -> Void)?
    public var onMediaFrame: ((MediaFrame) -> Void)?
    public var onAudioFrame: ((AudioFrame) -> Void)?
    public var onRttUpdated: ((Int64) -> Void)?
    public var onDisconnected: ((String) -> Void)?

    /// Outgoing Controller connection to `host:port`.
    public init(host: String, port: UInt16, channelKind: ChannelKind = .lan) {
        self.remoteHost = host
        self.remotePort = port
        self.channelKind = channelKind
        self.queue = DispatchQueue(label: "com.w2w.tcp-stream.\(UUID().uuidString)", qos: .userInteractive)

        let tcpOptions = NWProtocolTCP.Options()
        tcpOptions.noDelay = true
        tcpOptions.enableKeepalive = true
        tcpOptions.keepaliveIdle = 5
        tcpOptions.connectionTimeout = 5

        let params = NWParameters(tls: nil, tcp: tcpOptions)
        params.serviceClass = .interactiveVideo

        let nwHost = NWEndpoint.Host(host.trimmingCharacters(in: CharacterSet(charactersIn: "[]")))
        let nwPort = NWEndpoint.Port(rawValue: port) ?? NWEndpoint.Port(rawValue: W2wProtocol.defaultSignalPort)!
        self.connection = NWConnection(host: nwHost, port: nwPort, using: params)
    }

    /// Wrap an already-accepted incoming Host `NWConnection`.
    public init(acceptedConnection: NWConnection, remoteHost: String, remotePort: UInt16, channelKind: ChannelKind = .lan) {
        self.remoteHost = remoteHost
        self.remotePort = remotePort
        self.channelKind = channelKind
        self.queue = DispatchQueue(label: "com.w2w.tcp-host-session.\(UUID().uuidString)", qos: .userInteractive)
        self.connection = acceptedConnection
    }

    deinit {
        close()
    }

    public func start() {
        connection.stateUpdateHandler = { [weak self] state in
            guard let self else { return }
            switch state {
            case .ready:
                self.onConnected?()
                self.startHeartbeat()
                self.readNextFrameMagic()
            case let .failed(err):
                self.handleDisconnect(reason: err.localizedDescription)
            case .cancelled:
                self.handleDisconnect(reason: "connection_cancelled")
            default:
                break
            }
        }
        connection.start(queue: queue)
    }

    public func sendControl(_ message: ControlMessage) {
        guard let wire = try? ControlStreamFraming.encode(message) else { return }
        sendRaw(wire)
    }

    public func sendMediaFrame(_ frame: MediaFrame) {
        guard let wire = try? frame.encode() else { return }
        sendRaw(wire)
    }

    public func sendAudioFrame(_ frame: AudioFrame) {
        guard let wire = try? frame.encode() else { return }
        sendRaw(wire)
    }

    private func sendRaw(_ data: Data) {
        queue.async { [weak self] in
            guard let self, !self.closed else { return }
            self.connection.send(content: data, completion: .contentProcessed { [weak self] error in
                if let error {
                    self?.handleDisconnect(reason: error.localizedDescription)
                }
            })
        }
    }

    public func close() {
        queue.async { [weak self] in
            guard let self, !self.closed else { return }
            self.closed = true
            self.heartbeatTimer?.cancel()
            self.heartbeatTimer = nil
            self.connection.cancel()
        }
    }

    // MARK: - Framed TCP Multiplex Reader ("W2", "WA", "WK")

    private func readNextFrameMagic() {
        readExact(length: 2) { [weak self] magicData in
            guard let self else { return }
            let b0 = magicData[magicData.startIndex]
            let b1 = magicData[magicData.startIndex + 1]

            if b0 == W2wProtocol.mediaFrameMagic[0] && b1 == W2wProtocol.mediaFrameMagic[1] {
                self.readRemainingMediaFrame(magic: magicData)
            } else if b0 == W2wProtocol.audioFrameMagic[0] && b1 == W2wProtocol.audioFrameMagic[1] {
                self.readRemainingAudioFrame(magic: magicData)
            } else if b0 == W2wProtocol.controlStreamMagic[0] && b1 == W2wProtocol.controlStreamMagic[1] {
                self.readRemainingControlFrame()
            } else {
                self.handleDisconnect(reason: String(format: "Unknown TCP frame magic: 0x%02X 0x%02X", b0, b1))
            }
        }
    }

    private func readRemainingMediaFrame(magic: Data) {
        readExact(length: W2wProtocol.mediaFrameHeaderLen - 2) { [weak self] restHeader in
            guard let self else { return }
            var fullHeader = Data(capacity: W2wProtocol.mediaFrameHeaderLen)
            fullHeader.append(magic)
            fullHeader.append(restHeader)
            do {
                let header = try MediaFrameHeader.decode(fullHeader)
                let payloadLen = Int(header.payloadLen)
                if payloadLen == 0 {
                    self.onMediaFrame?(MediaFrame(header: header, payload: Data()))
                    self.readNextFrameMagic()
                } else {
                    self.readExact(length: payloadLen) { [weak self] payload in
                        guard let self else { return }
                        self.onMediaFrame?(MediaFrame(header: header, payload: payload))
                        self.readNextFrameMagic()
                    }
                }
            } catch {
                self.handleDisconnect(reason: "Invalid W2 media header: \(error.localizedDescription)")
            }
        }
    }

    private func readRemainingAudioFrame(magic: Data) {
        readExact(length: W2wProtocol.audioFrameHeaderLen - 2) { [weak self] restHeader in
            guard let self else { return }
            var fullHeader = Data(capacity: W2wProtocol.audioFrameHeaderLen)
            fullHeader.append(magic)
            fullHeader.append(restHeader)
            do {
                let header = try AudioFrameHeader.decode(fullHeader)
                let payloadLen = Int(header.payloadLen)
                if payloadLen == 0 {
                    self.onAudioFrame?(AudioFrame(header: header, payload: Data()))
                    self.readNextFrameMagic()
                } else {
                    self.readExact(length: payloadLen) { [weak self] payload in
                        guard let self else { return }
                        self.onAudioFrame?(AudioFrame(header: header, payload: payload))
                        self.readNextFrameMagic()
                    }
                }
            } catch {
                self.handleDisconnect(reason: "Invalid WA audio header: \(error.localizedDescription)")
            }
        }
    }

    private func readRemainingControlFrame() {
        readExact(length: 4) { [weak self] lenBytes in
            guard let self else { return }
            let len = Int(BigEndianIO.readU32(lenBytes, at: 0))
            guard len > 0 && len <= W2wProtocol.maxControlPayload else {
                self.handleDisconnect(reason: "Invalid WK control length: \(len)")
                return
            }
            self.readExact(length: len) { [weak self] jsonBytes in
                guard let self else { return }
                if let msg = try? ControlMessage.fromJsonTolerant(jsonBytes) {
                    switch msg {
                    case let .ping(seq, sentMs):
                        self.sendControl(.pong(seq: seq, echoedMs: sentMs))
                    case let .pong(_, echoedMs):
                        let nowMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
                        let rtt = nowMs >= echoedMs ? Int64(nowMs - echoedMs) : 0
                        self.onRttUpdated?(rtt)
                    default:
                        self.onControlMessage?(msg)
                    }
                }
                self.readNextFrameMagic()
            }
        }
    }

    private func readExact(length: Int, completion: @escaping (Data) -> Void) {
        connection.receive(minimumIncompleteLength: length, maximumLength: length) { [weak self] data, _, isComplete, error in
            guard let self, !self.closed else { return }
            if let error {
                self.handleDisconnect(reason: error.localizedDescription)
                return
            }
            guard let data, data.count == length else {
                if isComplete {
                    self.handleDisconnect(reason: "peer_closed_connection")
                } else {
                    self.handleDisconnect(reason: "short_read")
                }
                return
            }
            completion(data)
        }
    }

    private func startHeartbeat() {
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .seconds(2), repeating: .seconds(2))
        timer.setEventHandler { [weak self] in
            guard let self, !self.closed else { return }
            let seq = self.pingSeq
            self.pingSeq += 1
            let nowMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
            self.sendControl(.ping(seq: seq, sentMs: nowMs))
        }
        timer.resume()
        self.heartbeatTimer = timer
    }

    private func handleDisconnect(reason: String) {
        guard !closed else { return }
        closed = true
        heartbeatTimer?.cancel()
        heartbeatTimer = nil
        connection.cancel()
        onDisconnected?(reason)
    }
}

// MARK: - Host TCP Listener (Network.framework)

public final class DirectStreamHostListener: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.w2w.tcp-host-listener", qos: .userInteractive)
    private var listener: NWListener?
    public private(set) var boundPort: UInt16 = 0

    public var onReady: ((UInt16) -> Void)?
    public var onNewSession: ((DirectStreamClient) -> Void)?
    public var onError: ((String) -> Void)?

    public init() {}

    deinit {
        stop()
    }

    public func start(preferredPort: UInt16 = W2wProtocol.defaultSignalPort) {
        let tcpOptions = NWProtocolTCP.Options()
        tcpOptions.noDelay = true
        let params = NWParameters(tls: nil, tcp: tcpOptions)
        params.allowLocalEndpointReuse = true
        params.serviceClass = .interactiveVideo

        let nwListener: NWListener
        if let port = NWEndpoint.Port(rawValue: preferredPort),
           let preferred = try? NWListener(using: params, on: port) {
            nwListener = preferred
        } else if let ephemeral = try? NWListener(using: params) {
            nwListener = ephemeral
        } else {
            onError?("Failed to create TCP host listener")
            return
        }

        nwListener.stateUpdateHandler = { [weak self, weak nwListener] state in
            guard let self else { return }
            switch state {
            case .ready:
                let actualPort = nwListener?.port?.rawValue ?? preferredPort
                self.boundPort = actualPort
                self.onReady?(actualPort)
            case let .failed(err):
                self.onError?(err.localizedDescription)
            default:
                break
            }
        }

        nwListener.newConnectionHandler = { [weak self] conn in
            guard let self else { return }
            let (host, port) = Self.extractEndpoint(conn.endpoint)
            let channel: ChannelKind = host.contains(":") ? .ipv6 : (host.hasPrefix("100.") ? .overlay : .lan)
            let session = DirectStreamClient(acceptedConnection: conn, remoteHost: host, remotePort: port, channelKind: channel)
            self.onNewSession?(session)
        }

        nwListener.start(queue: queue)
        self.listener = nwListener
    }

    public func stop() {
        listener?.cancel()
        listener = nil
        boundPort = 0
    }

    private static func extractEndpoint(_ endpoint: NWEndpoint) -> (String, UInt16) {
        if case let .hostPort(host, port) = endpoint {
            let cleanHost = "\(host)".split(separator: "%").first.map(String.init) ?? "peer"
            return (cleanHost, port.rawValue)
        }
        return ("peer", 0)
    }
}
