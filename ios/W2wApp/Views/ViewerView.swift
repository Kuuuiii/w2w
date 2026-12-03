import AVFoundation
import SwiftUI
import UIKit
import W2wCoreKit

/// Canvas-First immersive remote viewer strictly implementing the cross-platform viewport contract:
/// - Pure `#000000` full-glass background (zero gray bars, hidden status bar & auto-dimming Home Indicator)
/// - Landscape `FIT` avoids ONLY horizontal Dynamic Island / Notch insets (0 vertical padding!)
/// - Hardware `AVSampleBufferDisplayLayer` zero-copy rendering + JPEG fallback
/// - Direct Touch + Trackpad mode + Pinch-to-Zoom (1..4×) & Two-Finger Pan + 12pt Edge Snap
/// - Draggable translucent floating pill (snaps to left/right edge, dims after 3s idle)
/// - Single-row compact Top HUD auto-collapsing 2.5s after connect + collapsible Quick-Key toolbar
struct ViewerView: View {
    @EnvironmentObject private var appState: AppState

    @State private var displayMode: DisplayMode = .fit
    @State private var zoom: CGFloat = 1.0
    @State private var panX: CGFloat = 0.0
    @State private var panY: CGFloat = 0.0
    @State private var hudExpanded: Bool = true
    @State private var userInteractedWithHud: Bool = false
    @State private var showConnectHint: Bool = false
    @State private var showToolbar: Bool = false
    @State private var showTextInput: Bool = false
    @State private var textDraft: String = ""

    // Trackpad virtual cursor in normalized remote space
    @State private var cursorXNorm: Float = 0.5
    @State private var cursorYNorm: Float = 0.5

