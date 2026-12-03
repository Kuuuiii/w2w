import Foundation
import SwiftUI
import UIKit
import W2wCoreKit

// MARK: - App Tabs & Control State Models

public enum MainTab: Int, Hashable {
    case home = 0
    case host = 1
    case viewer = 2
    case logs = 3
}

public enum ControllerConnectionState: Equatable {
    case disconnected
    case connecting
    case awaitingHostApproval
    case connected
}

public enum ControlInputMode: String, CaseIterable {
    case directTouch
    case touchpad
}

public struct IncomingAuthPrompt: Identifiable, Equatable {
    public let id = UUID()
    public let controllerName: String
    public let controllerPlatform: Platform
    public let sasCode: String
    public let remoteCaps: UInt32
}

// MARK: - Central Application State (Controller + Host + LAN Discovery)

@MainActor
public final class AppState: ObservableObject {
    // Navigation & global toggles
    @Published public var selectedTab: MainTab = .home
    @Published public var privacyMaskEnabled: Bool = false
    @Published public var language: AppLanguage = .system

    // Local identity & network summary
    public let localDeviceId: String
    public let localDeviceName: String
    public let pubkeyFp: String
    @Published public var localIps: [LocalNetworkInterfaceInfo] = []
    @Published public var discoveredPeers: [DiscoveredPeer] = []

    // Controller (Viewer) state
    @Published public var connState: ControllerConnectionState = .disconnected
    @Published public var remoteName: String = ""
    @Published public var remotePlatform: Platform = .windows
    @Published public var remoteChannelKind: ChannelKind = .lan
    @Published public var statusText: String = ""
    @Published public var sasCode: String = ""
    @Published public var rttMs: Int64 = -1
    @Published public var fps: Int = 0
    @Published public var videoWidth: Int = 1920
    @Published public var videoHeight: Int = 1080
    @Published public var videoRotationDeg: UInt16 = 0
    @Published public var activeContentRect: ActiveContentRect = ActiveContentRect()
    @Published public var activeCodec: VideoCodec = .h264
    @Published public var inputMode: ControlInputMode = .directTouch
    @Published public var audioEnabled: Bool = true
    @Published public var gamingModeEnabled: Bool = false
    @Published public var udpActive: Bool = false
    @Published public var jpegFallbackImage: UIImage? = nil
    @Published public var remoteCaps: UInt32 = 0

    // Host (Screen Sharing) state
    @Published public var hostArmed: Bool = false
    @Published public var hostPort: UInt16 = W2wProtocol.defaultSignalPort
    @Published public var hostOfflineCode: String = ""
    @Published public var broadcastActive: Bool = false
    @Published public var pendingAuthPrompt: IncomingAuthPrompt? = nil
    @Published public var hostConnectedControllerName: String? = nil

    // Media & networking engines
    public let videoDecoder = VideoToolboxDecoder()
    public let audioPlayer = LowLatencyAudioPlayer()
    public let hardwareInput = HardwareInputController()

    private let discoveryManager: LanDiscoveryManager
    private let hostListener = DirectStreamHostListener()
    private let broadcastIpc = BroadcastIpcServer()

    private var controllerTcp: DirectStreamClient?
    private var controllerUdp: GamingUdpClient?
    private var hostPendingSession: DirectStreamClient?
    private var hostActiveSession: DirectStreamClient?
    private var hostUdp: GamingUdpClient?

    private var frameCounter: Int = 0
    private var fpsTimer: Timer?
    private var hostSessionSas: String = ""

    public init() {
        let savedId = UserDefaults.standard.string(forKey: "w2w.device_id") ?? "ios-\(W2wProtocol.randomHex(byteCount: 6))"
        UserDefaults.standard.set(savedId, forKey: "w2w.device_id")
        self.localDeviceId = savedId
        self.localDeviceName = UIDevice.current.name
        self.pubkeyFp = W2wProtocol.randomHex(byteCount: 8)

        self.discoveryManager = LanDiscoveryManager(
            localDeviceId: savedId,
            localDeviceName: UIDevice.current.name,
            pubkeyFp: self.pubkeyFp
        )

        setupCallbacks()
        refreshLocalNetwork()
        discoveryManager.start()
        startFpsTimer()
    }

