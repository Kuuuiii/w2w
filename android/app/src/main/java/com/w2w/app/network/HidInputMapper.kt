package com.w2w.app.network

import android.view.KeyEvent

/**
 * Android KeyEvent / Linux scan-code to USB HID Usage Page 0x07 mapper.
 */
object HidInputMapper {

    fun androidKeyToHidUsage(keyCode: Int, scanCode: Int = 0): Int {
        return when (keyCode) {
            in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x04 + (keyCode - KeyEvent.KEYCODE_A)
            in KeyEvent.KEYCODE_1..KeyEvent.KEYCODE_9 -> 0x1E + (keyCode - KeyEvent.KEYCODE_1)
            KeyEvent.KEYCODE_0 -> 0x27
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> 0x28
            KeyEvent.KEYCODE_ESCAPE -> 0x29
            KeyEvent.KEYCODE_DEL -> 0x2A
            KeyEvent.KEYCODE_TAB -> 0x2B
            KeyEvent.KEYCODE_SPACE -> 0x2C
            KeyEvent.KEYCODE_MINUS -> 0x2D
            KeyEvent.KEYCODE_EQUALS -> 0x2E
            KeyEvent.KEYCODE_LEFT_BRACKET -> 0x2F
            KeyEvent.KEYCODE_RIGHT_BRACKET -> 0x30
            KeyEvent.KEYCODE_BACKSLASH -> 0x31
            KeyEvent.KEYCODE_SEMICOLON -> 0x33
            KeyEvent.KEYCODE_APOSTROPHE -> 0x34
            KeyEvent.KEYCODE_GRAVE -> 0x35
            KeyEvent.KEYCODE_COMMA -> 0x36
            KeyEvent.KEYCODE_PERIOD -> 0x37
            KeyEvent.KEYCODE_SLASH -> 0x38
            KeyEvent.KEYCODE_CAPS_LOCK -> 0x39
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x3A + (keyCode - KeyEvent.KEYCODE_F1)
            KeyEvent.KEYCODE_INSERT -> 0x49
            KeyEvent.KEYCODE_MOVE_HOME -> 0x4A
            KeyEvent.KEYCODE_PAGE_UP -> 0x4B
            KeyEvent.KEYCODE_FORWARD_DEL -> 0x4C
            KeyEvent.KEYCODE_MOVE_END -> 0x4D
            KeyEvent.KEYCODE_PAGE_DOWN -> 0x4E
            KeyEvent.KEYCODE_DPAD_RIGHT -> 0x4F
            KeyEvent.KEYCODE_DPAD_LEFT -> 0x50
            KeyEvent.KEYCODE_DPAD_DOWN -> 0x51
            KeyEvent.KEYCODE_DPAD_UP -> 0x52
            KeyEvent.KEYCODE_CTRL_LEFT -> 0xE0
            KeyEvent.KEYCODE_SHIFT_LEFT -> 0xE1
            KeyEvent.KEYCODE_ALT_LEFT -> 0xE2
            KeyEvent.KEYCODE_META_LEFT -> 0xE3
            KeyEvent.KEYCODE_CTRL_RIGHT -> 0xE4
            KeyEvent.KEYCODE_SHIFT_RIGHT -> 0xE5
            KeyEvent.KEYCODE_ALT_RIGHT -> 0xE6
            KeyEvent.KEYCODE_META_RIGHT -> 0xE7
            else -> linuxScanCodeToHidUsage(scanCode)
        }
    }

    fun linuxScanCodeToHidUsage(scanCode: Int): Int = when (scanCode) {
        1 -> 0x29 // ESC
        in 2..10 -> 0x1E + (scanCode - 2) // 1..9
        11 -> 0x27 // 0
        14 -> 0x2A // Backspace
        15 -> 0x2B // Tab
        28 -> 0x28 // Enter
        57 -> 0x2C // Space
        16 -> 0x14 // Q
        17 -> 0x1A // W
        18 -> 0x08 // E
        19 -> 0x15 // R
        30 -> 0x04 // A
        31 -> 0x16 // S
        32 -> 0x07 // D
        33 -> 0x09 // F
        42 -> 0xE1 // LShift
        29 -> 0xE0 // LCtrl
        56 -> 0xE2 // LAlt
        else -> 0
    }
}

/**
 * 6-KRO active key tracker for Gaming Mode keyboard input (`W2I KeyScan`).
 */
class SixKroKeyTracker {
    private val active = ByteArray(6)

    data class Snapshot(
        val activeCount: Int,
        val activeKeys: ByteArray
    )

    @Synchronized
    fun onKey(hidUsage: Int, pressed: Boolean): Snapshot {
        val code = (hidUsage and 0xFF).toByte()
        if (code != 0.toByte() && hidUsage in 0x04..0xDD) {
            if (pressed) {
                var alreadyPresent = false
                var emptyIdx = -1
                for (i in 0 until 6) {
                    if (active[i] == code) {
                        alreadyPresent = true
                        break
                    }
                    if (active[i] == 0.toByte() && emptyIdx < 0) {
                        emptyIdx = i
                    }
                }
                if (!alreadyPresent) {
                    val slot = if (emptyIdx >= 0) emptyIdx else 5
                    active[slot] = code
                }
            } else {
                for (i in 0 until 6) {
                    if (active[i] == code) active[i] = 0
                }
            }
        }
        val packed = ByteArray(6)
        var count = 0
        for (i in 0 until 6) {
            val k = active[i]
            if (k != 0.toByte()) {
                packed[count++] = k
            }
        }
        System.arraycopy(packed, 0, active, 0, 6)
        return Snapshot(count, packed)
    }

    @Synchronized
    fun clear() {
        for (i in 0 until 6) active[i] = 0
    }
}
