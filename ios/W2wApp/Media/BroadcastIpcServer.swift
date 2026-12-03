import Darwin
import Foundation
import W2wCoreKit

/// Shared App Group IPC constants used by both `W2wApp` (Host receiver) and `W2wBroadcastExtension` (ReplayKit encoder).
public enum BroadcastIpcConstants {
    public static let appGroupIdentifier = "group.com.w2w.app.shared"
    public static let socketFileName = "w2w_broadcast.sock"

    public static func socketPath() -> String? {
        guard let container = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: appGroupIdentifier) else {
            return nil
        }
        return container.appendingPathComponent(socketFileName).path
    }
}

/// App Group Unix Domain Socket server running inside the main Host app to receive encoded
/// `"W2"` video frames and `"WA"` audio frames streamed in real time from `W2wBroadcastExtension`.
public final class BroadcastIpcServer: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.w2w.broadcast-ipc-server", qos: .userInteractive)
    private var listenFd: Int32 = -1
    private var clientFd: Int32 = -1
    private var acceptSource: DispatchSourceRead?
    private var running: Bool = false

    public var onMediaFrame: ((MediaFrame) -> Void)?
    public var onAudioFrame: ((AudioFrame) -> Void)?
    public var onBroadcastStateChanged: ((Bool) -> Void)?

    public init() {}

    deinit {
        stop()
    }

    public func start() {
        queue.async { [weak self] in
            guard let self, !self.running else { return }
            guard let sockPath = BroadcastIpcConstants.socketPath() else {
                AppLogger.shared.warn("BroadcastIPC", "App Group container unavailable; ReplayKit IPC disabled")
                return
            }

            unlink(sockPath)
            let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            guard fd >= 0 else { return }

            var addr = sockaddr_un()
            addr.sun_family = sa_family_t(AF_UNIX)
            let pathBytes = Array(sockPath.utf8)
            let maxLen = MemoryLayout.size(ofValue: addr.sun_path) - 1
            guard pathBytes.count <= maxLen else {
                Darwin.close(fd)
                return
            }
            withUnsafeMutablePointer(to: &addr.sun_path) { ptr in
                ptr.withMemoryRebound(to: UInt8.self, capacity: maxLen + 1) { dst in
                    for i in 0..<pathBytes.count { dst[i] = pathBytes[i] }
                    dst[pathBytes.count] = 0
                }
            }

            let bindRes = withUnsafePointer(to: &addr) { ptr in
                ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                    Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_un>.size))
                }
            }
            guard bindRes == 0, Darwin.listen(fd, 2) == 0 else {
                Darwin.close(fd)
                return
            }

            self.listenFd = fd
            self.running = true

            let src = DispatchSource.makeReadSource(fileDescriptor: fd, queue: self.queue)
            src.setEventHandler { [weak self] in
                self?.acceptExtensionClient()
            }
            src.resume()
            self.acceptSource = src
            AppLogger.shared.info("BroadcastIPC", "App Group IPC listener ready for ReplayKit extension")
        }
    }

    public func stop() {
        queue.async { [weak self] in
            guard let self else { return }
            self.running = false
            self.acceptSource?.cancel()
            self.acceptSource = nil
            if self.clientFd >= 0 {
                Darwin.close(self.clientFd)
                self.clientFd = -1
            }
            if self.listenFd >= 0 {
                Darwin.close(self.listenFd)
                self.listenFd = -1
            }
            self.onBroadcastStateChanged?(false)
        }
    }

    private func acceptExtensionClient() {
        let accepted = Darwin.accept(listenFd, nil, nil)
        guard accepted >= 0 else { return }
        if clientFd >= 0 {
            Darwin.close(clientFd)
        }
        clientFd = accepted
        onBroadcastStateChanged?(true)
        AppLogger.shared.info("BroadcastIPC", "ReplayKit broadcast extension connected")

        DispatchQueue.global(qos: .userInteractive).async { [weak self] in
            self?.readExtensionStream(fd: accepted)
        }
    }

    private func readExtensionStream(fd: Int32) {
        defer {
            Darwin.close(fd)
            queue.async { [weak self] in
                if self?.clientFd == fd {
                    self?.clientFd = -1
                    self?.onBroadcastStateChanged?(false)
                }
            }
            AppLogger.shared.info("BroadcastIPC", "ReplayKit broadcast extension disconnected")
        }

        var magic = [UInt8](repeating: 0, count: 2)
        while readExact(fd: fd, into: &magic, count: 2) {
            if magic == W2wProtocol.mediaFrameMagic {
                var rest = [UInt8](repeating: 0, count: W2wProtocol.mediaFrameHeaderLen - 2)
                guard readExact(fd: fd, into: &rest, count: rest.count) else { break }
                var hdrBytes = Data(magic)
                hdrBytes.append(contentsOf: rest)
                guard let header = try? MediaFrameHeader.decode(hdrBytes) else { break }
                var payload = [UInt8](repeating: 0, count: Int(header.payloadLen))
                if header.payloadLen > 0 {
                    guard readExact(fd: fd, into: &payload, count: payload.count) else { break }
                }
                onMediaFrame?(MediaFrame(header: header, payload: Data(payload)))
            } else if magic == W2wProtocol.audioFrameMagic {
                var rest = [UInt8](repeating: 0, count: W2wProtocol.audioFrameHeaderLen - 2)
                guard readExact(fd: fd, into: &rest, count: rest.count) else { break }
                var hdrBytes = Data(magic)
                hdrBytes.append(contentsOf: rest)
                guard let header = try? AudioFrameHeader.decode(hdrBytes) else { break }
                var payload = [UInt8](repeating: 0, count: Int(header.payloadLen))
                if header.payloadLen > 0 {
                    guard readExact(fd: fd, into: &payload, count: payload.count) else { break }
                }
                onAudioFrame?(AudioFrame(header: header, payload: Data(payload)))
            } else {
                break
            }
        }
    }

    private func readExact(fd: Int32, into buf: inout [UInt8], count: Int) -> Bool {
        var total = 0
        while total < count {
            let n = buf.withUnsafeMutableBytes { raw -> Int in
                guard let base = raw.baseAddress else { return -1 }
                return Darwin.read(fd, base.advanced(by: total), count - total)
            }
            if n <= 0 { return false }
            total += n
        }
        return true
    }
}
