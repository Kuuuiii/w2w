import Darwin
import Foundation
import Network

// MARK: - Discovered Peer Model & Network Interface Scanner

public struct DiscoveredPeer: Identifiable, Equatable, Sendable {
    public var id: String { deviceId }
    public let deviceId: String
    public let deviceName: String
    public let platform: Platform
    public let primaryIp: String
    public let signalPort: UInt16
    public let hostReady: Bool
    public let overlayIps: [String]
    public let pubkeyFp: String
    public let channelKind: ChannelKind
    public let lastSeen: Date

    public init(
        deviceId: String,
        deviceName: String,
        platform: Platform,
        primaryIp: String,
        signalPort: UInt16,
        hostReady: Bool,
        overlayIps: [String],
        pubkeyFp: String,
        channelKind: ChannelKind,
        lastSeen: Date = Date()
    ) {
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.platform = platform
        self.primaryIp = primaryIp
        self.signalPort = signalPort
        self.hostReady = hostReady
        self.overlayIps = overlayIps
        self.pubkeyFp = pubkeyFp
        self.channelKind = channelKind
        self.lastSeen = lastSeen
    }
}

public struct LocalNetworkInterfaceInfo: Equatable, Sendable {
    public let name: String
    public let address: String
    public let broadcast: String?
    public let channelKind: ChannelKind
}

public enum LocalNetworkScanner {
    /// Classify a local IP address & interface name into Overlay / LAN / IPv6 / Cellular.
    public static func classify(interfaceName: String, address: String) -> ChannelKind {
        let lowerIf = interfaceName.lowercased()
        let lowerAddr = address.lowercased()
        if lowerAddr.hasPrefix("fd7a:115c:a1e0:") {
            return .overlay
        }
        if lowerAddr.hasPrefix("100.") {
            let parts = lowerAddr.split(separator: ".")
            if parts.count == 4, let second = Int(parts[1]), (64...127).contains(second) {
                return .overlay
            }
        }
        if lowerIf.hasPrefix("pdp_ip") || lowerIf.hasPrefix("rmnet") {
            return .cellular
        }
        if lowerIf.hasPrefix("utun") || lowerIf.hasPrefix("tun") || lowerIf.hasPrefix("wg") {
            return .overlay
        }
        if lowerAddr.contains(":") {
            return .ipv6
        }
        return .lan
    }

    /// Enumerate active non-loopback IPv4/IPv6 addresses via `getifaddrs`.
    public static func scanInterfaces() -> [LocalNetworkInterfaceInfo] {
        var results: [LocalNetworkInterfaceInfo] = []
        var ifaddrPtr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddrPtr) == 0, let first = ifaddrPtr else {
            return results
        }
        defer { freeifaddrs(ifaddrPtr) }

        var cursor: UnsafeMutablePointer<ifaddrs>? = first
        while let current = cursor {
            defer { cursor = current.pointee.ifa_next }
            let flags = Int32(current.pointee.ifa_flags)
            guard (flags & IFF_UP) != 0, (flags & IFF_LOOPBACK) == 0 else { continue }
            guard let addr = current.pointee.ifa_addr else { continue }
            let family = Int32(addr.pointee.sa_family)
            guard family == AF_INET || family == AF_INET6 else { continue }

            let name = String(cString: current.pointee.ifa_name)
            var hostBuf = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            let saLen = socklen_t(addr.pointee.sa_len)
            guard getnameinfo(addr, saLen, &hostBuf, socklen_t(hostBuf.count), nil, 0, NI_NUMERICHOST) == 0 else {
                continue
            }
            let rawIp = String(cString: hostBuf).split(separator: "%").first.map(String.init) ?? ""
            if rawIp.isEmpty || rawIp.lowercased().hasPrefix("fe80:") || rawIp.hasPrefix("169.254.") {
                continue
            }

            var bcastStr: String? = nil
            if family == AF_INET, let dst = current.pointee.ifa_dstaddr, (flags & IFF_BROADCAST) != 0 {
                var bcastBuf = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                if getnameinfo(dst, socklen_t(dst.pointee.sa_len), &bcastBuf, socklen_t(bcastBuf.count), nil, 0, NI_NUMERICHOST) == 0 {
                    let s = String(cString: bcastBuf)
                    if !s.isEmpty && s != "0.0.0.0" { bcastStr = s }
                }
            }

            let kind = classify(interfaceName: name, address: rawIp)
            results.append(LocalNetworkInterfaceInfo(name: name, address: rawIp, broadcast: bcastStr, channelKind: kind))
        }
        return results
    }

    public static func localOverlayIps() -> [String] {
        scanInterfaces().filter { $0.channelKind == .overlay }.map(\.address)
    }

    public static func localLanIpv4s() -> [String] {
        scanInterfaces().filter { $0.channelKind == .lan && !$0.address.contains(":") }.map(\.address)
    }
}