    var body: some View {
        GeometryReader { rootGeo in
            let isLandscape = rootGeo.size.width > rootGeo.size.height
            let leftInset = (displayMode == .fill) ? 0 : (isLandscape ? rootGeo.safeAreaInsets.leading : 0)
            let rightInset = (displayMode == .fill) ? 0 : (isLandscape ? rootGeo.safeAreaInsets.trailing : 0)
            let topInset = (displayMode == .fill || isLandscape) ? 0 : rootGeo.safeAreaInsets.top
            let bottomInset = (displayMode == .fill || isLandscape) ? 0 : rootGeo.safeAreaInsets.bottom

            let stageW = max(1, rootGeo.size.width - leftInset - rightInset)
            let stageH = max(1, rootGeo.size.height - topInset - bottomInset)
            let viewport = ViewportTransform.compute(
                containerWidth: stageW,
                containerHeight: stageH,
                videoWidth: CGFloat(appState.videoWidth),
                videoHeight: CGFloat(appState.videoHeight),
                mode: displayMode,
                zoom: zoom,
                panX: panX,
                panY: panY,
                rotationDeg: appState.videoRotationDeg,
                activeRect: appState.activeContentRect
            )

            // Layer 0: Pure black full-glass stage
            ZStack {
                Color.black.ignoresSafeArea()

                // Layer 1: Cutout-safe video stage (0 vertical margin in landscape FIT!)
                ZStack {
                    if let jpeg = appState.jpegFallbackImage, appState.activeCodec == .jpeg {
                        Image(uiImage: jpeg)
                            .resizable()
                            .frame(width: viewport.contentWidth, height: viewport.contentHeight)
                            .position(
                                x: viewport.contentLeft + viewport.contentWidth * 0.5,
                                y: viewport.contentTop + viewport.contentHeight * 0.5
                            )
                    } else {
                        SampleBufferCanvasView(
                            displayLayer: appState.videoDecoder.displayLayer,
                            contentRect: viewport.cgRect
                        )
                    }

                    // Touchpad virtual cursor overlay
                    if appState.inputMode == .touchpad && appState.connState == .connected {
                        let cursorPt = ViewportTransform.remoteToScreen(
                            viewport: viewport,
                            xNorm: cursorXNorm,
                            yNorm: cursorYNorm
                        )
                        Circle()
                            .fill(Color.white.opacity(0.9))
                            .overlay(Circle().stroke(Color.blue, lineWidth: 2))
                            .frame(width: 14, height: 14)
                            .position(cursorPt)
                            .allowsHitTesting(false)
                    }

                    // Interactive Direct Touch / Trackpad + Pinch-Zoom & 2-Finger Pan surface
                    if appState.connState == .connected {
                        ViewerGestureOverlay(
                            viewport: viewport,
                            inputMode: appState.inputMode,
                            edgeSnapPt: ViewportTransform.defaultEdgeSnapPt,
                            onPointer: { action, nx, ny, button, dy in
                                appState.sendPointer(action: action, xNorm: nx, yNorm: ny, button: button, deltaY: dy)
                            },
                            onTouchpadMove: { dxPt, dyPt in
                                let (dnx, dny) = ViewportTransform.touchpadDeltaToNorm(viewport: viewport, dxPt: dxPt, dyPt: dyPt)
                                cursorXNorm = min(max(cursorXNorm + dnx, 0), 1)
                                cursorYNorm = min(max(cursorYNorm + dny, 0), 1)
                                appState.sendPointer(action: .move, xNorm: cursorXNorm, yNorm: cursorYNorm)
                            },
                            onTouchpadTap: { button in
                                appState.sendPointer(action: .down, xNorm: cursorXNorm, yNorm: cursorYNorm, button: button)
                                appState.sendPointer(action: .up, xNorm: cursorXNorm, yNorm: cursorYNorm, button: button)
                            },
                            onZoomPanChanged: { newZoom, newPanX, newPanY in
                                zoom = min(max(newZoom, ViewportTransform.minZoom), ViewportTransform.maxZoom)
                                panX = newPanX
                                panY = newPanY
                            }
                        )
                    }
                }
                .frame(width: stageW, height: stageH)
                .clipped()
                .position(x: leftInset + stageW * 0.5, y: topInset + stageH * 0.5)

                // Layer 2: Click-outside scrim when Top HUD is expanded
                if appState.connState == .connected && hudExpanded {
                    Color.clear
                        .contentShape(Rectangle())
                        .onTapGesture {
                            userInteractedWithHud = true
                            withAnimation(.easeInOut(duration: 0.2)) {
                                hudExpanded = false
                            }
                        }
                }

                // Layer 3: Compact Top HUD OR Draggable Floating Pill
                if appState.connState != .connected || hudExpanded {
                    VStack {
                        ViewerTopHudBar(
                            displayMode: $displayMode,
                            zoom: $zoom,
                            panX: $panX,
                            panY: $panY,
                            showToolbar: $showToolbar,
                            canCollapse: appState.connState == .connected,
                            onInteract: { userInteractedWithHud = true },
                            onCollapse: {
                                userInteractedWithHud = true
                                withAnimation(.easeInOut(duration: 0.2)) {
                                    hudExpanded = false
                                }
                            }
                        )
                        .padding(.horizontal, max(leftInset, rightInset, 8))
                        .padding(.top, isLandscape ? 6 : max(rootGeo.safeAreaInsets.top, 8))
                        Spacer()
                    }
                } else {
                    DraggableFloatingPill(containerSize: rootGeo.size) {
                        userInteractedWithHud = true
                        withAnimation(.easeInOut(duration: 0.2)) {
                            hudExpanded = true
                        }
                    }
                }

                // Brief connect hint pill
                if showConnectHint && appState.connState == .connected && !showToolbar {
                    VStack {
                        Spacer()
                        Text(appState.tr("viewer.pill_hint"))
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.white.opacity(0.92))
                            .padding(.horizontal, 14)
                            .padding(.vertical, 7)
                            .background(.black.opacity(0.75), in: Capsule())
                            .overlay(Capsule().stroke(.white.opacity(0.22), lineWidth: 0.5))
                            .padding(.bottom, 18)
                    }
                    .allowsHitTesting(false)
                }

                // Connecting / Awaiting Host Approval overlay
                if appState.connState != .connected {
                    ViewerConnectingCard()
                }

                // Collapsible Bottom Quick-Key & Android Nav Toolbar
                if showToolbar && appState.connState == .connected {
                    VStack {
                        Spacer()
                        ViewerQuickKeyToolbar(
                            showTextInput: $showTextInput,
                            textDraft: $textDraft,
                            cursorXNorm: cursorXNorm,
                            cursorYNorm: cursorYNorm,
                            onClose: {
                                showToolbar = false
                                showTextInput = false
                            }
                        )
                    }
                }
            }
            .ignoresSafeArea()
        }
        .statusBarHidden(appState.connState != .disconnected)
        .persistentSystemOverlays(appState.connState == .connected ? .hidden : .automatic)
        .onChange(of: displayMode) { newMode in
            appState.videoDecoder.setDisplayMode(newMode)
            zoom = 1.0
            panX = 0
            panY = 0
        }
        .onChange(of: appState.connState) { newState in
            UIApplication.shared.isIdleTimerDisabled = (newState == .connected)
            if newState == .connected {
                userInteractedWithHud = false
                showConnectHint = true
                Task {
                    try? await Task.sleep(nanoseconds: 2_500_000_000)
                    if !userInteractedWithHud && appState.connState == .connected {
                        withAnimation(.easeInOut(duration: 0.25)) {
                            hudExpanded = false
                        }
                    }
                    try? await Task.sleep(nanoseconds: 1_500_000_000)
                    withAnimation { showConnectHint = false }
                }
            } else {
                hudExpanded = true
                showToolbar = false
                showTextInput = false
                showConnectHint = false
                zoom = 1.0
                panX = 0
                panY = 0
            }
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
        }
    }
}

