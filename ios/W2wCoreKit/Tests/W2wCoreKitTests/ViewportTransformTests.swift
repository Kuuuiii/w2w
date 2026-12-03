import CoreGraphics
import Foundation
import XCTest
@testable import W2wCoreKit

final class ViewportTransformTests: XCTestCase {

    func testPortraitPhoneViewingLandscapeDesktopFitAndBlackBarIgnore() {
        let vp = ViewportTransform.compute(
            containerWidth: 1080,
            containerHeight: 2400,
            videoWidth: 1920,
            videoHeight: 1080,
            mode: .fit
        )
        XCTAssertEqual(vp.contentLeft, 0, accuracy: 0.01)
        XCTAssertEqual(vp.contentWidth, 1080, accuracy: 0.01)
        XCTAssertEqual(vp.contentHeight, 607.5, accuracy: 0.01)
        XCTAssertEqual(vp.contentTop, (2400 - 607.5) / 2, accuracy: 0.01)
        XCTAssertFalse(vp.canPan)

        // Tap on black bars ignored when !isDragActive
        XCTAssertNil(ViewportTransform.screenToRemote(viewport: vp, xPt: 540, yPt: 200, isDragActive: false))
        XCTAssertNil(ViewportTransform.screenToRemote(viewport: vp, xPt: 540, yPt: 2200, isDragActive: false))

        // Active drag into top black bar clamps y to 0.0
        let clampedTop = ViewportTransform.screenToRemote(viewport: vp, xPt: 540, yPt: 200, isDragActive: true)
        XCTAssertNotNil(clampedTop)
        XCTAssertEqual(clampedTop!.xNorm, 0.5, accuracy: 0.001)
        XCTAssertEqual(clampedTop!.yNorm, 0.0, accuracy: 0.001)

        // Center maps to (0.5, 0.5)
        let center = ViewportTransform.screenToRemote(viewport: vp, xPt: 540, yPt: 1200, isDragActive: false)
        XCTAssertNotNil(center)
        XCTAssertEqual(center!.xNorm, 0.5, accuracy: 0.001)
        XCTAssertEqual(center!.yNorm, 0.5, accuracy: 0.001)
    }

    func testLandscapeIpadViewingPortraitPhoneFitFillAndRotation() {
        let fit = ViewportTransform.compute(
            containerWidth: 2560,
            containerHeight: 1600,
            videoWidth: 1080,
            videoHeight: 2400,
            mode: .fit
        )
        XCTAssertEqual(fit.contentWidth, 720, accuracy: 0.01)
        XCTAssertEqual(fit.contentHeight, 1600, accuracy: 0.01)
        XCTAssertEqual(fit.contentLeft, (2560 - 720) / 2, accuracy: 0.01)

        // 90-degree rotation swaps effective aspect to 2400x1080 (landscape)
        let rotated = ViewportTransform.compute(
            containerWidth: 2560,
            containerHeight: 1600,
            videoWidth: 1080,
            videoHeight: 2400,
            mode: .fit,
            rotationDeg: 90
        )
        XCTAssertEqual(rotated.videoWidth, 2400, accuracy: 0.01)
        XCTAssertEqual(rotated.videoHeight, 1080, accuracy: 0.01)
        XCTAssertEqual(rotated.contentWidth, 2560, accuracy: 0.01)
        XCTAssertEqual(rotated.contentHeight, 1152, accuracy: 0.01)

        // Fill mode center-crops and enables vertical pan
        let fill = ViewportTransform.compute(
            containerWidth: 2560,
            containerHeight: 1600,
            videoWidth: 1080,
            videoHeight: 2400,
            mode: .fill
        )
        XCTAssertEqual(fill.contentWidth, 2560, accuracy: 0.01)
        XCTAssertGreaterThan(fill.contentHeight, 1600)
        XCTAssertTrue(fill.canPan)
    }

