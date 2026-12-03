package com.w2w.app.media

import kotlin.math.roundToInt

/**
 * How the remote video stream is fitted inside the local viewer container.
 */
enum class DisplayMode {
    /** Letterbox / pillarbox preserving full remote frame with zero cropping. */
    FIT,

    /** Center-crop filling the entire viewer container with zero black bars. */
    FILL
}

/**
 * Normalized active region `[left..right, top..bottom]` within the encoded video frame
 * (defaults to the entire frame `0..1, 0..1`).
 */
data class ActiveContentRect(
    val left: Float = 0f,
    val top: Float = 0f,
    val right: Float = 1f,
    val bottom: Float = 1f
) {
    val width: Float get() = (right - left).coerceAtLeast(0.0001f)
    val height: Float get() = (bottom - top).coerceAtLeast(0.0001f)
    val isFullFrame: Boolean
        get() = left <= 0.0001f && top <= 0.0001f && right >= 0.9999f && bottom >= 0.9999f
}

/**
 * Computed geometry of the remote video frame inside the local viewer container,
 * including optional pinch-zoom (`1.0x..4.0x`) and pan offset (supported in zoomed FIT
 * and both zoomed/unzoomed FILL modes whenever content exceeds the container bounds).
 */
data class ViewportRect(
    val containerWidth: Float,
    val containerHeight: Float,
    val videoWidth: Float,
    val videoHeight: Float,
    val displayMode: DisplayMode,
    val contentLeft: Float,
    val contentTop: Float,
    val contentWidth: Float,
    val contentHeight: Float,
    val activeContentRect: ActiveContentRect = ActiveContentRect(),
    val zoom: Float = 1f,
    val panX: Float = 0f,
    val panY: Float = 0f,
    val maxPanX: Float = 0f,
    val maxPanY: Float = 0f
) {
    val contentRight: Float get() = contentLeft + contentWidth
    val contentBottom: Float get() = contentTop + contentHeight
    val canPan: Boolean get() = maxPanX > 0.5f || maxPanY > 0.5f
    val isZoomed: Boolean get() = zoom > 1.001f
}

/**
 * Integer source/destination draw rectangles for Canvas JPEG fallback rendering.
 */
data class JpegDrawRects(
    val srcLeft: Int,
    val srcTop: Int,
    val srcRight: Int,
    val srcBottom: Int,
    val dstLeft: Int,
    val dstTop: Int,
    val dstRight: Int,
    val dstBottom: Int
)

/**
 * Pure, framework-independent viewport mapping between local screen pixels and remote normalized
 * coordinates (`0.0..1.0`), supporting [DisplayMode.FIT], [DisplayMode.FILL], pinch-zoom (`1x..4x`),
 * bounded panning, black-bar hit testing, active-drag clamping, and optional host `DisplayInfo`
 * active-content sub-rectangles.
 */
object ViewportTransform {

    const val MIN_ZOOM: Float = 1f
    const val MAX_ZOOM: Float = 4f

    fun clampedPan(
        panX: Float,
        panY: Float,
        maxPanX: Float,
        maxPanY: Float
    ): Pair<Float, Float> {
        val mx = maxPanX.coerceAtLeast(0f)
        val my = maxPanY.coerceAtLeast(0f)
        return panX.coerceIn(-mx, mx) to panY.coerceIn(-my, my)
    }