// MARK: - AVSampleBufferDisplayLayer Host View

private struct SampleBufferCanvasView: UIViewRepresentable {
    let displayLayer: AVSampleBufferDisplayLayer
    let contentRect: CGRect

    func makeUIView(context: Context) -> VideoLayerContainerView {
        let view = VideoLayerContainerView()
        view.attach(displayLayer: displayLayer)
        return view
    }

    func updateUIView(_ uiView: VideoLayerContainerView, context: Context) {
        uiView.updateContentRect(contentRect)
    }
}

private final class VideoLayerContainerView: UIView {
    private weak var attachedLayer: AVSampleBufferDisplayLayer?
    private var targetRect: CGRect = .zero

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        isUserInteractionEnabled = false
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func attach(displayLayer: AVSampleBufferDisplayLayer) {
        if displayLayer.superlayer !== layer {
            displayLayer.removeFromSuperlayer()
            layer.addSublayer(displayLayer)
        }
        attachedLayer = displayLayer
        layoutAttachedLayer()
    }

    func updateContentRect(_ rect: CGRect) {
        targetRect = rect
        layoutAttachedLayer()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        layoutAttachedLayer()
    }

    private func layoutAttachedLayer() {
        guard let dl = attachedLayer else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        dl.frame = targetRect.isEmpty ? bounds : targetRect
        CATransaction.commit()
    }
}

// MARK: - UIKit Multi-Touch Gesture Overlay (Direct Touch, Trackpad, Pinch Zoom, Two-Finger Pan, 12pt Edge Snap)

private struct ViewerGestureOverlay: UIViewRepresentable {
    let viewport: ViewportRect
    let inputMode: ControlInputMode
    let edgeSnapPt: CGFloat
    let onPointer: (PointerAction, Float, Float, UInt8, Float) -> Void
    let onTouchpadMove: (CGFloat, CGFloat) -> Void
    let onTouchpadTap: (UInt8) -> Void
    let onZoomPanChanged: (CGFloat, CGFloat, CGFloat) -> Void

    func makeUIView(context: Context) -> TouchCaptureUIView {
        let view = TouchCaptureUIView()
        view.coordinator = context.coordinator
        return view
    }

    func updateUIView(_ uiView: TouchCaptureUIView, context: Context) {
        context.coordinator.viewport = viewport
        context.coordinator.inputMode = inputMode
        context.coordinator.edgeSnapPt = edgeSnapPt
        context.coordinator.onPointer = onPointer
        context.coordinator.onTouchpadMove = onTouchpadMove
        context.coordinator.onTouchpadTap = onTouchpadTap
        context.coordinator.onZoomPanChanged = onZoomPanChanged
    }