// MARK: - UDP 47820 LAN Discovery Manager (Network.framework + BSD Multicast/Broadcast)

/// Automatic UDP 47820 LAN peer discovery and 2-second JSON beacon broadcaster
/// fully wire-compatible with Windows, Linux, macOS, and Android `LanBeacon`.
public final class LanDiscoveryManager: @unchecked Sendable {
    public let localDeviceId: String
    public let localDeviceName: String
    public let pubkeyFp: String

    private let queue = DispatchQueue(label: "com.w2w.lan-discovery", qos: .utility)
    private var listener: NWListener?
    private var activeConnections: [NWConnection] = []
    private var broadcastTimer: DispatchSourceTimer?
    private var peerMap: [String: DiscoveredPeer] = [:]

    private let stateLock = NSLock()
    private var currentSignalPort: UInt16 = W2wProtocol.defaultSignalPort
    private var currentHostReady: Bool = false
    private var currentOverlayIps: [String] = []
    private var isRunning: Bool = false

    public var onPeersUpdated: (([DiscoveredPeer]) -> Void)?
    public var onLog: ((String) -> Void)?

    public init(
        localDeviceId: String,
        localDeviceName: String,
        pubkeyFp: String
    ) {
        self.localDeviceId = localDeviceId
        self.localDeviceName = localDeviceName
        self.pubkeyFp = pubkeyFp
    }

    deinit {
        stop()
    }

    public func updateLocalHostState(signalPort: UInt16, hostReady: Bool, overlayIps: [String]) {
        stateLock.lock()
        currentSignalPort = signalPort
        currentHostReady = hostReady
        currentOverlayIps = overlayIps
        stateLock.unlock()
    }

    public func start() {
        queue.async { [weak self] in
            guard let self, !self.isRunning else { return }
            self.isRunning = true
            self.startUdpListener()
            self.startBeaconTimer()
        }
    }

    public func stop() {
        queue.async { [weak self] in
            guard let self else { return }
            self.isRunning = false
            self.broadcastTimer?.cancel()
            self.broadcastTimer = nil
            self.listener?.cancel()
            self.listener = nil
            for conn in self.activeConnections {
                conn.cancel()
            }
            self.activeConnections.removeAll()
        }
    }

    public func refreshNow() {
        queue.async { [weak self] in
            self?.sendBeaconBurst()
            self?.pruneStalePeers()
        }
    }

    private func startUdpListener() {
        guard let port = NWEndpoint.Port(rawValue: W2wProtocol.lanDiscoveryPort) else { return }
        let params = NWParameters.udp
        params.allowLocalEndpointReuse = true

        do {
            let udpListener = try NWListener(using: params, on: port)
            udpListener.newConnectionHandler = { [weak self] conn in
                self?.handleIncomingUdpConnection(conn)
            }
            udpListener.stateUpdateHandler = { [weak self] state in
                switch state {
                case .ready:
                    self?.onLog?("LAN discovery UDP listener ready on port \(W2wProtocol.lanDiscoveryPort)")
                case let .failed(err):
                    self?.onLog?("LAN discovery listener failed: \(err.localizedDescription)")
                default:
                    break
                }
            }
            udpListener.start(queue: queue)
            self.listener = udpListener
        } catch {
            onLog?("Failed to bind LAN discovery port \(W2wProtocol.lanDiscoveryPort): \(error.localizedDescription)")
        }
    }

    private func handleIncomingUdpConnection(_ connection: NWConnection) {
        activeConnections.append(connection)
        connection.stateUpdateHandler = { [weak self, weak connection] state in
            if case .cancelled = state, let conn = connection {
                self?.activeConnections.removeAll { $0 === conn }
            } else if case .failed = state, let conn = connection {
                conn.cancel()
                self?.activeConnections.removeAll { $0 === conn }
            }
        }
        connection.start(queue: queue)
        receiveNextMessage(on: connection)
    }

    private func receiveNextMessage(on connection: NWConnection) {
        connection.receiveMessage { [weak self] content, _, _, error in
            guard let self, self.isRunning else { return }
            if let data = content, !data.isEmpty {
                let senderIp = Self.extractHostIp(from: connection.endpoint)
                self.handleBeaconDatagram(data, senderIp: senderIp)
            }
            if error == nil {
                self.receiveNextMessage(on: connection)
            } else {
                connection.cancel()
            }
        }
    }

