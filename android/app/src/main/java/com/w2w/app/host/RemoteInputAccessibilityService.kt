package com.w2w.app.host

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Path
import android.os.Handler
import android.os.Looper
import android.view.accessibility.AccessibilityEvent
import com.w2w.app.protocol.W2wProtocol
import kotlin.math.hypot

/**
 * 被控端无障碍输入注入服务。
 *
 * 每次执行手势或系统导航前校验 HostSessionController.isRemoteInputAuthorized()，
 * 仅在已批准且屏幕共享进行中才执行注入。
 */
class RemoteInputAccessibilityService : AccessibilityService() {

    private val mainHandler = Handler(Looper.getMainLooper())
    private var isPointerDown = false
    private var downX = 0f
    private var downY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var downTimeMs = 0L

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // 仅提供按需手势与导航注入，不窃取或读取任何屏幕窗口文字内容
    }

    override fun onInterrupt() {
        isPointerDown = false
    }

    override fun onDestroy() {
        if (instance === this) {
            instance = null
        }
        super.onDestroy()
    }

    private fun handlePointerEvent(event: W2wProtocol.ControlMessage.PointerEvent) {
        if (!HostSessionController.isRemoteInputAuthorized()) return

        val metrics = resources.displayMetrics
        val x = (event.xNorm.coerceIn(0f, 1f) * metrics.widthPixels).coerceIn(1f, (metrics.widthPixels - 1).toFloat())
        val y = (event.yNorm.coerceIn(0f, 1f) * metrics.heightPixels).coerceIn(1f, (metrics.heightPixels - 1).toFloat())

        when (event.action) {
            W2wProtocol.PointerAction.DOWN -> {
                isPointerDown = true
                downX = x
                downY = y
                lastX = x
                lastY = y
                downTimeMs = System.currentTimeMillis()
            }

            W2wProtocol.PointerAction.MOVE -> {
                if (isPointerDown) {
                    lastX = x
                    lastY = y
                }
            }

            W2wProtocol.PointerAction.UP -> {
                if (!isPointerDown) {
                    performTap(x, y, 60L)
                    return
                }
                isPointerDown = false
                val elapsed = (System.currentTimeMillis() - downTimeMs).coerceIn(50L, 1200L)
                val dist = hypot((x - downX).toDouble(), (y - downY).toDouble())
                if (dist < 18.0) {
                    // 短按或长按
                    val tapDuration = if (elapsed >= 450L) elapsed else 60L
                    performTap(x, y, tapDuration)
                } else {
                    // 拖拽 / 滑动
                    val swipeDuration = elapsed.coerceIn(120L, 650L)
                    performSwipe(downX, downY, x, y, swipeDuration)
                }
            }

            W2wProtocol.PointerAction.SCROLL -> {
                val dy = (event.deltaY * 220f).coerceIn(-metrics.heightPixels * 0.45f, metrics.heightPixels * 0.45f)
                val endY = (y + dy).coerceIn(20f, (metrics.heightPixels - 20).toFloat())
                performSwipe(x, y, x, endY, 180L)
            }
        }
    }

    private fun handleNavAction(action: W2wProtocol.NavActionType) {
        if (!HostSessionController.isRemoteInputAuthorized()) return
        val globalAction = when (action) {
            W2wProtocol.NavActionType.BACK -> GLOBAL_ACTION_BACK
            W2wProtocol.NavActionType.HOME -> GLOBAL_ACTION_HOME
            W2wProtocol.NavActionType.RECENTS -> GLOBAL_ACTION_RECENTS
            W2wProtocol.NavActionType.POWER_DIALOG -> GLOBAL_ACTION_POWER_DIALOG
            W2wProtocol.NavActionType.NOTIFICATIONS -> GLOBAL_ACTION_NOTIFICATIONS
        }
        performGlobalAction(globalAction)
    }

    private fun performTap(x: Float, y: Float, durationMs: Long) {
        val path = Path().apply { moveTo(x, y) }
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs)
        dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, null)
    }

    private fun performSwipe(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Long) {
        val path = Path().apply {
            moveTo(x1, y1)
            lineTo(x2, y2)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs)
        dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, null)
    }

    companion object {
        @Volatile
        private var instance: RemoteInputAccessibilityService? = null

        fun isServiceEnabled(): Boolean = instance != null

        fun dispatchPointerEvent(event: W2wProtocol.ControlMessage.PointerEvent) {
            val svc = instance ?: return
            svc.mainHandler.post { svc.handlePointerEvent(event) }
        }

        fun dispatchNavAction(action: W2wProtocol.NavActionType) {
            val svc = instance ?: return
            svc.mainHandler.post { svc.handleNavAction(action) }
        }
    }
}
