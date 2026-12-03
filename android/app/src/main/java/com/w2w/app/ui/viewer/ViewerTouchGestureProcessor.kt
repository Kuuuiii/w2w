package com.w2w.app.ui.viewer

import android.view.MotionEvent
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.setValue
import com.w2w.app.media.ViewportRect
import com.w2w.app.media.ViewportTransform
import com.w2w.app.protocol.PointerAction
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.state.ControlInputMode
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Isolated mutable cursor holder read ONLY inside draw-phase [TouchpadCursorOverlay] or
 * imperative touch/click callbacks so 144/240Hz touch events cause ZERO Compose recompositions.
 */
@Stable
class CursorPositionState {
    var xNorm by mutableFloatStateOf(0.5f)
    var yNorm by mutableFloatStateOf(0.5f)
}

/**
 * Mutable zoom/pan state updated imperatively during 120/165Hz pinch-pan gestures while also
 * driving Compose HUD state and `TouchpadCursorOverlay` redraws.
 */
@Stable
class ViewportZoomPanState {
    var zoom by mutableFloatStateOf(1f)
    var panX by mutableFloatStateOf(0f)
    var panY by mutableFloatStateOf(0f)

    fun reset() {
        zoom = 1f
        panX = 0f
        panY = 0f
    }

    fun update(newZoom: Float, newPanX: Float, newPanY: Float) {
        zoom = newZoom.coerceIn(ViewportTransform.MIN_ZOOM, ViewportTransform.MAX_ZOOM)
        panX = newPanX
        panY = newPanY
    }
}

enum class TwoFingerGestureKind {
    UNDECIDED,
    PINCH_ZOOM_PAN,
    REMOTE_SCROLL
}

class TouchGestureState {
    var downX: Float = 0f
    var downY: Float = 0f
    var lastX: Float = 0f
    var lastY: Float = 0f
    var moved: Boolean = false
    var directDownActive: Boolean = false
    var downTimeMs: Long = 0L

    // Touchpad double-tap-and-hold window dragging state
    var lastSingleTapUpTimeMs: Long = 0L
    var lastSingleTapUpX: Float = 0f
    var lastSingleTapUpY: Float = 0f
    var touchpadDragLocked: Boolean = false

    // Two-finger gesture state (right-click tap, scroll, pinch-zoom 1x-4x, & FILL/zoom pan)
    var twoFingerMode: Boolean = false
    var twoFingerMoved: Boolean = false
    var twoFingerDownTimeMs: Long = 0L
    var twoFingerKind: TwoFingerGestureKind = TwoFingerGestureKind.UNDECIDED
    var twoFingerStartMidX: Float = 0f
    var twoFingerStartMidY: Float = 0f
    var lastTwoFingerMidX: Float = 0f
    var lastTwoFingerMidY: Float = 0f
    var twoFingerStartSpan: Float = 0f
    var lastTwoFingerSpan: Float = 0f
}

private const val TOUCH_TAP_SLOP_PX = 10.0
private const val DOUBLE_TAP_TIMEOUT_MS = 300L
private const val DOUBLE_TAP_SLOP_PX = 72.0
private const val TWO_FINGER_TAP_MAX_MS = 280L
private const val PINCH_ACTIVATION_SLOP_PX = 18f
private const val TWO_FINGER_MOVE_SLOP_PX = 14f
private const val SCROLL_STEP_PX = 6f