    func makeCoordinator() -> Coordinator {
        Coordinator(
            viewport: viewport,
            inputMode: inputMode,
            edgeSnapPt: edgeSnapPt,
            onPointer: onPointer,
            onTouchpadMove: onTouchpadMove,
            onTouchpadTap: onTouchpadTap,
            onZoomPanChanged: onZoomPanChanged
        )
    }

    final class Coordinator: NSObject, UIGestureRecognizerDelegate {
        var viewport: ViewportRect
        var inputMode: ControlInputMode
        var edgeSnapPt: CGFloat
        var onPointer: (PointerAction, Float, Float, UInt8, Float) -> Void
        var onTouchpadMove: (CGFloat, CGFloat) -> Void
        var onTouchpadTap: (UInt8) -> Void
        var onZoomPanChanged: (CGFloat, CGFloat, CGFloat) -> Void

        var isDirectDragActive: Bool = false
        var lastTrackpadPoint: CGPoint?
        var trackpadMovedDistance: CGFloat = 0
        var pinchStartZoom: CGFloat = 1.0
        var panStartOffset: CGPoint = .zero

        init(
            viewport: ViewportRect,
            inputMode: ControlInputMode,
            edgeSnapPt: CGFloat,
            onPointer: @escaping (PointerAction, Float, Float, UInt8, Float) -> Void,
            onTouchpadMove: @escaping (CGFloat, CGFloat) -> Void,
            onTouchpadTap: @escaping (UInt8) -> Void,
            onZoomPanChanged: @escaping (CGFloat, CGFloat, CGFloat) -> Void
        ) {
            self.viewport = viewport
            self.inputMode = inputMode
            self.edgeSnapPt = edgeSnapPt
            self.onPointer = onPointer
            self.onTouchpadMove = onTouchpadMove
            self.onTouchpadTap = onTouchpadTap
            self.onZoomPanChanged = onZoomPanChanged
        }

        func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer) -> Bool {
            true
        }

        @objc func handlePinch(_ recognizer: UIPinchGestureRecognizer) {
            switch recognizer.state {
            case .began:
                pinchStartZoom = viewport.zoom
                isDirectDragActive = false
            case .changed:
                let nextZoom = min(max(pinchStartZoom * recognizer.scale, ViewportTransform.minZoom), ViewportTransform.maxZoom)
                onZoomPanChanged(nextZoom, viewport.panX, viewport.panY)
            default:
                break
            }
        }

        @objc func handleTwoFingerPan(_ recognizer: UIPanGestureRecognizer) {
            switch recognizer.state {
            case .began:
                panStartOffset = CGPoint(x: viewport.panX, y: viewport.panY)
                isDirectDragActive = false
            case .changed:
                let translation = recognizer.translation(in: recognizer.view)
                if viewport.canPan {
                    onZoomPanChanged(viewport.zoom, panStartOffset.x + translation.x, panStartOffset.y + translation.y)
                } else {
                    // Two-finger vertical scroll when not zoomed
                    let deltaY = Float(translation.y / 30.0)
                    if abs(deltaY) >= 0.2 {
                        onPointer(.scroll, 0.5, 0.5, W2wProtocol.buttonLeft, deltaY)
                        recognizer.setTranslation(.zero, in: recognizer.view)
                    }
                }
            default:
                break
            }
        }

        @objc func handleTwoFingerTap(_ recognizer: UITapGestureRecognizer) {
            guard recognizer.state == .ended else { return }
            if inputMode == .touchpad {
                onTouchpadTap(W2wProtocol.buttonRight)
            } else if let pt = recognizer.view.map({ recognizer.location(in: $0) }),
                      let norm = ViewportTransform.screenToRemote(viewport: viewport, xPt: pt.x, yPt: pt.y, isDragActive: false, edgeSnapPt: edgeSnapPt) {
                onPointer(.down, norm.xNorm, norm.yNorm, W2wProtocol.buttonRight, 0)
                onPointer(.up, norm.xNorm, norm.yNorm, W2wProtocol.buttonRight, 0)
            }
        }
    }
}