    private func handleBeaconDatagram(_ data: Data, senderIp: String?) {
        guard let beacon = try? JSONDecoder().decode(LanBeacon.self, from: data) else { return }
        guard beacon.deviceId != localDeviceId else { return }
        guard let rawSender = senderIp, !rawSender.isEmpty else { return }

        stateLock.lock()
        let localOverlays = currentOverlayIps
        stateLock.unlock()

        let preferredOverlay = beacon.overlayIps.first
        let channel: ChannelKind
        let targetIp: String
        if let overlay = preferredOverlay, !localOverlays.isEmpty {
            channel = .overlay
            targetIp = overlay
        } else if rawSender.contains(":") {
            channel = .ipv6
            targetIp = rawSender
        } else {
            channel = .lan
            targetIp = rawSender
        }

        let isNew = peerMap[beacon.deviceId] == nil
        peerMap[beacon.deviceId] = DiscoveredPeer(
            deviceId: beacon.deviceId,
            deviceName: beacon.deviceName,
            platform: beacon.platform,
            primaryIp: targetIp,
            signalPort: beacon.signalPort,
            hostReady: beacon.hostReady,
            overlayIps: beacon.overlayIps,
            pubkeyFp: beacon.pubkeyFp ?? "",
            channelKind: channel,
            lastSeen: Date()
        )
        if isNew {
            onLog?("Discovered peer '\(beacon.deviceName)' (\(beacon.platform.rawValue)) at \(targetIp):\(beacon.signalPort) [\(channel.rawValue)]")
        }
        publishSortedPeers()
    }

    private func startBeaconTimer() {
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now(), repeating: .seconds(2))
        timer.setEventHandler { [weak self] in
            self?.sendBeaconBurst()
            self?.pruneStalePeers()
        }
        timer.resume()
        self.broadcastTimer = timer
    }

    private func sendBeaconBurst() {
        stateLock.lock()
        let port = currentSignalPort
        let ready = currentHostReady
        let overlays = currentOverlayIps
        stateLock.unlock()

        let beacon = LanBeacon(
            deviceId: localDeviceId,
            deviceName: localDeviceName,
            platform: .current,
            signalPort: port,
            hostReady: ready,
            overlayIps: overlays,
            pubkeyFp: pubkeyFp
        )
        guard let payload = try? JSONEncoder().encode(beacon) else { return }

        var destinations = Set<String>([
            "255.255.255.255",
            W2wProtocol.lanMulticastAddrV4,
        ])
        for iface in LocalNetworkScanner.scanInterfaces() {
            if let bcast = iface.broadcast {
                destinations.insert(bcast)
            }
        }

        // Send via ephemeral BSD UDP broadcast socket for universal subnet + multicast reachability
        let fd = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP)
        guard fd >= 0 else { return }
        defer { Darwin.close(fd) }

        var yes: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_BROADCAST, &yes, socklen_t(MemoryLayout<Int32>.size))

        for dest in destinations {
            var addr = sockaddr_in()
            addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
            addr.sin_family = sa_family_t(AF_INET)
            addr.sin_port = W2wProtocol.lanDiscoveryPort.bigEndian
            guard inet_pton(AF_INET, dest, &addr.sin_addr) == 1 else { continue }

            payload.withUnsafeBytes { rawBuf in
                guard let base = rawBuf.baseAddress else { return }
                withUnsafePointer(to: &addr) { addrPtr in
                    addrPtr.withMemoryRebound(to: sockaddr.self, capacity: 1) { saPtr in
                        _ = sendto(fd, base, payload.count, 0, saPtr, socklen_t(MemoryLayout<sockaddr_in>.size))
                    }
                }
            }
        }
    }

    private func pruneStalePeers() {
        let cutoff = Date().addingTimeInterval(-8.0)
        let prevCount = peerMap.count
        peerMap = peerMap.filter { $0.value.lastSeen >= cutoff }
        if peerMap.count != prevCount {
            publishSortedPeers()
        }
    }

    private func publishSortedPeers() {
        let sorted = peerMap.values.sorted { lhs, rhs in
            if lhs.hostReady != rhs.hostReady { return lhs.hostReady && !rhs.hostReady }
            if lhs.channelKind != rhs.channelKind { return lhs.channelKind < rhs.channelKind }
            return lhs.deviceName.localizedCaseInsensitiveCompare(rhs.deviceName) == .orderedAscending
        }
        onPeersUpdated?(sorted)
    }

    private static func extractHostIp(from endpoint: NWEndpoint) -> String? {
        if case let .hostPort(host, _) = endpoint {
            let raw = "\(host)"
            return raw.split(separator: "%").first.map(String.init)
        }
        return nil
    }
}