    func testPinchZoomAndClampedPan() {
        let zoomed = ViewportTransform.compute(
            containerWidth: 800,
            containerHeight: 450,
            videoWidth: 1920,
            videoHeight: 1080,
            mode: .fit,
            zoom: 2.0,
            panX: 9999,
            panY: -9999
        )
        XCTAssertEqual(zoomed.zoom, 2.0, accuracy: 0.001)
        XCTAssertEqual(zoomed.contentWidth, 1600, accuracy: 0.01)
        XCTAssertEqual(zoomed.contentHeight, 900, accuracy: 0.01)
        XCTAssertTrue(zoomed.canPan)
        // Pan clamped to +/- (1600-800)/2 = 400 and +/- (900-450)/2 = 225
        XCTAssertEqual(zoomed.panX, 400, accuracy: 0.01)
        XCTAssertEqual(zoomed.panY, -225, accuracy: 0.01)
        XCTAssertEqual(zoomed.contentLeft, 0, accuracy: 0.01)
        XCTAssertEqual(zoomed.contentBottom, 450, accuracy: 0.01)
    }

    func testEdgeSnap12PtAndActiveContentRectRoundtrip() {
        let vp = ViewportTransform.compute(
            containerWidth: 800,
            containerHeight: 360,
            videoWidth: 1920,
            videoHeight: 1080,
            mode: .fit
        )
        // Video spans x = 80..720, y = 0..360
        XCTAssertEqual(vp.contentLeft, 80, accuracy: 0.01)
        XCTAssertEqual(vp.contentRight, 720, accuracy: 0.01)

        // 8pt outside left edge (within 12pt snap) -> snaps to x = 0.0
        let nearLeft = ViewportTransform.screenToRemote(viewport: vp, xPt: 72, yPt: 360, isDragActive: false, edgeSnapPt: 12)
        XCTAssertNotNil(nearLeft)
        XCTAssertEqual(nearLeft!.xNorm, 0.0, accuracy: 0.001)
        XCTAssertEqual(nearLeft!.yNorm, 1.0, accuracy: 0.001)

        // 30pt outside left edge (> 12pt snap) -> ignored
        XCTAssertNil(ViewportTransform.screenToRemote(viewport: vp, xPt: 50, yPt: 180, isDragActive: false, edgeSnapPt: 12))

        // ActiveContentRect forward/inverse roundtrip
        let ar = ActiveContentRect(left: 0.1, top: 0.2, right: 0.9, bottom: 0.8)
        let vpAr = ViewportTransform.compute(containerWidth: 1000, containerHeight: 1000, videoWidth: 1000, videoHeight: 1000, mode: .fit, activeRect: ar)
        let pt = ViewportTransform.remoteToScreen(viewport: vpAr, xNorm: 0.25, yNorm: 0.75)
        XCTAssertEqual(pt.x, 300, accuracy: 0.01)
        XCTAssertEqual(pt.y, 650, accuracy: 0.01)
        let back = ViewportTransform.screenToRemote(viewport: vpAr, xPt: pt.x, yPt: pt.y, isDragActive: false)
        XCTAssertEqual(back!.xNorm, 0.25, accuracy: 0.001)
        XCTAssertEqual(back!.yNorm, 0.75, accuracy: 0.001)
    }

    func testTouchpadDeltaIsIsotropicInScreenPoints() {
        let vp = ViewportTransform.compute(containerWidth: 390, containerHeight: 844, videoWidth: 1920, videoHeight: 1080, mode: .fit)
        let (dx, dy) = ViewportTransform.touchpadDeltaToNorm(viewport: vp, dxPt: 50, dyPt: 50, gain: 1.0)
        let p0 = ViewportTransform.remoteToScreen(viewport: vp, xNorm: 0.2, yNorm: 0.2)
        let p1 = ViewportTransform.remoteToScreen(viewport: vp, xNorm: 0.2 + dx, yNorm: 0.2 + dy)
        XCTAssertEqual(p1.x - p0.x, 50, accuracy: 0.05)
        XCTAssertEqual(p1.y - p0.y, 50, accuracy: 0.05)
    }
}