private final class TouchCaptureUIView: UIView {
    weak var coordinator: ViewerGestureOverlay.Coordinator? {
        didSet { setupGesturesIfNeeded() }
    }
    private var gesturesInstalled = false

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        isMultipleTouchEnabled = true
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func setupGesturesIfNeeded() {
        guard !gesturesInstalled, let coord = coordinator else { return }
        gesturesInstalled = true

        let pinch = UIPinchGestureRecognizer(target: coord, action: #selector(ViewerGestureOverlay.Coordinator.handlePinch(_:)))
        pinch.delegate = coord
        addGestureRecognizer(pinch)

        let twoFingerPan = UIPanGestureRecognizer(target: coord, action: #selector(ViewerGestureOverlay.Coordinator.handleTwoFingerPan(_:)))
        twoFingerPan.minimumNumberOfTouches = 2
        twoFingerPan.maximumNumberOfTouches = 2
        twoFingerPan.delegate = coord
        addGestureRecognizer(twoFingerPan)

        let twoFingerTap = UITapGestureRecognizer(target: coord, action: #selector(ViewerGestureOverlay.Coordinator.handleTwoFingerTap(_:)))
        twoFingerTap.numberOfTouchesRequired = 2
        twoFingerTap.delegate = coord
        addGestureRecognizer(twoFingerTap)
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let coord = coordinator, (event?.allTouches?.count ?? 1) == 1, let touch = touches.first else { return }
        let pt = touch.location(in: self)
        if coord.inputMode == .touchpad {
            coord.lastTrackpadPoint = pt
            coord.trackpadMovedDistance = 0
        } else {
            if let mapped = ViewportTransform.screenToRemote(
                viewport: coord.viewport,
                xPt: pt.x,
                yPt: pt.y,
                isDragActive: false,
                edgeSnapPt: coord.edgeSnapPt
            ) {
                coord.isDirectDragActive = true
                coord.onPointer(.down, mapped.xNorm, mapped.yNorm, W2wProtocol.buttonLeft, 0)
            }
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let coord = coordinator, (event?.allTouches?.count ?? 1) == 1, let touch = touches.first else { return }
        let pt = touch.location(in: self)
        if coord.inputMode == .touchpad {
            if let prev = coord.lastTrackpadPoint {
                let dx = pt.x - prev.x
                let dy = pt.y - prev.y
                coord.trackpadMovedDistance += hypot(dx, dy)
                coord.onTouchpadMove(dx, dy)
            }
            coord.lastTrackpadPoint = pt
        } else if coord.isDirectDragActive {
            if let mapped = ViewportTransform.screenToRemote(
                viewport: coord.viewport,
                xPt: pt.x,
                yPt: pt.y,
                isDragActive: true,
                edgeSnapPt: coord.edgeSnapPt
            ) {
                coord.onPointer(.move, mapped.xNorm, mapped.yNorm, W2wProtocol.buttonLeft, 0)
            }
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let coord = coordinator, let touch = touches.first else { return }
        let pt = touch.location(in: self)
        if coord.inputMode == .touchpad {
            if coord.trackpadMovedDistance < 10.0 {
                coord.onTouchpadTap(W2wProtocol.buttonLeft)
            }
            coord.lastTrackpadPoint = nil
        } else if coord.isDirectDragActive {
            coord.isDirectDragActive = false
            if let mapped = ViewportTransform.screenToRemote(
                viewport: coord.viewport,
                xPt: pt.x,
                yPt: pt.y,
                isDragActive: true,
                edgeSnapPt: coord.edgeSnapPt
            ) {
                coord.onPointer(.up, mapped.xNorm, mapped.yNorm, W2wProtocol.buttonLeft, 0)
            }
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        coordinator?.isDirectDragActive = false
        coordinator?.lastTrackpadPoint = nil
    }
}

// MARK: - Single-Row Compact Top HUD, Draggable Floating Pill, Connecting Card, Quick-Key Bar

private struct ViewerTopHudBar: View {
    @EnvironmentObject private var appState: AppState
    @Binding var displayMode: DisplayMode
    @Binding var zoom: CGFloat
    @Binding var panX: CGFloat
    @Binding var panY: CGFloat
    @Binding var showToolbar: Bool
    let canCollapse: Bool
    let onInteract: () -> Void
    let onCollapse: () -> Void

    var body: some View {
        HStack(spacing: 6) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    Text(displayRemoteName)
                        .font(.caption.bold())
                        .foregroundStyle(.white)
                        .lineLimit(1)
                        .frame(maxWidth: 110, alignment: .leading)

                    if appState.connState == .connected {
                        hudButton(
                            icon: appState.inputMode == .touchpad ? "computermouse" : "hand.tap",
                            label: appState.tr(appState.inputMode == .touchpad ? "viewer.mode_touchpad" : "viewer.mode_direct"),
                            tint: appState.inputMode == .touchpad ? .indigo : .white.opacity(0.18)
                        ) {
                            onInteract()
                            appState.inputMode = (appState.inputMode == .directTouch) ? .touchpad : .directTouch
                        }

                        hudButton(
                            icon: "keyboard",
                            label: appState.tr("viewer.keyboard"),
                            tint: showToolbar ? .blue : .white.opacity(0.18)
                        ) {
                            onInteract()
                            showToolbar.toggle()
                        }

                        hudButton(
                            icon: appState.audioEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill",
                            label: appState.tr(appState.audioEnabled ? "viewer.audio_on" : "viewer.audio_muted"),
                            tint: appState.audioEnabled ? .cyan : .white.opacity(0.18)
                        ) {
                            onInteract()
                            appState.toggleAudio()
                        }

                        hudButton(
                            icon: "gamecontroller.fill",
                            label: appState.tr(appState.udpActive ? "viewer.gaming_on" : "viewer.gaming_off"),
                            tint: appState.udpActive ? .green : .white.opacity(0.18)
                        ) {
                            onInteract()
                            appState.toggleGamingMode()
                        }
                    }

                    hudButton(
                        icon: displayMode == .fit ? "aspectratio" : "arrow.up.left.and.arrow.down.right",
                        label: appState.tr(displayMode == .fit ? "viewer.mode_fit" : "viewer.mode_fill"),
                        tint: .white.opacity(0.18)
                    ) {
                        onInteract()
                        displayMode = (displayMode == .fit) ? .fill : .fit
                    }

                    if zoom > 1.01 {
                        hudButton(icon: "1.magnifyingglass", label: appState.tr("viewer.reset_zoom"), tint: .orange) {
                            onInteract()
                            zoom = 1.0
                            panX = 0
                            panY = 0
                        }
                    }

                    // Live transport / codec / FPS / RTT pill
                    let transport = appState.udpActive ? "UDP" : "TCP"
                    let rttText = appState.rttMs >= 0 ? "\(appState.rttMs)ms" : "--ms"
                    Text("\(transport) · \(appState.activeCodec.wireName.uppercased()) · \(appState.fps)fps · \(rttText)")
                        .font(.system(size: 11, weight: .medium, design: .monospaced))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .background((appState.udpActive ? Color.green : Color.white).opacity(0.22), in: Capsule())
                }
            }

            if canCollapse {
                Button(action: onCollapse) {
                    Image(systemName: "chevron.up")
                        .font(.caption.bold())
                        .foregroundStyle(.white)
                        .frame(width: 28, height: 28)
                        .background(.white.opacity(0.16), in: Circle())
                }
            }

            Button {
                appState.disconnectController()
                appState.selectedTab = .home
            } label: {
                Label(appState.tr("viewer.btn_disconnect"), systemImage: "xmark")
                    .font(.caption.bold())
                    .foregroundStyle(.white)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Color.red, in: Capsule())
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(.black.opacity(0.78), in: RoundedRectangle(cornerRadius: 14))
        .overlay(RoundedRectangle(cornerRadius: 14).stroke(.white.opacity(0.15), lineWidth: 0.5))
    }

    private var displayRemoteName: String {
        if appState.remoteName.isEmpty { return appState.tr("viewer.unconnected_title") }
        if appState.privacyMaskEnabled {
            return PrivacyMaskUtils.looksLikeIpOrEndpoint(appState.remoteName)
                ? PrivacyMaskUtils.maskIp(appState.remoteName)
                : PrivacyMaskUtils.maskAddressesInText(appState.remoteName)
        }
        return appState.remoteName
    }

    private func hudButton(icon: String, label: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: icon)
                    .font(.caption2)
                Text(label)
                    .font(.caption2.weight(.semibold))
            }
            .foregroundStyle(.white)
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(tint, in: Capsule())
        }
    }
}

/// Draggable translucent floating handle snapping to left/right edge and dimming after 3s idle.
private struct DraggableFloatingPill: View {
    let containerSize: CGSize
    let onExpand: () -> Void