    /**
     * Computes updated `(zoom, panX, panY)` when pinching/panning around focal point `(focalX, focalY)`
     * with midpoint translation `(dMidX, dMidY)`, keeping the video pixel under the fingers stationary.
     */
    fun computePinchPan(
        current: ViewportRect,
        targetZoom: Float,
        focalX: Float,
        focalY: Float,
        dMidX: Float,
        dMidY: Float
    ): Triple<Float, Float, Float> {
        val nextZoom = targetZoom.coerceIn(MIN_ZOOM, MAX_ZOOM)
        val scaleFactor = nextZoom / current.zoom.coerceAtLeast(MIN_ZOOM)
        val halfW = current.containerWidth * 0.5f
        val halfH = current.containerHeight * 0.5f

        val rawPanX = current.panX * scaleFactor + (focalX - halfW) * (1f - scaleFactor) + dMidX
        val rawPanY = current.panY * scaleFactor + (focalY - halfH) * (1f - scaleFactor) + dMidY

        val nextVp = compute(
            containerWidth = current.containerWidth,
            containerHeight = current.containerHeight,
            videoWidth = current.videoWidth,
            videoHeight = current.videoHeight,
            mode = current.displayMode,
            activeRect = current.activeContentRect,
            zoom = nextZoom,
            panX = rawPanX,
            panY = rawPanY
        )
        return Triple(nextVp.zoom, nextVp.panX, nextVp.panY)
    }

    fun compute(
        containerWidth: Float,
        containerHeight: Float,
        videoWidth: Float,
        videoHeight: Float,
        mode: DisplayMode,
        activeRect: ActiveContentRect = ActiveContentRect(),
        zoom: Float = 1f,
        panX: Float = 0f,
        panY: Float = 0f
    ): ViewportRect {
        val cw = containerWidth.coerceAtLeast(1f)
        val ch = containerHeight.coerceAtLeast(1f)
        val vw = if (videoWidth > 0f) videoWidth else cw
        val vh = if (videoHeight > 0f) videoHeight else ch
        val clampedZoom = zoom.coerceIn(MIN_ZOOM, MAX_ZOOM)

        val scaleX = cw / vw
        val scaleY = ch / vh
        val baseScale = when (mode) {
            DisplayMode.FIT -> minOf(scaleX, scaleY)
            DisplayMode.FILL -> maxOf(scaleX, scaleY)
        }

        val contentW = (vw * baseScale * clampedZoom).coerceAtLeast(1f)
        val contentH = (vh * baseScale * clampedZoom).coerceAtLeast(1f)
        val maxPanX = ((contentW - cw) * 0.5f).coerceAtLeast(0f)
        val maxPanY = ((contentH - ch) * 0.5f).coerceAtLeast(0f)
        val (clampedX, clampedY) = clampedPan(panX, panY, maxPanX, maxPanY)

        val contentLeft = (cw - contentW) * 0.5f + clampedX
        val contentTop = (ch - contentH) * 0.5f + clampedY

        val sanitizedActive = sanitizeActiveRect(activeRect)
        return ViewportRect(
            containerWidth = cw,
            containerHeight = ch,
            videoWidth = vw,
            videoHeight = vh,
            displayMode = mode,
            contentLeft = contentLeft,
            contentTop = contentTop,
            contentWidth = contentW,
            contentHeight = contentH,
            activeContentRect = sanitizedActive,
            zoom = clampedZoom,
            panX = clampedX,
            panY = clampedY,
            maxPanX = maxPanX,
            maxPanY = maxPanY
        )
    }

    fun screenToRemote(
        viewport: ViewportRect,
        xPx: Float,
        yPx: Float,
        isDragActive: Boolean,
        edgeSnapPx: Float = 0f
    ): Pair<Float, Float>? {
        val snap = edgeSnapPx.coerceAtLeast(0f)
        if (!isDragActive && viewport.displayMode == DisplayMode.FIT) {
            if (xPx < viewport.contentLeft - snap ||
                xPx > viewport.contentRight + snap ||
                yPx < viewport.contentTop - snap ||
                yPx > viewport.contentBottom + snap
            ) {
                return null
            }
        }

        val frameX = (xPx - viewport.contentLeft) / viewport.contentWidth.coerceAtLeast(1f)
        val frameY = (yPx - viewport.contentTop) / viewport.contentHeight.coerceAtLeast(1f)

        val ar = viewport.activeContentRect
        if (!isDragActive && !ar.isFullFrame) {
            val snapNormX = snap / viewport.contentWidth.coerceAtLeast(1f)
            val snapNormY = snap / viewport.contentHeight.coerceAtLeast(1f)
            if (frameX < ar.left - snapNormX ||
                frameX > ar.right + snapNormX ||
                frameY < ar.top - snapNormY ||
                frameY > ar.bottom + snapNormY
            ) {
                return null
            }
        }

        val remoteX = ((frameX - ar.left) / ar.width).coerceIn(0f, 1f)
        val remoteY = ((frameY - ar.top) / ar.height).coerceIn(0f, 1f)
        return remoteX to remoteY
    }

