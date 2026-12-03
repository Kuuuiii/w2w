package com.w2w.app.ui.viewer

import android.os.Build
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.media.ViewportRect
import com.w2w.app.media.ViewportTransform

/**
 * Zero-copy hardware video `SurfaceView` with uncapped native refresh rate, Android 8+ Pointer Capture,
 * and hardware keyboard HID pass-through.
 */
@Composable
fun ViewerSurfaceCanvas(
    modifier: Modifier,
    maxDisplayRefreshHz: Float,
    controllerManager: ControllerSessionManager,
    capturedMouseState: CapturedMouseState,
    isConnectedProvider: () -> Boolean,
    showTextInputProvider: () -> Boolean,
    onSurfaceViewCreated: (SurfaceView) -> Unit
) {
    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            SurfaceView(ctx).apply {
                isFocusable = true
                isFocusableInTouchMode = true
                onSurfaceViewCreated(this)

                setOnCapturedPointerListener { view, event ->
                    if (!isConnectedProvider()) return@setOnCapturedPointerListener false
                    handleCapturedMouseEvent(event, capturedMouseState, controllerManager)
                    controllerManager.setPointerCaptured(view.hasPointerCapture())
                    true
                }

                setOnKeyListener { view, keyCode, event ->
                    if (!isConnectedProvider() || showTextInputProvider()) return@setOnKeyListener false
                    if (keyCode == KeyEvent.KEYCODE_VOLUME_UP || keyCode == KeyEvent.KEYCODE_VOLUME_DOWN) {
                        return@setOnKeyListener false
                    }
                    val pressed = when (event.action) {
                        KeyEvent.ACTION_DOWN -> true
                        KeyEvent.ACTION_UP -> false
                        else -> return@setOnKeyListener false
                    }
                    if (pressed && event.repeatCount > 0) {
                        return@setOnKeyListener true
                    }
                    // Ctrl+Alt+G releases mouse capture cleanly while keeping Esc usable in games
                    if (pressed && keyCode == KeyEvent.KEYCODE_G &&
                        event.isCtrlPressed && event.isAltPressed && view.hasPointerCapture()
                    ) {
                        runCatching { view.releasePointerCapture() }
                        controllerManager.setPointerCaptured(false)
                        return@setOnKeyListener true
                    }
                    val mods = extractModifierMask(event)
                    controllerManager.sendGamingHardwareKey(
                        androidKeyCode = keyCode,
                        scanCode = event.scanCode,
                        pressed = pressed,
                        modifiers = mods
                    )
                }

                holder.addCallback(object : SurfaceHolder.Callback {
                    override fun surfaceCreated(holder: SurfaceHolder) {
                        requestSurfaceMaxRefresh(holder.surface, maxDisplayRefreshHz)
                        val frame = holder.surfaceFrame
                        controllerManager.attachSurface(
                            surface = holder.surface,
                            width = frame?.width() ?: width,
                            height = frame?.height() ?: height
                        )
                    }

                    override fun surfaceChanged(
                        holder: SurfaceHolder,
                        format: Int,
                        width: Int,
                        height: Int
                    ) {
                        requestSurfaceMaxRefresh(holder.surface, maxDisplayRefreshHz)
                        controllerManager.attachSurface(
                            surface = holder.surface,
                            width = width,
                            height = height
                        )
                    }

                    override fun surfaceDestroyed(holder: SurfaceHolder) {
                        controllerManager.attachSurface(null)
                    }
                })
            }
        }
    )
}

/**
 * Draw-only composable for the virtual touchpad cursor: reads [CursorPositionState] ONLY inside
 * [Canvas]'s draw lambda so 240Hz pointer movement causes zero Compose recompositions or relayouts.
 */
@Composable
fun TouchpadCursorOverlay(
    cursorState: CursorPositionState,
    viewport: ViewportRect
) {
    Canvas(modifier = Modifier.fillMaxSize()) {
        val (sx, sy) = ViewportTransform.remoteToScreen(
            viewport = viewport,
            xNorm = cursorState.xNorm,
            yNorm = cursorState.yNorm
        )
        val radiusPx = 10.dp.toPx()
        val center = Offset(sx, sy)
        drawCircle(
            color = Color.White.copy(alpha = 0.9f),
            radius = radiusPx,
            center = center
        )
        drawCircle(
            color = Color.Black.copy(alpha = 0.45f),
            radius = radiusPx,
            center = center,
            style = Stroke(width = 1.5.dp.toPx())
        )
    }
}

private fun requestSurfaceMaxRefresh(surface: Surface, maxRefreshHz: Float) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && surface.isValid) {
        val hz = maxRefreshHz.coerceIn(60f, 240f)
        runCatching {
            surface.setFrameRate(
                hz,
                Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
            )
        }
    }
}