    @State private var dockRight: Bool = true
    @State private var yFraction: CGFloat = 0.5
    @State private var dragOffset: CGSize = .zero
    @State private var isDragging: Bool = false
    @State private var isDimmed: Bool = false
    @State private var interactionTick: Int = 0

    private let pillSize: CGFloat = 42
    private let edgeMargin: CGFloat = 12

    var body: some View {
        let minX = edgeMargin + pillSize * 0.5
        let maxX = max(minX, containerSize.width - edgeMargin - pillSize * 0.5)
        let minY = 24 + pillSize * 0.5
        let maxY = max(minY, containerSize.height - 24 - pillSize * 0.5)

        let baseX = dockRight ? maxX : minX
        let baseY = minY + (maxY - minY) * yFraction
        let curX = min(max(baseX + dragOffset.width, minX), maxX)
        let curY = min(max(baseY + dragOffset.height, minY), maxY)

        Button {
            interactionTick += 1
            onExpand()
        } label: {
            Image(systemName: "slider.horizontal.3")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: pillSize, height: pillSize)
                .background(.black.opacity(0.72), in: Circle())
                .overlay(Circle().stroke(.white.opacity(0.35), lineWidth: 1))
        }
        .opacity(isDimmed && !isDragging ? 0.35 : 0.88)
        .position(x: curX, y: curY)
        .highPriorityGesture(
            DragGesture(minimumDistance: 6)
                .onChanged { value in
                    isDragging = true
                    isDimmed = false
                    dragOffset = value.translation
                }
                .onEnded { value in
                    let endX = min(max(baseX + value.translation.width, minX), maxX)
                    let endY = min(max(baseY + value.translation.height, minY), maxY)
                    withAnimation(.spring(response: 0.25, dampingFraction: 0.8)) {
                        dockRight = endX >= containerSize.width * 0.5
                        yFraction = (endY - minY) / max(1, maxY - minY)
                        dragOffset = .zero
                        isDragging = false
                    }
                    interactionTick += 1
                }
        )
        .task(id: interactionTick) {
            isDimmed = false
            try? await Task.sleep(nanoseconds: 3_000_000_000)
            if !isDragging {
                withAnimation(.easeInOut(duration: 0.3)) {
                    isDimmed = true
                }
            }
        }
    }
}