    public func tr(_ key: String, _ args: CVarArg...) -> String {
        let format = NSLocalizedString(key, tableName: "Localizable", bundle: language.bundle(), value: key, comment: "")
        return args.isEmpty ? format : String(format: format, arguments: args)
    }

    private func setupCallbacks() {
        discoveryManager.onPeersUpdated = { [weak self] peers in
            Task { @MainActor in
                self?.discoveredPeers = peers
            }
        }
        discoveryManager.onLog = { msg in
            AppLogger.shared.info("Discovery", msg)
        }

        videoDecoder.onJpegFrame = { [weak self] img in
            Task { @MainActor in
                self?.jpegFallbackImage = img
            }
        }
        videoDecoder.onRequestKeyframe = { [weak self] in
            Task { @MainActor in
                self?.controllerTcp?.sendControl(.requestKeyframe)
            }
        }

        hardwareInput.onKeyInput = { [weak self] hid, winVk, pressed, mods, activeCount, activeKeys in
            Task { @MainActor in
                self?.sendHardwareKey(hidUsage: hid, winVk: winVk, pressed: pressed, modifiers: mods, activeCount: activeCount, activeKeys: activeKeys)
            }
        }
        hardwareInput.onMouseRel = { [weak self] dx, dy, buttons, changed, wheelV, wheelH in
            Task { @MainActor in
                self?.sendHardwareMouseRel(dx: dx, dy: dy, buttonsMask: buttons, changedMask: changed, wheelV: wheelV, wheelH: wheelH)
            }
        }
        hardwareInput.onGamepadState = { [weak self] buttons, lt, rt, lx, ly, rx, ry in
            Task { @MainActor in
                self?.sendHardwareGamepad(buttons: buttons, lt: lt, rt: rt, lx: lx, ly: ly, rx: rx, ry: ry)
            }
        }

        broadcastIpc.onBroadcastStateChanged = { [weak self] active in
            Task { @MainActor in
                self?.broadcastActive = active
            }
        }
        broadcastIpc.onMediaFrame = { [weak self] frame in
            Task { @MainActor in
                self?.forwardHostMediaFrame(frame)
            }
        }
        broadcastIpc.onAudioFrame = { [weak self] frame in
            Task { @MainActor in
                self?.forwardHostAudioFrame(frame)
            }
        }
    }

