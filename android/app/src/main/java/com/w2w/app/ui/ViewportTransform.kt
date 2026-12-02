package com.w2w.app.ui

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
 * Computed geometry of the remote video frame inside the local viewer container.
 *
 * In [DisplayMode.FIT], `[contentLeft..contentRight, contentTop..contentBottom]` lies inside
 * `[0..containerWidth, 0..containerHeight]`.
 * In [DisplayMode.FILL], the content rect extends beyond one axis of the container (center-cropped
 * to match `MediaCodec.VIDEO_SCALING_MODE_SCALE_TO_FIT_WITH_CROPPING`).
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
    val activeContentRect: ActiveContentRect = ActiveContentRect()
) {
    val contentRight: Float get() = contentLeft + contentWidth
    val contentBottom: Float get() = contentTop + contentHeight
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
 * coordinates (`0.0..1.0`), supporting [DisplayMode.FIT], [DisplayMode.FILL], black-bar hit testing,
 * active-drag clamping, and optional host `DisplayInfo` active-content sub-rectangles.
 */
object ViewportTransform {

    fun compute(
        containerWidth: Float,
        containerHeight: Float,
        videoWidth: Float,
        videoHeight: Float,
        mode: DisplayMode,
        activeRect: ActiveContentRect = ActiveContentRect()
    ): ViewportRect {
        val cw = containerWidth.coerceAtLeast(1f)
        val ch = containerHeight.coerceAtLeast(1f)
        val vw = if (videoWidth > 0f) videoWidth else cw
        val vh = if (videoHeight > 0f) videoHeight else ch

        val scaleX = cw / vw
        val scaleY = ch / vh
        val scale = when (mode) {
            DisplayMode.FIT -> minOf(scaleX, scaleY)
            DisplayMode.FILL -> maxOf(scaleX, scaleY)
        }

        val contentW = (vw * scale).coerceAtLeast(1f)
        val contentH = (vh * scale).coerceAtLeast(1f)
        val contentLeft = (cw - contentW) * 0.5f
        val contentTop = (ch - contentH) * 0.5f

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
            activeContentRect = sanitizedActive
        )
    }

    /**
     * Inverse mapping: convert a local container touch coordinate `(xPx, yPx)` to remote
     * normalized coordinates `(xNorm, yNorm)` in `[0f, 1f]`.
     *
     * - When [isDragActive] is `false` (i.e. `ACTION_DOWN`): touches falling in letterbox/pillarbox
     *   black bars (or outside a non-full `activeContentRect`) return `null` so accidental black-bar
     *   taps are ignored.
     * - When [isDragActive] is `true` (i.e. `ACTION_MOVE` / `ACTION_UP` during an active drag):
     *   coordinates outside the content region clamp smoothly to `[0f, 1f]`.
     */
    fun screenToRemote(
        viewport: ViewportRect,
        xPx: Float,
        yPx: Float,
        isDragActive: Boolean
    ): Pair<Float, Float>? {
        if (!isDragActive && viewport.displayMode == DisplayMode.FIT) {
            if (xPx < viewport.contentLeft ||
                xPx > viewport.contentRight ||
                yPx < viewport.contentTop ||
                yPx > viewport.contentBottom
            ) {
                return null
            }
        }

        val frameX = (xPx - viewport.contentLeft) / viewport.contentWidth.coerceAtLeast(1f)
        val frameY = (yPx - viewport.contentTop) / viewport.contentHeight.coerceAtLeast(1f)

        val ar = viewport.activeContentRect
        if (!isDragActive && !ar.isFullFrame) {
            if (frameX < ar.left || frameX > ar.right || frameY < ar.top || frameY > ar.bottom) {
                return null
            }
        }

        val remoteX = ((frameX - ar.left) / ar.width).coerceIn(0f, 1f)
        val remoteY = ((frameY - ar.top) / ar.height).coerceIn(0f, 1f)
        return remoteX to remoteY
    }

    /**
     * Forward mapping: convert remote normalized coordinates `(xNorm, yNorm)` into local container
     * pixel coordinates `(xPx, yPx)` (used to position the virtual Touchpad cursor accurately).
     */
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

    /**
     * Convert a local finger displacement `(dxPx, dyPx)` into isotropic remote normalized deltas
     * so 1 pixel of horizontal or vertical finger movement moves the visible remote cursor by
     * the exact same visual screen distance on both axes regardless of aspect ratio.
     */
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

    /**
     * Compute source and destination integer rectangles for Canvas JPEG fallback rendering
     * matching both [DisplayMode.FIT] (letterbox) and [DisplayMode.FILL] (center-crop).
     */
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

        // FILL: center-crop source bitmap to match canvas aspect ratio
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