private struct ViewerConnectingCard: View {
    @EnvironmentObject private var appState: AppState

    var body: some View {
        VStack(spacing: 14) {
            if appState.connState != .disconnected {
                ProgressView()
                    .tint(.white)
            } else {
                Image(systemName: "display")
                    .font(.largeTitle)
                    .foregroundStyle(.secondary)
            }

            Text(titleText)
                .font(.headline)
                .foregroundStyle(.white)

            if appState.connState == .awaitingHostApproval && !appState.sasCode.isEmpty {
                Text(appState.tr("viewer.sas_label"))
                    .font(.caption)
                    .foregroundStyle(.white.opacity(0.7))
                Text(appState.sasCode)
                    .font(.system(size: 38, weight: .bold, design: .monospaced))
                    .tracking(6)
                    .foregroundStyle(.cyan)
            }

            if !appState.statusText.isEmpty {
                let shown = appState.privacyMaskEnabled
                    ? PrivacyMaskUtils.maskAddressesInText(appState.statusText)
                    : appState.statusText
                Text(shown)
                    .font(.caption.monospaced())
                    .foregroundStyle(.white.opacity(0.75))
                    .multilineTextAlignment(.center)
            }

            Button(appState.tr("viewer.btn_back_home")) {
                appState.disconnectController()
                appState.selectedTab = .home
            }
            .buttonStyle(.borderedProminent)
        }
        .padding(24)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 20))
        .padding(24)
    }

    private var titleText: String {
        switch appState.connState {
        case .connecting: return appState.tr("viewer.state_connecting")
        case .awaitingHostApproval: return appState.tr("viewer.state_awaiting")
        default: return appState.tr("viewer.state_disconnected")
        }
    }
}

