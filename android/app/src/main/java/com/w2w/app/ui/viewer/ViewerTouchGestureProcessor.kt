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

class TouchGestureState {
    var downX: Float = 0f
    var downY: Float = 0f
    var lastX: Float = 0f
    var lastY: Float = 0f
    var lastTwoFingerY: Float = 0f
    var moved: Boolean = false
    var twoFingerMode: Boolean = false
    var directDownActive: Boolean = false
    var downTimeMs: Long = 0L
}

fun handleViewerTouch(
    event: MotionEvent,
    viewport: ViewportRect,
    mode: ControlInputMode,
    state: TouchGestureState,
    cursorState: CursorPositionState,
    onPointer: (PointerAction, Float, Float, Int, Float) -> Unit
) {
    when (event.actionMasked) {
        MotionEvent.ACTION_DOWN -> {
            state.downX = event.x
            state.downY = event.y
            state.lastX = event.x
            state.lastY = event.y
            state.moved = false
            state.twoFingerMode = false
            state.directDownActive = false
            state.downTimeMs = System.currentTimeMillis()
            if (mode == ControlInputMode.DIRECT_TOUCH) {
                val mapped = ViewportTransform.screenToRemote(
                    viewport = viewport,
                    xPx = event.x,
                    yPx = event.y,
                    isDragActive = false
                ) ?: return // Ignore taps on black bars
                state.directDownActive = true
                cursorState.xNorm = mapped.first.coerceIn(0f, 1f)
                cursorState.yNorm = mapped.second.coerceIn(0f, 1f)
                onPointer(PointerAction.DOWN, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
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
                state.twoFingerMode = true
                state.lastTwoFingerY = (event.getY(0) + event.getY(1)) * 0.5f
            }
        }

        MotionEvent.ACTION_MOVE -> {
            if (state.twoFingerMode && event.pointerCount >= 2) {
                val midY = (event.getY(0) + event.getY(1)) * 0.5f
                val deltaPx = midY - state.lastTwoFingerY
                if (abs(deltaPx) > 6f) {
                    state.lastTwoFingerY = midY
                    onPointer(
                        PointerAction.SCROLL,
                        cursorState.xNorm,
                        cursorState.yNorm,
                        W2wProtocol.BUTTON_LEFT,
                        deltaPx / 120f
                    )
                }
                return
            }

            if (mode == ControlInputMode.DIRECT_TOUCH) {
                if (!state.directDownActive) return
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
                val dx = event.x - state.lastX
                val dy = event.y - state.lastY
                state.lastX = event.x
                state.lastY = event.y
                if (hypot((event.x - state.downX).toDouble(), (event.y - state.downY).toDouble()) > 10.0) {
                    state.moved = true
                }
                val (dNormX, dNormY) = ViewportTransform.touchpadDeltaToNorm(viewport, dx, dy, gain = 1.4f)
                val nx = (cursorState.xNorm + dNormX).coerceIn(0f, 1f)
                val ny = (cursorState.yNorm + dNormY).coerceIn(0f, 1f)
                cursorState.xNorm = nx
                cursorState.yNorm = ny
                onPointer(PointerAction.MOVE, nx, ny, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_UP -> {
            val cx = cursorState.xNorm
            val cy = cursorState.yNorm
            if (state.twoFingerMode) {
                val elapsed = System.currentTimeMillis() - state.downTimeMs
                if (elapsed < 260L && !state.moved) {
                    onPointer(PointerAction.DOWN, cx, cy, W2wProtocol.BUTTON_RIGHT, 0f)
                    onPointer(PointerAction.UP, cx, cy, W2wProtocol.BUTTON_RIGHT, 0f)
                }
                state.twoFingerMode = false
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
            } else if (!state.moved) {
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
            state.twoFingerMode = false
        }
    }
}