    fun remoteToScreen(
        viewport: ViewportRect,
        xNorm: Float,
        yNorm: Float
    ): Pair<Float, Float> {
        val ar = viewport.activeContentRect
        val frameX = ar.left + xNorm.coerceIn(0f, 1f) * ar.width
        val frameY = ar.top + yNorm.coerceIn(0f, 1f) * ar.height
        val screenX = (viewport.contentLeft + frameX * viewport.contentWidth)
            .coerceIn(0f, viewport.containerWidth)
        val screenY = (viewport.contentTop + frameY * viewport.contentHeight)
            .coerceIn(0f, viewport.containerHeight)
        return screenX to screenY
    }

    fun touchpadDeltaToNorm(
        viewport: ViewportRect,
        dxPx: Float,
        dyPx: Float,
        gain: Float = 1.4f
    ): Pair<Float, Float> {
        val ar = viewport.activeContentRect
        val activeW = (viewport.contentWidth * ar.width).coerceAtLeast(1f)
        val activeH = (viewport.contentHeight * ar.height).coerceAtLeast(1f)
        return ((dxPx * gain) / activeW) to ((dyPx * gain) / activeH)
    }

    fun computeJpegRects(
        canvasWidth: Int,
        canvasHeight: Int,
        bitmapWidth: Int,
        bitmapHeight: Int,
        mode: DisplayMode
    ): JpegDrawRects {
        val cw = canvasWidth.coerceAtLeast(1)
        val ch = canvasHeight.coerceAtLeast(1)
        val bw = bitmapWidth.coerceAtLeast(1)
        val bh = bitmapHeight.coerceAtLeast(1)

        if (mode == DisplayMode.FIT) {
            val vp = compute(cw.toFloat(), ch.toFloat(), bw.toFloat(), bh.toFloat(), DisplayMode.FIT)
            return JpegDrawRects(
                srcLeft = 0,
                srcTop = 0,
                srcRight = bw,
                srcBottom = bh,
                dstLeft = vp.contentLeft.roundToInt().coerceIn(0, cw),
                dstTop = vp.contentTop.roundToInt().coerceIn(0, ch),
                dstRight = vp.contentRight.roundToInt().coerceIn(0, cw),
                dstBottom = vp.contentBottom.roundToInt().coerceIn(0, ch)
            )
        }

        val canvasAspect = cw.toFloat() / ch.toFloat()
        val bmpAspect = bw.toFloat() / bh.toFloat()
        return if (bmpAspect > canvasAspect) {
            val cropW = (bh * canvasAspect).roundToInt().coerceIn(1, bw)
            val left = (bw - cropW) / 2
            JpegDrawRects(
                srcLeft = left,
                srcTop = 0,
                srcRight = left + cropW,
                srcBottom = bh,
                dstLeft = 0,
                dstTop = 0,
                dstRight = cw,
                dstBottom = ch
            )
        } else {
            val cropH = (bw / canvasAspect).roundToInt().coerceIn(1, bh)
            val top = (bh - cropH) / 2
            JpegDrawRects(
                srcLeft = 0,
                srcTop = top,
                srcRight = bw,
                srcBottom = top + cropH,
                dstLeft = 0,
                dstTop = 0,
                dstRight = cw,
                dstBottom = ch
            )
        }
    }

    private fun sanitizeActiveRect(rect: ActiveContentRect): ActiveContentRect {
        val l = rect.left.coerceIn(0f, 0.99f)
        val t = rect.top.coerceIn(0f, 0.99f)
        val r = rect.right.coerceIn(l + 0.01f, 1f)
        val b = rect.bottom.coerceIn(t + 0.01f, 1f)
        return ActiveContentRect(l, t, r, b)
    }
}