private struct ViewerQuickKeyToolbar: View {
    @EnvironmentObject private var appState: AppState
    @Binding var showTextInput: Bool
    @Binding var textDraft: String
    let cursorXNorm: Float
    let cursorYNorm: Float
    let onClose: () -> Void

    var body: some View {
        VStack(spacing: 8) {
            if showTextInput {
                HStack(spacing: 8) {
                    TextField(appState.tr("viewer.text_placeholder"), text: $textDraft)
                        .textFieldStyle(.roundedBorder)
                        .submitLabel(.send)
                        .onSubmit { sendDraftText() }
                    Button(action: sendDraftText) {
                        Image(systemName: "paperplane.fill")
                            .foregroundStyle(.white)
                            .padding(8)
                            .background(.blue, in: Circle())
                    }
                }
            }

            HStack(spacing: 6) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        keyChip(appState.tr("viewer.right_click")) {
                            appState.sendPointer(action: .down, xNorm: cursorXNorm, yNorm: cursorYNorm, button: W2wProtocol.buttonRight)
                            appState.sendPointer(action: .up, xNorm: cursorXNorm, yNorm: cursorYNorm, button: W2wProtocol.buttonRight)
                        }
                        keyChip(appState.tr("viewer.keyboard")) { showTextInput.toggle() }
                        keyChip("Esc") { appState.sendKeyTap(keyCode: 27) }
                        keyChip("Tab") { appState.sendKeyTap(keyCode: 9) }
                        keyChip("Ctrl+C") { appState.sendKeyTap(keyCode: 67, modifiers: W2wProtocol.modCtrl) }
                        keyChip("Ctrl+V") { appState.sendKeyTap(keyCode: 86, modifiers: W2wProtocol.modCtrl) }
                        keyChip("Alt+Tab") { appState.sendKeyTap(keyCode: 9, modifiers: W2wProtocol.modAlt) }
                        keyChip("Win") { appState.sendKeyTap(keyCode: 91, modifiers: W2wProtocol.modMeta) }
                        keyChip("Enter") { appState.sendKeyTap(keyCode: 13) }
                    }
                }

                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.caption.bold())
                        .foregroundStyle(.white)
                        .frame(width: 28, height: 28)
                        .background(.white.opacity(0.16), in: Circle())
                }
            }

            if appState.remotePlatform == .android {
                HStack(spacing: 24) {
                    navBtn("chevron.backward", action: .back)
                    navBtn("house.fill", action: .home)
                    navBtn("square.stack", action: .recents)
                    navBtn("bell.fill", action: .notifications)
                    navBtn("power", action: .powerDialog)
                }
                .padding(.top, 2)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(.black.opacity(0.84), in: RoundedRectangle(cornerRadius: 16))
        .overlay(RoundedRectangle(cornerRadius: 16).stroke(.white.opacity(0.15), lineWidth: 0.5))
        .padding(.horizontal, 12)
        .padding(.bottom, 16)
    }

    private func sendDraftText() {
        for scalar in textDraft.unicodeScalars {
            appState.sendKeyTap(keyCode: scalar.value)
        }
        textDraft = ""
    }

    private func keyChip(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.white)
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(.white.opacity(0.18), in: RoundedRectangle(cornerRadius: 8))
        }
    }

    private func navBtn(_ systemName: String, action: AndroidNavButton) -> some View {
        Button {
            appState.sendAndroidNav(action)
        } label: {
            Image(systemName: systemName)
                .font(.callout)
                .foregroundStyle(.white)
                .padding(8)
        }
    }
}