    private func startFpsTimer() {
        fpsTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                self.fps = self.frameCounter
                self.frameCounter = 0
            }
        }
    }

    public func refreshLocalNetwork() {
        let scanned = LocalNetworkScanner.scanInterfaces()
        localIps = scanned
        let overlays = scanned.filter { $0.channelKind == .overlay }.map(\.address)
        discoveryManager.updateLocalHostState(signalPort: hostPort, hostReady: hostArmed, overlayIps: overlays)
        discoveryManager.refreshNow()
        if hostArmed {
            rebuildHostOfflineCode()
        }
    }

    // MARK: - Controller Connect Flow (LAN Peer, Direct IP/IPv6, or w2w1: Offline Code)

    public func connectToPeer(_ peer: DiscoveredPeer) {
        connectToEndpoint(
            host: peer.primaryIp,
            port: peer.signalPort,
            displayName: peer.deviceName,
            platform: peer.platform,
            channel: peer.channelKind
        )
    }

    public func connectFromInput(_ rawInput: String) {
        let trimmed = rawInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }

        if trimmed.hasPrefix(W2wProtocol.offlineSignalPrefix) {
            do {
                let signal = try OfflineSignalCodec.decodeSignal(trimmed)
                let candidates = signal.parsedSdpMin.candidates
                let sorted = candidates.sorted { candidatePriority($0.kind) < candidatePriority($1.kind) }
                guard let best = sorted.first else {
                    statusText = "No reachable IP candidates in offline code"
                    AppLogger.shared.error("Connect", statusText)
                    return
                }
                let ch: ChannelKind = best.kind == "overlay" ? .overlay : (best.kind == "ipv6" ? .ipv6 : .lan)
                let derivedSas = OfflineSignalCodec.computeSasCode(signal.sasNonce, W2wProtocol.randomHex(byteCount: 8))
                connectToEndpoint(
                    host: best.ip,
                    port: best.port,
                    displayName: signal.deviceName,
                    platform: signal.platform,
                    channel: ch,
                    explicitSas: derivedSas
                )
            } catch {
                statusText = error.localizedDescription
                AppLogger.shared.error("Connect", "Invalid offline code: \(error.localizedDescription)")
            }
            return
        }

        // Parse IPv4:port, [IPv6]:port, or bare IP
        let (host, port) = parseEndpoint(trimmed)
        let ch: ChannelKind = host.contains(":") ? .ipv6 : (host.hasPrefix("100.") ? .overlay : .lan)
        connectToEndpoint(host: host, port: port, displayName: "\(host):\(port)", platform: .windows, channel: ch)
    }

    public func connectToEndpoint(
        host: String,
        port: UInt16,
        displayName: String,
        platform: Platform,
        channel: ChannelKind,
        explicitSas: String? = nil
    ) {
        disconnectController()

        let sas = explicitSas ?? W2wProtocol.randomSas4()
        self.remoteName = displayName
        self.remotePlatform = platform
        self.remoteChannelKind = channel
        self.sasCode = sas
        self.connState = .connecting
        self.statusText = "TCP \(host):\(port)"
        self.selectedTab = .viewer
        self.jpegFallbackImage = nil
        self.udpActive = false
        self.gamingModeEnabled = false

        AppLogger.shared.info("Controller", "Connecting to \(displayName) at \(host):\(port) [\(channel.rawValue)] SAS=\(sas)")

        let client = DirectStreamClient(host: host, port: port, channelKind: channel)
        client.onConnected = { [weak self] in
            Task { @MainActor in
                guard let self else { return }
                self.connState = .awaitingHostApproval
                self.statusText = "Awaiting host approval (SAS \(sas))"
                self.controllerTcp?.sendControl(.authRequest(
                    controllerName: self.localDeviceName,
                    controllerPlatform: .ios,
                    sasCode: sas,
                    caps: W2wProtocol.localCapabilities
                ))
            }
        }
        client.onControlMessage = { [weak self] msg in
            Task { @MainActor in
                self?.handleControllerControlMessage(msg)
            }
        }
        client.onMediaFrame = { [weak self] frame in
            self?.handleIncomingVideoFrame(frame)
        }
        client.onAudioFrame = { [weak self] frame in
            self?.audioPlayer.enqueueAudioFrame(frame)
        }
        client.onRttUpdated = { [weak self] rtt in
            Task { @MainActor in
                self?.rttMs = rtt
            }
        }
        client.onDisconnected = { [weak self] reason in
            Task { @MainActor in
                guard let self, self.controllerTcp === client else { return }
                AppLogger.shared.warn("Controller", "Disconnected: \(reason)")
                self.statusText = reason
                self.disconnectController(resetStatus: false)
            }
        }

        self.controllerTcp = client
        client.start()
    }

    public func disconnectController(resetStatus: Bool = true) {
        controllerTcp?.sendControl(.disconnect(reason: "user_disconnect"))
        controllerTcp?.close()
        controllerTcp = nil
        controllerUdp?.close()
        controllerUdp = nil
        hardwareInput.stop()
        audioPlayer.stop()
        videoDecoder.reset()

        connState = .disconnected
        udpActive = false
        gamingModeEnabled = false
        rttMs = -1
        fps = 0
        jpegFallbackImage = nil
        if resetStatus {
            statusText = ""
        }
    }

    private func handleControllerControlMessage(_ msg: ControlMessage) {
        switch msg {
        case let .authDecision(accepted, reason, caps):
            if accepted {
                remoteCaps = caps
                connState = .connected
                statusText = "Connected"
                AppLogger.shared.info("Controller", "Host accepted session (caps=0x\(String(caps, radix: 16)))")

                hardwareInput.start()
                if audioEnabled && (caps & W2wProtocol.capAudio) != 0 {
                    audioPlayer.start(sampleRate: 48_000, channels: 2)
                    controllerTcp?.sendControl(.audioConfig(enabled: true, sampleRateHz: 48_000, channels: 2, codec: .adpcm, frameDurationMs: 10))
                }
                sendLocalDisplayCapabilities()
                controllerTcp?.sendControl(.requestKeyframe)
            } else {
                statusText = reason ?? "Host rejected connection"
                AppLogger.shared.warn("Controller", "Rejected: \(statusText)")
                disconnectController(resetStatus: false)
            }

        case let .displayInfo(width, height, rotationDeg, contentLeft, contentTop, contentRight, contentBottom):
            videoWidth = Int(width)
            videoHeight = Int(height)
            videoRotationDeg = rotationDeg
            activeContentRect = ActiveContentRect(
                left: CGFloat(contentLeft),
                top: CGFloat(contentTop),
                right: CGFloat(contentRight),
                bottom: CGFloat(contentBottom)
            )

        case let .gamingChannelAccept(udpPort, pubkeySec1B64, selectedCodec, acceptedFps, accepted):
            if accepted, udpPort > 0, let udp = controllerUdp, let hostIp = controllerTcp?.remoteHost {
                do {
                    try udp.configurePeer(host: hostIp, port: udpPort, peerPubkeySec1B64: pubkeySec1B64, sasCode: sasCode)
                    udp.startLoops()
                    let capturedUdp = udp
                    DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                        let reachable = capturedUdp.probeReachability(timeoutMs: 250)
                        Task { @MainActor in
                            guard let self else { return }
                            if reachable {
                                self.udpActive = true
                                self.gamingModeEnabled = true
                                self.activeCodec = selectedCodec
                                AppLogger.shared.info("GamingUDP", "UDP verified reachable on port \(udpPort) (\(selectedCodec.wireName) @ \(acceptedFps)fps)")
                            } else {
                                AppLogger.shared.warn("GamingUDP", "250ms UDP probe timed out; seamlessly falling back to TCP")
                                self.controllerUdp?.close()
                                self.controllerUdp = nil
                                self.udpActive = false
                                self.gamingModeEnabled = false
                            }
                        }
                    }
                } catch {
                    AppLogger.shared.error("GamingUDP", "Key derivation failed: \(error.localizedDescription)")
                    udp.close()
                    controllerUdp = nil
                }
            } else {
                AppLogger.shared.info("GamingUDP", "Host declined UDP Gaming channel; staying on TCP")
                controllerUdp?.close()
                controllerUdp = nil
                udpActive = false
                gamingModeEnabled = false
            }

        case let .disconnect(reason):
            statusText = reason
            disconnectController(resetStatus: false)

        default:
            break
        }
    }

    private func handleIncomingVideoFrame(_ frame: MediaFrame) {
        videoDecoder.enqueueFrame(frame)
        Task { @MainActor in
            self.frameCounter += 1
            if frame.header.width > 0 && frame.header.height > 0 {
                self.videoWidth = Int(frame.header.width)
                self.videoHeight = Int(frame.header.height)
            }
            self.videoRotationDeg = frame.header.rotationDeg
            self.activeCodec = frame.header.codec
        }
    }

    private func sendLocalDisplayCapabilities() {
        let bounds = UIScreen.main.nativeBounds
        let maxHz = UInt16(max(60, UIScreen.main.maximumFramesPerSecond))
        controllerTcp?.sendControl(.displayCapabilities(
            maxWidth: UInt16(min(Int(UInt16.max), Int(bounds.width))),
            maxHeight: UInt16(min(Int(UInt16.max), Int(bounds.height))),
            maxRefreshHz: maxHz,
            supportsHevc: true,
            supportsHdr10: true
        ))
    }

    // MARK: - Viewer Controls (Audio, Gaming UDP, Pointer, Keyboard, Android Nav)

    public func toggleAudio() {
        audioEnabled.toggle()
        audioPlayer.setMuted(!audioEnabled)
        if audioEnabled {
            audioPlayer.start(sampleRate: 48_000, channels: 2)
        }
        controllerTcp?.sendControl(.audioConfig(
            enabled: audioEnabled,
            sampleRateHz: 48_000,
            channels: 2,
            codec: .adpcm,
            frameDurationMs: 10
        ))
    }

    public func toggleGamingMode() {
        if gamingModeEnabled || udpActive {
            controllerUdp?.close()
            controllerUdp = nil
            udpActive = false
            gamingModeEnabled = false
            controllerTcp?.sendControl(.gamingModeConfig(enabled: false, targetFps: 60, targetBitrateKbps: 8000, preferredCodec: .h264))
            AppLogger.shared.info("GamingUDP", "Disabled Gaming UDP mode; returned to TCP")
            return
        }

        guard connState == .connected, (remoteCaps & W2wProtocol.capUdpMedia) != 0 else {
            AppLogger.shared.warn("GamingUDP", "Remote host does not advertise CAP_UDP_MEDIA")
            return
        }

        do {
            let isV6 = controllerTcp?.remoteHost.contains(":") == true
            let udp = try GamingUdpClient(isHost: false, bindIPv6: isV6)
            udp.onMediaFrame = { [weak self] frame in
                self?.handleIncomingVideoFrame(frame)
            }
            udp.onAudioFrame = { [weak self] frame in
                self?.audioPlayer.enqueueAudioFrame(frame)
            }
            udp.onRttUpdatedMs = { [weak self] rtt in
                Task { @MainActor in
                    self?.rttMs = rtt
                }
            }
            udp.onIdrRequested = { [weak self] in
                Task { @MainActor in
                    self?.controllerTcp?.sendControl(.requestKeyframe)
                }
            }
            self.controllerUdp = udp

            let maxHz = UInt16(min(240, max(60, UIScreen.main.maximumFramesPerSecond)))
            controllerTcp?.sendControl(.gamingChannelOffer(
                udpPort: udp.localPort,
                pubkeySec1B64: udp.localKeypair.publicKeySec1B64,
                preferredCodec: .hevc,
                targetFps: maxHz,
                targetBitrateKbps: 25_000,
                gamingMode: true
            ))
            AppLogger.shared.info("GamingUDP", "Sent GamingChannelOffer (localUdpPort=\(udp.localPort), targetFps=\(maxHz))")
        } catch {
            AppLogger.shared.error("GamingUDP", "Failed to bind local UDP socket: \(error.localizedDescription)")
        }
    }

    public func sendPointer(action: PointerAction, xNorm: Float, yNorm: Float, button: UInt8 = W2wProtocol.buttonLeft, deltaY: Float = 0) {
        let clampedX = min(max(xNorm, 0), 1)
        let clampedY = min(max(yNorm, 0), 1)
        if udpActive, let udp = controllerUdp, action != .scroll {
            let actionByte: UInt8 = switch action {
            case .move: 0
            case .down: 1
            case .up: 2
            case .scroll: 3
            }
            _ = udp.sendBinaryInput(.mouseAbs(
                inputSeq: UInt32.random(in: 1...UInt32.max),
                tsUsLow: UInt32(truncatingIfNeeded: udp.nowMonotonicUs()),
                xU16: UInt16((clampedX * 65535.0).rounded()),
                yU16: UInt16((clampedY * 65535.0).rounded()),
                action: actionByte,
                button: button,
                wheelV: Int16(clamping: Int((deltaY * 120.0).rounded()))
            ))
            return
        }
        controllerTcp?.sendControl(.pointerEvent(action: action, xNorm: clampedX, yNorm: clampedY, button: button, deltaY: deltaY))
    }

    public func sendKeyTap(keyCode: UInt32, modifiers: UInt8 = 0) {
        controllerTcp?.sendControl(.keyEvent(keyCode: keyCode, pressed: true, modifiers: modifiers))
        controllerTcp?.sendControl(.keyEvent(keyCode: keyCode, pressed: false, modifiers: modifiers))
    }

    public func sendAndroidNav(_ button: AndroidNavButton) {
        controllerTcp?.sendControl(.androidNavAction(action: button))
    }

    private func sendHardwareKey(hidUsage: UInt8, winVk: UInt32, pressed: Bool, modifiers: UInt8, activeCount: UInt8, activeKeys: [UInt8]) {
        guard connState == .connected else { return }
        if udpActive, let udp = controllerUdp {
            udp.sendKeyScan(hidUsage: hidUsage, pressed: pressed, modifiers: modifiers, activeCount: activeCount, activeKeys: activeKeys)
        } else if winVk > 0 {
            controllerTcp?.sendControl(.keyEvent(keyCode: winVk, pressed: pressed, modifiers: modifiers))
        }
    }

    private func sendHardwareMouseRel(dx: Int32, dy: Int32, buttonsMask: UInt8, changedMask: UInt8, wheelV: Int16, wheelH: Int16) {
        guard connState == .connected else { return }
        if udpActive, let udp = controllerUdp {
            udp.sendMouseRel(dx: dx, dy: dy, buttonsMask: buttonsMask, changedMask: changedMask, wheelV: wheelV, wheelH: wheelH)
        } else if wheelV != 0 {
            controllerTcp?.sendControl(.pointerEvent(action: .scroll, xNorm: 0.5, yNorm: 0.5, button: 0, deltaY: Float(wheelV) / 120.0))
        }
    }

    private func sendHardwareGamepad(buttons: UInt16, lt: UInt8, rt: UInt8, lx: Int16, ly: Int16, rx: Int16, ry: Int16) {
        guard connState == .connected, udpActive, let udp = controllerUdp else { return }
        udp.sendBinaryInput(.gamepadState(
            inputSeq: UInt32.random(in: 1...UInt32.max),
            tsUsLow: UInt32(truncatingIfNeeded: udp.nowMonotonicUs()),
            buttons: buttons,
            lt: lt,
            rt: rt,
            lx: lx,
            ly: ly,
            rx: rx,
            ry: ry
        ))
    }

    // MARK: - Host Mode (View-Only ReplayKit Broadcast + SAS Approval)

    public func startHostMode() {
        guard !hostArmed else { return }
        broadcastIpc.start()

        hostListener.onReady = { [weak self] boundPort in
            Task { @MainActor in
                guard let self else { return }
                self.hostPort = boundPort
                self.hostArmed = true
                let overlays = self.localIps.filter { $0.channelKind == .overlay }.map(\.address)
                self.discoveryManager.updateLocalHostState(signalPort: boundPort, hostReady: true, overlayIps: overlays)
                self.rebuildHostOfflineCode()
                AppLogger.shared.info("Host", "iOS Host listening on TCP port \(boundPort) (view-only broadcast mode)")
            }
        }
        hostListener.onNewSession = { [weak self] session in
            Task { @MainActor in
                self?.handleIncomingHostSession(session)
            }
        }
        hostListener.onError = { msg in
            AppLogger.shared.error("Host", msg)
        }
        hostListener.start(preferredPort: W2wProtocol.defaultSignalPort)
    }

    public func stopHostMode() {
        hostArmed = false
        hostListener.stop()
        broadcastIpc.stop()
        disconnectHostPeer()
        let overlays = localIps.filter { $0.channelKind == .overlay }.map(\.address)
        discoveryManager.updateLocalHostState(signalPort: W2wProtocol.defaultSignalPort, hostReady: false, overlayIps: overlays)
        hostOfflineCode = ""
        AppLogger.shared.info("Host", "Host mode stopped")
    }

    private func handleIncomingHostSession(_ session: DirectStreamClient) {
        hostPendingSession?.close()
        hostPendingSession = session

        session.onControlMessage = { [weak self] msg in
            Task { @MainActor in
                self?.handleHostControlMessage(msg, from: session)
            }
        }
        session.onDisconnected = { [weak self] reason in
            Task { @MainActor in
                guard let self else { return }
                if self.hostActiveSession === session {
                    AppLogger.shared.info("Host", "Controller disconnected: \(reason)")
                    self.disconnectHostPeer()
                } else if self.hostPendingSession === session {
                    self.hostPendingSession = nil
                    self.pendingAuthPrompt = nil
                }
            }
        }
        session.start()
    }

    private func handleHostControlMessage(_ msg: ControlMessage, from session: DirectStreamClient) {
        switch msg {
        case let .authRequest(controllerName, controllerPlatform, sasCode, caps):
            self.hostSessionSas = sasCode
            self.pendingAuthPrompt = IncomingAuthPrompt(
                controllerName: controllerName,
                controllerPlatform: controllerPlatform,
                sasCode: sasCode,
                remoteCaps: caps
            )

        case let .gamingChannelOffer(udpPort, pubkeySec1B64, preferredCodec, targetFps, _, _):
            guard session === hostActiveSession else { return }
            do {
                let isV6 = session.remoteHost.contains(":")
                let udp = try GamingUdpClient(isHost: true, bindIPv6: isV6)
                try udp.configurePeer(host: session.remoteHost, port: udpPort, peerPubkeySec1B64: pubkeySec1B64, sasCode: hostSessionSas)
                udp.startLoops()
                hostUdp?.close()
                hostUdp = udp
                session.sendControl(.gamingChannelAccept(
                    udpPort: udp.localPort,
                    pubkeySec1B64: udp.localKeypair.publicKeySec1B64,
                    selectedCodec: preferredCodec,
                    acceptedFps: min(targetFps, 60),
                    accepted: true
                ))
            } catch {
                session.sendControl(.gamingChannelAccept(udpPort: 0, pubkeySec1B64: "", selectedCodec: .h264, acceptedFps: 0, accepted: false))
            }

        case .disconnect:
            if session === hostActiveSession {
                disconnectHostPeer()
            }

        default:
            // Note: iOS sandbox forbids third-party global touch/key injection; input messages are safely ignored.
            break
        }
    }

    public func decideIncomingAuth(accept: Bool) {
        guard let prompt = pendingAuthPrompt, let session = hostPendingSession else { return }
        pendingAuthPrompt = nil
        hostPendingSession = nil

        if accept {
            hostActiveSession?.close()
            hostActiveSession = session
            hostConnectedControllerName = "\(prompt.controllerName) (\(prompt.controllerPlatform.rawValue))"
            session.sendControl(.authDecision(accepted: true, reason: nil, caps: W2wProtocol.localCapabilities))

            let native = UIScreen.main.nativeBounds
            session.sendControl(.displayInfo(
                width: UInt16(min(Int(UInt16.max), Int(native.width))),
                height: UInt16(min(Int(UInt16.max), Int(native.height))),
                rotationDeg: 0
            ))
            AppLogger.shared.info("Host", "Accepted controller '\(prompt.controllerName)' (SAS \(prompt.sasCode))")
        } else {
            session.sendControl(.authDecision(accepted: false, reason: "user_rejected", caps: 0))
            session.close()
            AppLogger.shared.info("Host", "Rejected controller '\(prompt.controllerName)'")
        }
    }

    public func disconnectHostPeer() {
        hostActiveSession?.sendControl(.disconnect(reason: "host_ended_session"))
        hostActiveSession?.close()
        hostActiveSession = nil
        hostUdp?.close()
        hostUdp = nil
        hostConnectedControllerName = nil
        pendingAuthPrompt = nil
    }

    private func forwardHostMediaFrame(_ frame: MediaFrame) {
        if let udp = hostUdp, udp.isActiveAndVerified {
            udp.sendMediaFrame(frame)
        } else {
            hostActiveSession?.sendMediaFrame(frame)
        }
    }

    private func forwardHostAudioFrame(_ frame: AudioFrame) {
        if let udp = hostUdp, udp.isActiveAndVerified {
            udp.sendAudioFrame(frame)
        } else {
            hostActiveSession?.sendAudioFrame(frame)
        }
    }

    private func rebuildHostOfflineCode() {
        let candidates: [IceCandidateInfo] = localIps.map { iface in
            let kind = switch iface.channelKind {
            case .overlay: "overlay"
            case .ipv6: "ipv6"
            default: "lan"
            }
            return IceCandidateInfo(ip: iface.address, port: hostPort, kind: kind, transport: "tcp")
        }
        let sdpMin = SdpMin(candidates: candidates)
        let sdpJson = (try? JSONEncoder().encode(sdpMin)).flatMap { String(data: $0, encoding: .utf8) } ?? "{}"
        let signal = CompactSignal(
            role: .offer,
            sessionId: W2wProtocol.randomHex(byteCount: 6),
            deviceName: localDeviceName,
            platform: .ios,
            sasNonce: W2wProtocol.randomHex(byteCount: 8),
            sdpOrOffer: sdpJson
        )
        hostOfflineCode = (try? OfflineSignalCodec.encodeSignal(signal)) ?? ""
    }

    // MARK: - Helpers

    private func candidatePriority(_ kind: String) -> Int {
        switch kind.lowercased() {
        case "overlay": return 0
        case "lan": return 1
        case "ipv6": return 2
        default: return 3
        }
    }

    private func parseEndpoint(_ raw: String) -> (String, UInt16) {
        if raw.hasPrefix("[") {
            if let closeIdx = raw.firstIndex(of: "]") {
                let host = String(raw[raw.index(after: raw.startIndex)..<closeIdx])
                let after = raw[raw.index(after: closeIdx)...]
                if after.hasPrefix(":"), let port = UInt16(after.dropFirst()) {
                    return (host, port)
                }
                return (host, W2wProtocol.defaultSignalPort)
            }
        }
        let colonCount = raw.filter { $0 == ":" }.count
        if colonCount == 1, let idx = raw.lastIndex(of: ":"), let port = UInt16(raw[raw.index(after: idx)...]) {
            return (String(raw[..<idx]), port)
        }
        return (raw, W2wProtocol.defaultSignalPort)
    }
}
