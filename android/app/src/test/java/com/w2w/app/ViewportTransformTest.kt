package com.w2w.app

import com.w2w.app.media.ActiveContentRect
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.ViewportTransform
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ViewportTransformTest {

    @Test
    fun phoneViewingLandscapeTabletOrDesktop_fitModeLetterboxAndBlackBarIgnore() {
        // Portrait phone (1080x2400) viewing 16:9 landscape remote (1920x1080)
        val vp = ViewportTransform.compute(
            containerWidth = 1080f,
            containerHeight = 2400f,
            videoWidth = 1920f,
            videoHeight = 1080f,
            mode = DisplayMode.FIT
        )
        assertEquals(0f, vp.contentLeft, 0.01f)
        assertEquals(1080f, vp.contentWidth, 0.01f)
        assertEquals(607.5f, vp.contentHeight, 0.01f)
        assertEquals((2400f - 607.5f) / 2f, vp.contentTop, 0.01f)

        // Tap on top black bar (y = 200) must be ignored on DOWN
        assertNull(ViewportTransform.screenToRemote(vp, 540f, 200f, isDragActive = false))
        // Tap on bottom black bar (y = 2200) must be ignored on DOWN
        assertNull(ViewportTransform.screenToRemote(vp, 540f, 2200f, isDragActive = false))

        // Active drag moving into top black bar must clamp y to 0.0
        val clampedTop = ViewportTransform.screenToRemote(vp, 540f, 200f, isDragActive = true)
        assertNotNull(clampedTop)
        assertEquals(0.5f, clampedTop!!.first, 0.001f)
        assertEquals(0.0f, clampedTop.second, 0.001f)

        // Active drag moving into bottom black bar must clamp y to 1.0
        val clampedBottom = ViewportTransform.screenToRemote(vp, 1200f, 2300f, isDragActive = true)
        assertNotNull(clampedBottom)
        assertEquals(1.0f, clampedBottom!!.first, 0.001f)
        assertEquals(1.0f, clampedBottom.second, 0.001f)

        // Center of container maps to (0.5, 0.5)
        val center = ViewportTransform.screenToRemote(vp, 540f, 1200f, isDragActive = false)
        assertNotNull(center)
        assertEquals(0.5f, center!!.first, 0.001f)
        assertEquals(0.5f, center.second, 0.001f)
    }

    @Test
    fun tabletViewingPortraitPhone_fitAndFillModes() {
        // Landscape tablet (2560x1600) viewing portrait phone (1080x2400)
        val fit = ViewportTransform.compute(
            containerWidth = 2560f,
            containerHeight = 1600f,
            videoWidth = 1080f,
            videoHeight = 2400f,
            mode = DisplayMode.FIT
        )
        // Height fills 1600 -> width = 1080 * (1600/2400) = 720, pillarboxed horizontally
        assertEquals(720f, fit.contentWidth, 0.01f)
        assertEquals(1600f, fit.contentHeight, 0.01f)
        assertEquals((2560f - 720f) / 2f, fit.contentLeft, 0.01f)
        assertEquals(0f, fit.contentTop, 0.01f)

        // Left pillarbox bar tap ignored on DOWN
        assertNull(ViewportTransform.screenToRemote(fit, 100f, 800f, isDragActive = false))
        // Right pillarbox bar tap ignored on DOWN
        assertNull(ViewportTransform.screenToRemote(fit, 2500f, 800f, isDragActive = false))
        // Active drag into left bar clamps x to 0
        val draggedLeft = ViewportTransform.screenToRemote(fit, 100f, 800f, isDragActive = true)
        assertEquals(0.0f, draggedLeft!!.first, 0.001f)
        assertEquals(0.5f, draggedLeft.second, 0.001f)

        // FILL mode center-crops vertically while filling width = 2560
        val fill = ViewportTransform.compute(
            containerWidth = 2560f,
            containerHeight = 1600f,
            videoWidth = 1080f,
            videoHeight = 2400f,
            mode = DisplayMode.FILL
        )
        assertEquals(2560f, fill.contentWidth, 0.01f)
        assertTrue(fill.contentHeight > 1600f)
        assertTrue(fill.contentTop < 0f)
        // Touch at container center still maps to (0.5, 0.5)
        val fillCenter = ViewportTransform.screenToRemote(fill, 1280f, 800f, isDragActive = false)
        assertNotNull(fillCenter)
        assertEquals(0.5f, fillCenter!!.first, 0.001f)
        assertEquals(0.5f, fillCenter.second, 0.001f)
    }

    @Test
    fun activeContentRectRemap_andForwardInverseRoundTrip() {
        // Host reports active content inside [0.1..0.9, 0.2..0.8] of encoded frame
        val activeRect = ActiveContentRect(left = 0.1f, top = 0.2f, right = 0.9f, bottom = 0.8f)
        val vp = ViewportTransform.compute(
            containerWidth = 1000f,
            containerHeight = 1000f,
            videoWidth = 1000f,
            videoHeight = 1000f,
            mode = DisplayMode.FIT,
            activeRect = activeRect
        )

        // Touch in host-side margin (x=50 -> frameX=0.05 < 0.1) ignored on DOWN
        assertNull(ViewportTransform.screenToRemote(vp, 50f, 500f, isDragActive = false))
        // Same point during active drag clamps to xNorm=0.0
        val clamped = ViewportTransform.screenToRemote(vp, 50f, 500f, isDragActive = true)
        assertEquals(0.0f, clamped!!.first, 0.001f)
        assertEquals(0.5f, clamped.second, 0.001f)

        // Top-left of active rect (100, 200) -> (0.0, 0.0); bottom-right (900, 800) -> (1.0, 1.0)
        val tl = ViewportTransform.screenToRemote(vp, 100f, 200f, isDragActive = false)
        assertEquals(0.0f, tl!!.first, 0.001f)
        assertEquals(0.0f, tl.second, 0.001f)

        val br = ViewportTransform.screenToRemote(vp, 900f, 800f, isDragActive = false)
        assertEquals(1.0f, br!!.first, 0.001f)
        assertEquals(1.0f, br.second, 0.001f)

        // Forward mapping remoteToScreen round-trips accurately
        val (sx, sy) = ViewportTransform.remoteToScreen(vp, 0.25f, 0.75f)
        assertEquals(300f, sx, 0.01f) // 100 + 0.25 * 800
        assertEquals(650f, sy, 0.01f) // 200 + 0.75 * 600
        val back = ViewportTransform.screenToRemote(vp, sx, sy, isDragActive = false)
        assertEquals(0.25f, back!!.first, 0.001f)
        assertEquals(0.75f, back.second, 0.001f)
    }

    @Test
    fun touchpadDeltaIsIsotropicInScreenPixels() {
        val vp = ViewportTransform.compute(
            containerWidth = 1080f,
            containerHeight = 2400f,
            videoWidth = 1920f,
            videoHeight = 1080f,
            mode = DisplayMode.FIT
        )
        val (dxNorm, dyNorm) = ViewportTransform.touchpadDeltaToNorm(vp, dxPx = 100f, dyPx = 100f, gain = 1.0f)
        val (x0, y0) = ViewportTransform.remoteToScreen(vp, 0.2f, 0.2f)
        val (x1, y1) = ViewportTransform.remoteToScreen(vp, 0.2f + dxNorm, 0.2f + dyNorm)
        assertEquals(100f, x1 - x0, 0.05f)
        assertEquals(100f, y1 - y0, 0.05f)
    }

    @Test
    fun jpegFallbackRects_matchFitAndFillModes() {
        val fitRects = ViewportTransform.computeJpegRects(
            canvasWidth = 1080,
            canvasHeight = 2400,
            bitmapWidth = 1920,
            bitmapHeight = 1080,
            mode = DisplayMode.FIT
        )
        assertEquals(0, fitRects.srcLeft)
        assertEquals(1920, fitRects.srcRight)
        assertEquals(0, fitRects.dstLeft)
        assertEquals(1080, fitRects.dstRight)
        assertTrue(fitRects.dstTop > 800 && fitRects.dstBottom < 1600)

        val fillRects = ViewportTransform.computeJpegRects(
            canvasWidth = 1080,
            canvasHeight = 2400,
            bitmapWidth = 1920,
            bitmapHeight = 1080,
            mode = DisplayMode.FILL
        )
        assertEquals(0, fillRects.dstLeft)
        assertEquals(0, fillRects.dstTop)
        assertEquals(1080, fillRects.dstRight)
        assertEquals(2400, fillRects.dstBottom)
        assertTrue(fillRects.srcLeft > 0 && fillRects.srcRight < 1920)
    }

    @Test
    fun edgeSnapClampsNearBlackBarTapsAndIgnoresDeepBlackBarTaps() {
        // Landscape 20:9 phone (2400x1080) viewing 16:9 Windows (1920x1080) in FIT mode:
        // video spans x = 240..2160, y = 0..1080.
        val vp = ViewportTransform.compute(
            containerWidth = 2400f,
            containerHeight = 1080f,
            videoWidth = 1920f,
            videoHeight = 1080f,
            mode = DisplayMode.FIT
        )
        assertEquals(240f, vp.contentLeft, 0.01f)
        assertEquals(2160f, vp.contentRight, 0.01f)

        val snapPx = 36f // e.g. 12dp @ 3x density
        // Tap 20px outside left edge (within 36px snap tolerance) snaps to x = 0.0
        val nearLeft = ViewportTransform.screenToRemote(
            viewport = vp,
            xPx = 220f,
            yPx = 1080f,
            isDragActive = false,
            edgeSnapPx = snapPx
        )
        assertNotNull(nearLeft)
        assertEquals(0.0f, nearLeft!!.first, 0.001f)
        assertEquals(1.0f, nearLeft.second, 0.001f)

        // Tap 20px outside right edge snaps to x = 1.0
        val nearRight = ViewportTransform.screenToRemote(
            viewport = vp,
            xPx = 2180f,
            yPx = 0f,
            isDragActive = false,
            edgeSnapPx = snapPx
        )
        assertNotNull(nearRight)
        assertEquals(1.0f, nearRight!!.first, 0.001f)
        assertEquals(0.0f, nearRight.second, 0.001f)

        // Tap deep in left black bar (x = 80, > 36px outside) is still ignored
        assertNull(
            ViewportTransform.screenToRemote(
                viewport = vp,
                xPx = 80f,
                yPx = 540f,
                isDragActive = false,
                edgeSnapPx = snapPx
            )
        )
    }

    @Test
    fun zoomAndPan_clampedBoundsAndExactInverseRoundTrip() {
        // Landscape 16:9 container (1920x1080) viewing 16:9 remote (1920x1080) in FIT mode
        val unzoomed = ViewportTransform.compute(
            containerWidth = 1920f,
            containerHeight = 1080f,
            videoWidth = 1920f,
            videoHeight = 1080f,
            mode = DisplayMode.FIT
        )
        assertFalse(unzoomed.canPan)
        assertEquals(0f, unzoomed.maxPanX, 0.01f)
        assertEquals(0f, unzoomed.maxPanY, 0.01f)

        // Zoom 2x -> content is 3840x2160, maxPanX = 960, maxPanY = 540
        val zoomed = ViewportTransform.compute(
            containerWidth = 1920f,
            containerHeight = 1080f,
            videoWidth = 1920f,
            videoHeight = 1080f,
            mode = DisplayMode.FIT,
            zoom = 2.0f,
            panX = 2000f, // deliberately over-range -> must clamp to +960
            panY = -1000f // deliberately over-range -> must clamp to -540
        )
        assertTrue(zoomed.canPan)
        assertTrue(zoomed.isZoomed)
        assertEquals(2.0f, zoomed.zoom, 0.001f)
        assertEquals(960f, zoomed.maxPanX, 0.01f)
        assertEquals(540f, zoomed.maxPanY, 0.01f)
        assertEquals(960f, zoomed.panX, 0.01f)
        assertEquals(-540f, zoomed.panY, 0.01f)
        // With panX=+960 (shifted fully right), left edge of video sits at x=0
        assertEquals(0f, zoomed.contentLeft, 0.01f)
        // With panY=-540 (shifted fully up), bottom edge of video sits at y=1080
        assertEquals(1080f, zoomed.contentBottom, 0.01f)

        // Top-left corner of screen (0, 0) maps to remote (0.0, 0.5)
        val topLeftRemote = ViewportTransform.screenToRemote(zoomed, 0f, 0f, isDragActive = false)
        assertNotNull(topLeftRemote)
        assertEquals(0.0f, topLeftRemote!!.first, 0.001f)
        assertEquals(0.5f, topLeftRemote.second, 0.001f)

        // Round-trip screenToRemote -> remoteToScreen inside zoomed viewport
        val sampleRemote = ViewportTransform.screenToRemote(zoomed, 960f, 540f, isDragActive = false)
        assertNotNull(sampleRemote)
        assertEquals(0.25f, sampleRemote!!.first, 0.001f)
        assertEquals(0.75f, sampleRemote.second, 0.001f)
        val (backX, backY) = ViewportTransform.remoteToScreen(zoomed, sampleRemote.first, sampleRemote.second)
        assertEquals(960f, backX, 0.05f)
        assertEquals(540f, backY, 0.05f)

        // Pinch around focal point (1440, 270) from 1x -> 2x keeps that remote pixel anchored
        val focalBefore = ViewportTransform.screenToRemote(unzoomed, 1440f, 270f, isDragActive = false)!!
        val (pz, px, py) = ViewportTransform.computePinchPan(
            current = unzoomed,
            targetZoom = 2.0f,
            focalX = 1440f,
            focalY = 270f,
            dMidX = 0f,
            dMidY = 0f
        )
        val afterPinch = ViewportTransform.compute(
            containerWidth = 1920f,
            containerHeight = 1080f,
            videoWidth = 1920f,
            videoHeight = 1080f,
            mode = DisplayMode.FIT,
            zoom = pz,
            panX = px,
            panY = py
        )
        val focalAfter = ViewportTransform.screenToRemote(afterPinch, 1440f, 270f, isDragActive = false)!!
        assertEquals(focalBefore.first, focalAfter.first, 0.001f)
        assertEquals(focalBefore.second, focalAfter.second, 0.001f)

        // Zoom above MAX_ZOOM clamps to 4.0f
        val overZoom = ViewportTransform.compute(1920f, 1080f, 1920f, 1080f, DisplayMode.FIT, zoom = 8f)
        assertEquals(ViewportTransform.MAX_ZOOM, overZoom.zoom, 0.001f)
    }

    @Test
    fun fillModeAtZoomOne_enablesCanPanAndRevealsCroppedEdges() {
        // Landscape tablet (2560x1600) viewing portrait phone (1080x2400) in FILL mode at 1x zoom
        val fillCentered = ViewportTransform.compute(
            containerWidth = 2560f,
            containerHeight = 1600f,
            videoWidth = 1080f,
            videoHeight = 2400f,
            mode = DisplayMode.FILL
        )
        assertTrue("FILL mode with cropped vertical overflow must allow panning even at 1x zoom", fillCentered.canPan)
        assertEquals(0f, fillCentered.maxPanX, 0.01f)
        assertTrue(fillCentered.maxPanY > 1000f)

        // Pan all the way down (+maxPanY) so the top of the portrait phone (yNorm = 0.0) is visible at y = 0
        val fillTop = ViewportTransform.compute(
            containerWidth = 2560f,
            containerHeight = 1600f,
            videoWidth = 1080f,
            videoHeight = 2400f,
            mode = DisplayMode.FILL,
            panY = fillCentered.maxPanY
        )
        assertEquals(0f, fillTop.contentTop, 0.01f)
        val topTouch = ViewportTransform.screenToRemote(fillTop, 1280f, 0f, isDragActive = false)
        assertNotNull(topTouch)
        assertEquals(0.5f, topTouch!!.first, 0.001f)
        assertEquals(0.0f, topTouch.second, 0.001f)

        // Pan all the way up (-maxPanY) so the bottom of the portrait phone (yNorm = 1.0) is visible at y = 1600
        val fillBottom = ViewportTransform.compute(
            containerWidth = 2560f,
            containerHeight = 1600f,
            videoWidth = 1080f,
            videoHeight = 2400f,
            mode = DisplayMode.FILL,
            panY = -fillCentered.maxPanY
        )
        assertEquals(1600f, fillBottom.contentBottom, 0.01f)
        val bottomTouch = ViewportTransform.screenToRemote(fillBottom, 1280f, 1600f, isDragActive = false)
        assertNotNull(bottomTouch)
        assertEquals(0.5f, bottomTouch!!.first, 0.001f)
        assertEquals(1.0f, bottomTouch.second, 0.001f)
    }
}
