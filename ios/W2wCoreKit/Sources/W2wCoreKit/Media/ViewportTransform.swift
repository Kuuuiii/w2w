import CoreGraphics
import Foundation

// MARK: - Display Mode & Active Content Rect (aligned with Android & Desktop Canvas-First spec)

public enum DisplayMode: String, Codable, Equatable, Hashable, Sendable {
    /// Letterbox / pillarbox preserving 100% of the remote frame with zero cropping (default).
    case fit
    /// Center-crop filling the entire viewer container with zero black bars.
    case fill
}

public struct ActiveContentRect: Equatable, Sendable {
    public let left: CGFloat
    public let top: CGFloat
    public let right: CGFloat
    public let bottom: CGFloat

    public init(left: CGFloat = 0, top: CGFloat = 0, right: CGFloat = 1, bottom: CGFloat = 1) {
        self.left = left
        self.top = top
        self.right = right
        self.bottom = bottom
    }

    public var width: CGFloat { max(right - left, 0.0001) }
    public var height: CGFloat { max(bottom - top, 0.0001) }
    public var isFullFrame: Bool {
        left <= 0.0001 && top <= 0.0001 && right >= 0.9999 && bottom >= 0.9999
    }
}

public struct ViewportRect: Equatable, Sendable {
    public let containerWidth: CGFloat
    public let containerHeight: CGFloat
    public let videoWidth: CGFloat
    public let videoHeight: CGFloat
    public let displayMode: DisplayMode
    public let rotationDeg: UInt16
    public let zoom: CGFloat
    public let panX: CGFloat
    public let panY: CGFloat
    public let contentLeft: CGFloat
    public let contentTop: CGFloat
    public let contentWidth: CGFloat
    public let contentHeight: CGFloat
    public let activeContentRect: ActiveContentRect

    public var contentRight: CGFloat { contentLeft + contentWidth }
    public var contentBottom: CGFloat { contentTop + contentHeight }

    /// True if the rendered frame currently overflows the container horizontally or vertically,
    /// allowing two-finger / zoomed pan.
    public var canPan: Bool {
        contentWidth > containerWidth + 0.5 || contentHeight > containerHeight + 0.5
    }

    public var cgRect: CGRect {
        CGRect(x: contentLeft, y: contentTop, width: contentWidth, height: contentHeight)
    }
}

/// Pure, framework-independent viewport coordinate transform shared across iOS, iPadOS, and macOS tests.
/// Supports Fit (default), Fill, pinch zoom (`1.0...4.0`), clamped pan, rotation (`0/90/180/270`),
/// host `ActiveContentRect`, 12pt edge snap, and isotropic touchpad deltas.
public enum ViewportTransform {
    public static let minZoom: CGFloat = 1.0
    public static let maxZoom: CGFloat = 4.0
    public static let defaultEdgeSnapPt: CGFloat = 12.0

    public static func compute(
        containerWidth: CGFloat,
        containerHeight: CGFloat,
        videoWidth: CGFloat,
        videoHeight: CGFloat,
        mode: DisplayMode = .fit,
        zoom: CGFloat = 1.0,
        panX: CGFloat = 0.0,
        panY: CGFloat = 0.0,
        rotationDeg: UInt16 = 0,
        activeRect: ActiveContentRect = ActiveContentRect()
    ) -> ViewportRect {
        let cw = max(containerWidth, 1)
        let ch = max(containerHeight, 1)

        let normRot = normalizeRotation(rotationDeg)
        let rawVw = videoWidth > 0 ? videoWidth : cw
        let rawVh = videoHeight > 0 ? videoHeight : ch
        let (effVw, effVh) = (normRot == 90 || normRot == 270) ? (rawVh, rawVw) : (rawVw, rawVh)

        let scaleX = cw / effVw
        let scaleY = ch / effVh
        let baseScale: CGFloat = (mode == .fit) ? min(scaleX, scaleY) : max(scaleX, scaleY)
        let clampedZoom = min(max(zoom.isFinite ? zoom : 1.0, minZoom), maxZoom)
        let finalScale = baseScale * clampedZoom

        let contentW = max(effVw * finalScale, 1)
        let contentH = max(effVh * finalScale, 1)

        let maxPanX = max(0, (contentW - cw) * 0.5)
        let maxPanY = max(0, (contentH - ch) * 0.5)
        let clampedPanX = min(max(panX.isFinite ? panX : 0, -maxPanX), maxPanX)
        let clampedPanY = min(max(panY.isFinite ? panY : 0, -maxPanY), maxPanY)

        let contentLeft = (cw - contentW) * 0.5 + clampedPanX
        let contentTop = (ch - contentH) * 0.5 + clampedPanY

        return ViewportRect(
            containerWidth: cw,
            containerHeight: ch,
            videoWidth: effVw,
            videoHeight: effVh,
            displayMode: mode,
            rotationDeg: normRot,
            zoom: clampedZoom,
            panX: clampedPanX,
            panY: clampedPanY,
            contentLeft: contentLeft,
            contentTop: contentTop,
            contentWidth: contentW,
            contentHeight: contentH,
            activeContentRect: sanitizeActiveRect(activeRect)
        )
    }

