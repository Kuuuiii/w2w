package com.w2w.app.ui.viewer

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.protocol.W2wProtocol
import kotlin.math.roundToInt

class CapturedMouseState {
    var lastButtonsMask: Int = 0
    var residualX: Float = 0f
    var residualY: Float = 0f

    fun coalesceRelativeDelta(rawDx: Float, rawDy: Float): Pair<Int, Int> {
        val accX = residualX + rawDx
        val accY = residualY + rawDy
        val intDx = accX.toInt()
        val intDy = accY.toInt()
        residualX = accX - intDx
        residualY = accY - intDy
        return intDx to intDy
    }
}

fun hasExternalHardwareMouse(): Boolean = runCatching {
    InputDevice.getDeviceIds().any { id ->
        val dev = InputDevice.getDevice(id) ?: return@any false
        val src = dev.sources
        ((src and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE) ||
            ((src and InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE)
    }
}.getOrDefault(false)

fun extractModifierMask(event: KeyEvent): Int {
    var mask = 0
    if (event.isShiftPressed) mask = mask or W2wProtocol.MOD_SHIFT
    if (event.isCtrlPressed) mask = mask or W2wProtocol.MOD_CTRL
    if (event.isAltPressed) mask = mask or W2wProtocol.MOD_ALT
    if (event.isMetaPressed) mask = mask or W2wProtocol.MOD_META
    return mask
}

fun handleCapturedMouseEvent(
    event: MotionEvent,
    state: CapturedMouseState,
    controllerManager: ControllerSessionManager
) {
    val bs = event.buttonState
    var buttonsMask = 0
    if ((bs and MotionEvent.BUTTON_PRIMARY) != 0) buttonsMask = buttonsMask or 0x01
    if ((bs and MotionEvent.BUTTON_SECONDARY) != 0) buttonsMask = buttonsMask or 0x02
    if ((bs and MotionEvent.BUTTON_TERTIARY) != 0) buttonsMask = buttonsMask or 0x04
    if ((bs and MotionEvent.BUTTON_BACK) != 0) buttonsMask = buttonsMask or 0x08
    if ((bs and MotionEvent.BUTTON_FORWARD) != 0) buttonsMask = buttonsMask or 0x10

    val changedMask = buttonsMask xor state.lastButtonsMask
    state.lastButtonsMask = buttonsMask

    when (event.actionMasked) {
        MotionEvent.ACTION_MOVE,
        MotionEvent.ACTION_HOVER_MOVE -> {
            // Drain all batched 240-1000Hz MotionEvent historical samples for jitter-free relative deltas
            var sumX = 0f
            var sumY = 0f
            val historyCount = event.historySize
            for (h in 0 until historyCount) {
                sumX += event.getHistoricalX(h)
                sumY += event.getHistoricalY(h)
            }
            sumX += event.x
            sumY += event.y
            val (dx, dy) = state.coalesceRelativeDelta(sumX, sumY)
            if (dx != 0 || dy != 0 || changedMask != 0) {
                controllerManager.sendGamingMouseRel(
                    dx = dx,
                    dy = dy,
                    buttonsMask = buttonsMask,
                    changedMask = changedMask
                )
            }
        }

        MotionEvent.ACTION_BUTTON_PRESS,
        MotionEvent.ACTION_BUTTON_RELEASE,
        MotionEvent.ACTION_DOWN,
        MotionEvent.ACTION_UP -> {
            controllerManager.sendGamingMouseRel(
                dx = 0,
                dy = 0,
                buttonsMask = buttonsMask,
                changedMask = changedMask
            )
        }

        MotionEvent.ACTION_SCROLL -> {
            val wheelV = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
            val wheelH = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
            if (wheelV != 0 || wheelH != 0) {
                controllerManager.sendGamingMouseRel(
                    dx = 0,
                    dy = 0,
                    buttonsMask = buttonsMask,
                    changedMask = changedMask,
                    wheelV = wheelV,
                    wheelH = wheelH
                )
            }
        }
    }
}