fun handleViewerTouch(
    event: MotionEvent,
    viewport: ViewportRect,
    mode: ControlInputMode,
    state: TouchGestureState,
    cursorState: CursorPositionState,
    edgeSnapPx: Float = 0f,
    onPointer: (PointerAction, Float, Float, Int, Float) -> Unit,
    onViewportTransformChange: ((zoom: Float, panX: Float, panY: Float) -> Unit)? = null
) {
    val now = System.currentTimeMillis()

    when (event.actionMasked) {
        MotionEvent.ACTION_DOWN -> {
            state.downX = event.x
            state.downY = event.y
            state.lastX = event.x
            state.lastY = event.y
            state.moved = false
            state.twoFingerMode = false
            state.twoFingerMoved = false
            state.twoFingerKind = TwoFingerGestureKind.UNDECIDED
            state.directDownActive = false
            state.touchpadDragLocked = false
            state.downTimeMs = now

            if (mode == ControlInputMode.DIRECT_TOUCH) {
                val mapped = ViewportTransform.screenToRemote(
                    viewport = viewport,
                    xPx = event.x,
                    yPx = event.y,
                    isDragActive = false,
                    edgeSnapPx = edgeSnapPx
                ) ?: return // Ignore taps deep in black bars outside edge-snap band
                state.directDownActive = true
                cursorState.xNorm = mapped.first.coerceIn(0f, 1f)
                cursorState.yNorm = mapped.second.coerceIn(0f, 1f)
                onPointer(PointerAction.DOWN, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            } else {
                // Touchpad double-tap-and-hold drag: second tap within 300ms presses & holds left button
                val withinDoubleTapTime = (now - state.lastSingleTapUpTimeMs) in 1L..DOUBLE_TAP_TIMEOUT_MS
                val withinDoubleTapDist = hypot(
                    (event.x - state.lastSingleTapUpX).toDouble(),
                    (event.y - state.lastSingleTapUpY).toDouble()
                ) <= DOUBLE_TAP_SLOP_PX
                if (withinDoubleTapTime && withinDoubleTapDist) {
                    state.touchpadDragLocked = true
                    state.lastSingleTapUpTimeMs = 0L
                    onPointer(
                        PointerAction.DOWN,
                        cursorState.xNorm,
                        cursorState.yNorm,
                        W2wProtocol.BUTTON_LEFT,
                        0f
                    )
                }
            }
        }

        MotionEvent.ACTION_POINTER_DOWN -> {
            if (event.pointerCount >= 2) {
                if (state.directDownActive) {
                    onPointer(
                        PointerAction.UP,
                        cursorState.xNorm,
                        cursorState.yNorm,
                        W2wProtocol.BUTTON_LEFT,
                        0f
                    )
                    state.directDownActive = false
                }
                if (state.touchpadDragLocked) {
                    onPointer(
                        PointerAction.UP,
                        cursorState.xNorm,
                        cursorState.yNorm,
                        W2wProtocol.BUTTON_LEFT,
                        0f
                    )
                    state.touchpadDragLocked = false
                }
                val midX = (event.getX(0) + event.getX(1)) * 0.5f
                val midY = (event.getY(0) + event.getY(1)) * 0.5f
                val span = hypot(
                    (event.getX(1) - event.getX(0)).toDouble(),
                    (event.getY(1) - event.getY(0)).toDouble()
                ).toFloat()

                if (!state.twoFingerMode) {
                    state.twoFingerMode = true
                    state.twoFingerMoved = false
                    state.twoFingerDownTimeMs = now
                    state.twoFingerKind = TwoFingerGestureKind.UNDECIDED
                    state.twoFingerStartMidX = midX
                    state.twoFingerStartMidY = midY
                    state.twoFingerStartSpan = span
                }
                state.lastTwoFingerMidX = midX
                state.lastTwoFingerMidY = midY
                state.lastTwoFingerSpan = span
            }
        }

        MotionEvent.ACTION_MOVE -> {
            if (state.twoFingerMode) {
                if (event.pointerCount < 2) {
                    // Wait until all fingers lift after a two-finger gesture so lifting one finger first
                    // does not trigger accidental single-finger cursor drift.
                    return
                }
                val midX = (event.getX(0) + event.getX(1)) * 0.5f
                val midY = (event.getY(0) + event.getY(1)) * 0.5f
                val span = hypot(
                    (event.getX(1) - event.getX(0)).toDouble(),
                    (event.getY(1) - event.getY(0)).toDouble()
                ).toFloat()

                val dMidX = midX - state.lastTwoFingerMidX
                val dMidY = midY - state.lastTwoFingerMidY
                val totalSpanDelta = abs(span - state.twoFingerStartSpan)
                val totalMidDist = hypot(
                    (midX - state.twoFingerStartMidX).toDouble(),
                    (midY - state.twoFingerStartMidY).toDouble()
                ).toFloat()

                if (state.twoFingerKind == TwoFingerGestureKind.UNDECIDED) {
                    if (onViewportTransformChange != null && totalSpanDelta >= PINCH_ACTIVATION_SLOP_PX) {
                        state.twoFingerKind = TwoFingerGestureKind.PINCH_ZOOM_PAN
                        state.twoFingerMoved = true
                    } else if (totalMidDist >= TWO_FINGER_MOVE_SLOP_PX) {
                        state.twoFingerMoved = true
                        state.twoFingerKind = if (onViewportTransformChange != null && viewport.canPan) {
                            TwoFingerGestureKind.PINCH_ZOOM_PAN
                        } else {
                            TwoFingerGestureKind.REMOTE_SCROLL
                        }
                    }
                } else if (state.twoFingerKind == TwoFingerGestureKind.REMOTE_SCROLL &&
                    onViewportTransformChange != null &&
                    totalSpanDelta >= PINCH_ACTIVATION_SLOP_PX * 1.6f
                ) {
                    // Allow escalating into pinch-zoom smoothly if fingers spread clearly
                    state.twoFingerKind = TwoFingerGestureKind.PINCH_ZOOM_PAN
                }

                when (state.twoFingerKind) {
                    TwoFingerGestureKind.PINCH_ZOOM_PAN -> {
                        val scaleFactor = if (state.lastTwoFingerSpan > 12f && span > 12f) {
                            (span / state.lastTwoFingerSpan).coerceIn(0.5f, 2.0f)
                        } else {
                            1f
                        }
                        val targetZoom = (viewport.zoom * scaleFactor).coerceIn(
                            ViewportTransform.MIN_ZOOM,
                            ViewportTransform.MAX_ZOOM
                        )
                        val (nextZoom, nextPanX, nextPanY) = ViewportTransform.computePinchPan(
                            current = viewport,
                            targetZoom = targetZoom,
                            focalX = midX,
                            focalY = midY,
                            dMidX = dMidX,
                            dMidY = dMidY
                        )
                        onViewportTransformChange?.invoke(nextZoom, nextPanX, nextPanY)
                        state.lastTwoFingerMidX = midX
                        state.lastTwoFingerMidY = midY
                        state.lastTwoFingerSpan = span
                    }

                    TwoFingerGestureKind.REMOTE_SCROLL -> {
                        if (abs(dMidY) > SCROLL_STEP_PX) {
                            state.lastTwoFingerMidY = midY
                            state.lastTwoFingerMidX = midX
                            state.lastTwoFingerSpan = span
                            onPointer(
                                PointerAction.SCROLL,
                                cursorState.xNorm,
                                cursorState.yNorm,
                                W2wProtocol.BUTTON_LEFT,
                                dMidY / 120f
                            )
                        }
                    }

                    TwoFingerGestureKind.UNDECIDED -> Unit
                }
                return
            }

            if (mode == ControlInputMode.DIRECT_TOUCH) {
                if (!state.directDownActive) return
                val historyCount = event.historySize
                for (h in 0 until historyCount) {
                    val hx = event.getHistoricalX(h)
                    val hy = event.getHistoricalY(h)
                    val mapped = ViewportTransform.screenToRemote(
                        viewport = viewport,
                        xPx = hx,
                        yPx = hy,
                        isDragActive = true
                    ) ?: continue
                    val nx = mapped.first.coerceIn(0f, 1f)
                    val ny = mapped.second.coerceIn(0f, 1f)
                    if (abs(nx - cursorState.xNorm) > 0.0002f || abs(ny - cursorState.yNorm) > 0.0002f) {
                        cursorState.xNorm = nx
                        cursorState.yNorm = ny
                        onPointer(PointerAction.MOVE, nx, ny, W2wProtocol.BUTTON_LEFT, 0f)
                    }
                }
                val mapped = ViewportTransform.screenToRemote(
                    viewport = viewport,
                    xPx = event.x,
                    yPx = event.y,
                    isDragActive = true
                ) ?: return
                cursorState.xNorm = mapped.first.coerceIn(0f, 1f)
                cursorState.yNorm = mapped.second.coerceIn(0f, 1f)
                onPointer(PointerAction.MOVE, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            } else {
                // Drain 240-1000Hz batched historical samples so zero intermediate touchpad motion is dropped
                var totalDx = 0f
                var totalDy = 0f
                val historyCount = event.historySize
                for (h in 0 until historyCount) {
                    val hx = event.getHistoricalX(h)
                    val hy = event.getHistoricalY(h)
                    totalDx += hx - state.lastX
                    totalDy += hy - state.lastY
                    state.lastX = hx
                    state.lastY = hy
                    if (!state.moved && hypot((hx - state.downX).toDouble(), (hy - state.downY).toDouble()) > TOUCH_TAP_SLOP_PX) {
                        state.moved = true
                    }
                }
                totalDx += event.x - state.lastX
                totalDy += event.y - state.lastY
                state.lastX = event.x
                state.lastY = event.y
                if (!state.moved && hypot((event.x - state.downX).toDouble(), (event.y - state.downY).toDouble()) > TOUCH_TAP_SLOP_PX) {
                    state.moved = true
                }
                val (dNormX, dNormY) = ViewportTransform.touchpadDeltaToNorm(viewport, totalDx, totalDy, gain = 1.4f)
                val nx = (cursorState.xNorm + dNormX).coerceIn(0f, 1f)
                val ny = (cursorState.yNorm + dNormY).coerceIn(0f, 1f)
                cursorState.xNorm = nx
                cursorState.yNorm = ny
                onPointer(PointerAction.MOVE, nx, ny, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_POINTER_UP -> {
            // Re-anchor remaining two pointers if >= 3 fingers were down
            if (state.twoFingerMode && event.pointerCount >= 3) {
                val upIndex = event.actionIndex
                val p0 = if (upIndex == 0) 1 else 0
                val p1 = when {
                    upIndex == 0 -> 2
                    upIndex == 1 -> 2
                    else -> 1
                }
                state.lastTwoFingerMidX = (event.getX(p0) + event.getX(p1)) * 0.5f
                state.lastTwoFingerMidY = (event.getY(p0) + event.getY(p1)) * 0.5f
                state.lastTwoFingerSpan = hypot(
                    (event.getX(p1) - event.getX(p0)).toDouble(),
                    (event.getY(p1) - event.getY(p0)).toDouble()
                ).toFloat()
            }
        }

        MotionEvent.ACTION_UP -> {
            val cx = cursorState.xNorm
            val cy = cursorState.yNorm
            if (state.twoFingerMode) {
                val elapsed = now - state.twoFingerDownTimeMs
                if (elapsed < TWO_FINGER_TAP_MAX_MS && !state.twoFingerMoved) {
                    onPointer(PointerAction.DOWN, cx, cy, W2wProtocol.BUTTON_RIGHT, 0f)
                    onPointer(PointerAction.UP, cx, cy, W2wProtocol.BUTTON_RIGHT, 0f)
                }
                state.twoFingerMode = false
                state.twoFingerMoved = false
                state.twoFingerKind = TwoFingerGestureKind.UNDECIDED
                return
            }

            if (mode == ControlInputMode.DIRECT_TOUCH) {
                if (!state.directDownActive) return
                state.directDownActive = false
                val mapped = ViewportTransform.screenToRemote(
                    viewport = viewport,
                    xPx = event.x,
                    yPx = event.y,
                    isDragActive = true
                ) ?: (cx to cy)
                cursorState.xNorm = mapped.first.coerceIn(0f, 1f)
                cursorState.yNorm = mapped.second.coerceIn(0f, 1f)
                onPointer(PointerAction.UP, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            } else if (state.touchpadDragLocked) {
                state.touchpadDragLocked = false
                onPointer(PointerAction.UP, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
            } else if (!state.moved) {
                state.lastSingleTapUpTimeMs = now
                state.lastSingleTapUpX = event.x
                state.lastSingleTapUpY = event.y
                onPointer(PointerAction.DOWN, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
                onPointer(PointerAction.UP, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_CANCEL -> {
            if (state.directDownActive) {
                onPointer(
                    PointerAction.UP,
                    cursorState.xNorm,
                    cursorState.yNorm,
                    W2wProtocol.BUTTON_LEFT,
                    0f
                )
                state.directDownActive = false
            }
            if (state.touchpadDragLocked) {
                onPointer(
                    PointerAction.UP,
                    cursorState.xNorm,
                    cursorState.yNorm,
                    W2wProtocol.BUTTON_LEFT,
                    0f
                )
                state.touchpadDragLocked = false
            }
            state.twoFingerMode = false
            state.twoFingerMoved = false
            state.twoFingerKind = TwoFingerGestureKind.UNDECIDED
        }
    }
}