    /// Map a local container point `(xPt, yPt)` to remote normalized coordinates `(0.0...1.0, 0.0...1.0)`.
    /// Returns `nil` when tapping deep inside letterbox/pillarbox black bars (beyond `edgeSnapPt`) while `!isDragActive`.
    public static func screenToRemote(
        viewport: ViewportRect,
        xPt: CGFloat,
        yPt: CGFloat,
        isDragActive: Bool,
        edgeSnapPt: CGFloat = 0
    ) -> (xNorm: Float, yNorm: Float)? {
        let snap = max(edgeSnapPt, 0)
        if !isDragActive && viewport.displayMode == .fit {
            if xPt < viewport.contentLeft - snap
                || xPt > viewport.contentRight + snap
                || yPt < viewport.contentTop - snap
                || yPt > viewport.contentBottom + snap {
                return nil
            }
        }

        let frameX = (xPt - viewport.contentLeft) / max(viewport.contentWidth, 1)
        let frameY = (yPt - viewport.contentTop) / max(viewport.contentHeight, 1)

        let ar = viewport.activeContentRect
        if !isDragActive && !ar.isFullFrame {
            let snapNormX = snap / max(viewport.contentWidth, 1)
            let snapNormY = snap / max(viewport.contentHeight, 1)
            if frameX < ar.left - snapNormX
                || frameX > ar.right + snapNormX
                || frameY < ar.top - snapNormY
                || frameY > ar.bottom + snapNormY {
                return nil
            }
        }

        let remoteX = min(max((frameX - ar.left) / ar.width, 0), 1)
        let remoteY = min(max((frameY - ar.top) / ar.height, 0), 1)
        return (Float(remoteX), Float(remoteY))
    }

    /// Map remote normalized coordinates `(0.0...1.0, 0.0...1.0)` back into container points.
    public static func remoteToScreen(
        viewport: ViewportRect,
        xNorm: Float,
        yNorm: Float
    ) -> CGPoint {
        let ar = viewport.activeContentRect
        let nx = min(max(CGFloat(xNorm), 0), 1)
        let ny = min(max(CGFloat(yNorm), 0), 1)
        let frameX = ar.left + nx * ar.width
        let frameY = ar.top + ny * ar.height
        let screenX = min(max(viewport.contentLeft + frameX * viewport.contentWidth, 0), viewport.containerWidth)
        let screenY = min(max(viewport.contentTop + frameY * viewport.contentHeight, 0), viewport.containerHeight)
        return CGPoint(x: screenX, y: screenY)
    }

    /// Convert isotropic touchpad drag delta in points to normalized remote cursor delta.
    public static func touchpadDeltaToNorm(
        viewport: ViewportRect,
        dxPt: CGFloat,
        dyPt: CGFloat,
        gain: CGFloat = 1.4
    ) -> (dxNorm: Float, dyNorm: Float) {
        let ar = viewport.activeContentRect
        let activeW = max(viewport.contentWidth * ar.width, 1)
        let activeH = max(viewport.contentHeight * ar.height, 1)
        return (Float((dxPt * gain) / activeW), Float((dyPt * gain) / activeH))
    }

