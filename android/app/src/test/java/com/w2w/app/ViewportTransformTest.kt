package com.w2w.app

import com.w2w.app.media.ActiveContentRect
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.ViewportTransform
import org.junit.Assert.assertEquals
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
}