    private static func normalizeRotation(_ deg: UInt16) -> UInt16 {
        let quadrant = (((Int(deg) % 360) + 45) / 90) % 4
        return UInt16(quadrant * 90)
    }

    private static func sanitizeActiveRect(_ rect: ActiveContentRect) -> ActiveContentRect {
        let l = min(max(rect.left, 0), 0.99)
        let t = min(max(rect.top, 0), 0.99)
        let r = min(max(rect.right, l + 0.01), 1)
        let b = min(max(rect.bottom, t + 0.01), 1)
        return ActiveContentRect(left: l, top: t, right: r, bottom: b)
    }
}

// MARK: - Privacy Mask Utilities (aligned with Android PrivacyMaskUtils)

public enum PrivacyMaskUtils {
    private static let ipv4EndpointRegex = try! NSRegularExpression(
        pattern: #"\b(?:\d{1,3}\.){3}\d{1,3}(?::\d{1,5})?\b"#
    )
    private static let bracketedIpv6Regex = try! NSRegularExpression(
        pattern: #"\[[0-9A-Fa-f:]+\](?::\d{1,5})?"#
    )
    private static let bareIpv6Regex = try! NSRegularExpression(
        pattern: #"(?<![0-9A-Fa-f:])(?:[0-9A-Fa-f]{0,4}:){2,7}[0-9A-Fa-f]{0,4}(?![0-9A-Fa-f:])"#
    )

    public static func maskIp(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        if trimmed.hasPrefix("[") {
            if let closeBracket = trimmed.firstIndex(of: "]") {
                let after = trimmed[trimmed.index(after: closeBracket)...]
                return after.hasPrefix(":") ? "[••••:••••]:•••••" : "[••••:••••]"
            }
            return "[••••:••••]"
        }
        let colonCount = trimmed.filter { $0 == ":" }.count
        if colonCount >= 2 {
            return "••••:••••"
        }
        if colonCount == 1 {
            return "•••.•••.•••.•••:•••••"
        }
        return "•••.•••.•••.•••"
    }

    public static func maskCode(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        if trimmed.hasPrefix(W2wProtocol.offlineSignalPrefix) {
            return "\(W2wProtocol.offlineSignalPrefix)••••••••••••"
        }
        return "••••••••••••"
    }

    public static func maskAddressesInText(_ text: String) -> String {
        var result = text
        let fullRange = { NSRange(result.startIndex..<result.endIndex, in: result) }

        // 1. Bracketed IPv6 endpoints
        let bracketMatches = bracketedIpv6Regex.matches(in: result, range: fullRange()).reversed()
        for match in bracketMatches {
            if let range = Range(match.range, in: result) {
                let token = String(result[range])
                result.replaceSubrange(range, with: maskIp(token))
            }
        }
        // 2. IPv4 / IPv4:port
        let v4Matches = ipv4EndpointRegex.matches(in: result, range: fullRange()).reversed()
        for match in v4Matches {
            if let range = Range(match.range, in: result) {
                let token = String(result[range])
                result.replaceSubrange(range, with: maskIp(token))
            }
        }
        // 3. Bare IPv6
        let v6Matches = bareIpv6Regex.matches(in: result, range: fullRange()).reversed()
        for match in v6Matches {
            if let range = Range(match.range, in: result) {
                result.replaceSubrange(range, with: "••••:••••")
            }
        }
        return result
    }

    public static func looksLikeIpOrEndpoint(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        let range = NSRange(trimmed.startIndex..<trimmed.endIndex, in: trimmed)
        if let m = ipv4EndpointRegex.firstMatch(in: trimmed, range: range), m.range == range { return true }
        if let m = bracketedIpv6Regex.firstMatch(in: trimmed, range: range), m.range == range { return true }
        if let m = bareIpv6Regex.firstMatch(in: trimmed, range: range), m.range == range { return true }
        return false
    }
}
