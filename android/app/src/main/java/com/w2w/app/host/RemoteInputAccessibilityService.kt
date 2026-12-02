package com.w2w.app.host

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.graphics.Path
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.os.SystemClock
import android.util.DisplayMetrics
import android.view.Display
import android.view.ViewConfiguration
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import com.w2w.app.protocol.W2wProtocol
import kotlin.math.hypot

/**
 * Millisecond-level continuous touch & system navigation injection engine.
 *
 * - Queries live physical display bounds (`WindowManager.maximumWindowMetrics.bounds` on API 30+,
 *   `getRealMetrics` on API 26-29) so coordinates match `ScreenCaptureService` 1:1 even with
 *   cutouts or OEM display scaling.
 * - Dedicated `HandlerThread("w2w-touch-injector", THREAD_PRIORITY_URGENT_DISPLAY)` driving a
 *   `willContinue = true` stroke state machine (`minSdk = 26`).
 * - Verifies `HostSessionController.isRemoteInputAuthorized()` before every dispatch.
 */
class RemoteInputAccessibilityService : AccessibilityService() {

    private enum class TouchState {
        IDLE,
        DISPATCHING,
        HOLDING
    }

    private var injectorThread: HandlerThread? = null
    private var injectorHandler: Handler? = null

    // All state below is accessed exclusively on `injectorThread`
    private var touchState: TouchState = TouchState.IDLE
    private var activeStroke: GestureDescription.StrokeDescription? = null
    private var isPointerDown: Boolean = false
    private var downX: Float = 0f
    private var downY: Float = 0f
    private var lastDispatchedX: Float = 0f
    private var lastDispatchedY: Float = 0f
    private var hasPendingMove: Boolean = false
    private var pendingMoveX: Float = 0f
    private var pendingMoveY: Float = 0f
    private var hasPendingUp: Boolean = false
    private var pendingUpX: Float = 0f
    private var pendingUpY: Float = 0f
    private var hadCancelledMidTap: Boolean = false
    private var strokeGen: Long = 0L
    private var lastActivityUptimeMs: Long = 0L
    private var touchSlopPx: Float = 18f

    // Coalesced scroll accumulator
    private var scrollScheduled: Boolean = false
    private var pendingScrollDeltaY: Float = 0f
    private var pendingScrollX: Float = 0f
    private var pendingScrollY: Float = 0f

    private val keepaliveRunnable = Runnable { onLongPressKeepaliveTick() }
    private val watchdogRunnable = Runnable { onIdleWatchdogExpired() }
    private val flushScrollRunnable = Runnable { flushCoalescedScroll() }

    override fun onServiceConnected() {
        super.onServiceConnected()
        touchSlopPx = runCatching {
            ViewConfiguration.get(this).scaledTouchSlop.toFloat().coerceAtLeast(12f)
        }.getOrDefault(18f)

        val thread = HandlerThread("w2w-touch-injector", Process.THREAD_PRIORITY_URGENT_DISPLAY).apply {
            start()
        }
        injectorThread = thread
        injectorHandler = Handler(thread.looper)
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // Strictly gesture & navigation injection only; never inspects screen text/nodes.
    }

    override fun onInterrupt() {
        postOnInjector { finalizeActiveStrokeImmediately() }
    }

    override fun onDestroy() {
        if (instance === this) {
            instance = null
        }
        val handler = injectorHandler
        if (handler != null) {
            handler.removeCallbacksAndMessages(null)
            handler.post { finalizeActiveStrokeImmediately() }
        }
        injectorThread?.quitSafely()
        injectorThread = null
        injectorHandler = null
        super.onDestroy()
    }

    private fun postOnInjector(block: () -> Unit) {
        val handler = injectorHandler ?: return
        handler.post(block)
    }

    private fun queryPhysicalDisplayBounds(): Pair<Int, Int> {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = wm.maximumWindowMetrics.bounds
            val w = bounds.width().takeIf { it > 0 } ?: 1080
            val h = bounds.height().takeIf { it > 0 } ?: 1920
            return w to h
        }
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
        val metrics = DisplayMetrics()
        if (display != null) {
            @Suppress("DEPRECATION")
            display.getRealMetrics(metrics)
        } else {
            @Suppress("DEPRECATION")
            wm.defaultDisplay?.getRealMetrics(metrics)
        }
        val w = metrics.widthPixels.takeIf { it > 0 } ?: 1080
        val h = metrics.heightPixels.takeIf { it > 0 } ?: 1920
        return w to h
    }

    private fun handlePointerEventOnInjector(event: W2wProtocol.ControlMessage.PointerEvent) {
        if (!HostSessionController.isRemoteInputAuthorized()) {
            finalizeActiveStrokeImmediately()
            return
        }

        val (widthPx, heightPx) = queryPhysicalDisplayBounds()
        val x = (event.xNorm.coerceIn(0f, 1f) * widthPx).coerceIn(1f, (widthPx - 1).toFloat())
        val y = (event.yNorm.coerceIn(0f, 1f) * heightPx).coerceIn(1f, (heightPx - 1).toFloat())

        when (event.action) {
            W2wProtocol.PointerAction.DOWN -> onPointerDown(x, y)
            W2wProtocol.PointerAction.MOVE -> onPointerMove(x, y)
            W2wProtocol.PointerAction.UP -> onPointerUp(x, y)
            W2wProtocol.PointerAction.SCROLL -> onPointerScroll(x, y, event.deltaY, heightPx)
        }
    }

    private fun onPointerDown(x: Float, y: Float) {
        if (isPointerDown || activeStroke != null) {
            finalizeActiveStrokeImmediately()
        }
        cancelPendingScroll()

        isPointerDown = true
        downX = x
        downY = y
        lastDispatchedX = x
        lastDispatchedY = y
        hasPendingMove = false
        hasPendingUp = false
        hadCancelledMidTap = false
        lastActivityUptimeMs = SystemClock.uptimeMillis()
        strokeGen++

        val path = Path().apply { moveTo(x, y) }
        val stroke = GestureDescription.StrokeDescription(path, 0L, DOWN_STROKE_MS, true)
        activeStroke = stroke
        dispatchContinuousStroke(stroke, strokeGen, isFinal = false)
        rescheduleWatchdog()
    }

    private fun onPointerMove(x: Float, y: Float) {
        // Ignore hover MOVE events when pointer is not down
        if (!isPointerDown) return
        lastActivityUptimeMs = SystemClock.uptimeMillis()
        rescheduleWatchdog()

        // Coalesce into single latest-point slot
        pendingMoveX = x
        pendingMoveY = y
        hasPendingMove = true

        if (touchState == TouchState.HOLDING) {
            flushNextChainedStroke()
        }
    }

    private fun onPointerUp(x: Float, y: Float) {
        if (!isPointerDown) {
            if (hadCancelledMidTap) {
                hadCancelledMidTap = false
                dispatchTapFallback(x, y)
            }
            return
        }

        // Snap UP to DOWN if total movement is within touchSlop for crisp taps
        val dist = hypot((x - downX).toDouble(), (y - downY).toDouble())
        val finalX = if (dist < touchSlopPx) downX else x
        val finalY = if (dist < touchSlopPx) downY else y

        if (hadCancelledMidTap || activeStroke == null) {
            resetTouchStateLocked()
            dispatchTapFallback(finalX, finalY)
            return
        }

        hasPendingMove = false
        hasPendingUp = true
        pendingUpX = finalX
        pendingUpY = finalY

        if (touchState == TouchState.HOLDING) {
            flushNextChainedStroke()
        }
    }

    private fun flushNextChainedStroke() {
        val currentStroke = activeStroke ?: run {
            resetTouchStateLocked()
            return
        }

        if (!HostSessionController.isRemoteInputAuthorized()) {
            finalizeActiveStrokeImmediately()
            return
        }

        cancelKeepalive()

        if (hasPendingUp) {
            hasPendingUp = false
            val targetX = pendingUpX
            val targetY = pendingUpY
            val path = Path().apply {
                moveTo(lastDispatchedX, lastDispatchedY)
                if (targetX != lastDispatchedX || targetY != lastDispatchedY) {
                    lineTo(targetX, targetY)
                }
            }
            val nextStroke = currentStroke.continueStroke(path, 0L, UP_STROKE_MS, false)
            activeStroke = nextStroke
            lastDispatchedX = targetX
            lastDispatchedY = targetY
            dispatchContinuousStroke(nextStroke, strokeGen, isFinal = true)
            return
        }

        if (hasPendingMove) {
            hasPendingMove = false
            val targetX = pendingMoveX
            val targetY = pendingMoveY
            val path = Path().apply {
                moveTo(lastDispatchedX, lastDispatchedY)
                if (targetX != lastDispatchedX || targetY != lastDispatchedY) {
                    lineTo(targetX, targetY)
                }
            }
            val nextStroke = currentStroke.continueStroke(path, 0L, MOVE_STROKE_MS, true)
            activeStroke = nextStroke
            lastDispatchedX = targetX
            lastDispatchedY = targetY
            dispatchContinuousStroke(nextStroke, strokeGen, isFinal = false)
            return
        }

        touchState = TouchState.HOLDING
        scheduleKeepalive()
    }

    private fun dispatchContinuousStroke(
        stroke: GestureDescription.StrokeDescription,
        gen: Long,
        isFinal: Boolean
    ) {
        val handler = injectorHandler ?: return
        touchState = TouchState.DISPATCHING
        val gesture = GestureDescription.Builder().addStroke(stroke).build()
        val accepted = runCatching {
            dispatchGesture(
                gesture,
                object : GestureResultCallback() {
                    override fun onCompleted(gestureDescription: GestureDescription?) {
                        if (gen != strokeGen) return
                        if (isFinal) {
                            resetTouchStateLocked()
                        } else {
                            flushNextChainedStroke()
                        }
                    }

                    override fun onCancelled(gestureDescription: GestureDescription?) {
                        if (gen != strokeGen) return
                        if (isFinal) {
                            resetTouchStateLocked()
                            return
                        }
                        val draggedDist = hypot(
                            (lastDispatchedX - downX).toDouble(),
                            (lastDispatchedY - downY).toDouble()
                        )
                        val shouldTapFallback = isPointerDown && draggedDist < touchSlopPx
                        if (hasPendingUp) {
                            val upX = pendingUpX
                            val upY = pendingUpY
                            resetTouchStateLocked()
                            if (shouldTapFallback) {
                                dispatchTapFallback(upX, upY)
                            }
                        } else {
                            activeStroke = null
                            touchState = TouchState.IDLE
                            cancelKeepalive()
                            hadCancelledMidTap = shouldTapFallback
                        }
                    }
                },
                handler
            )
        }.getOrDefault(false)

        if (!accepted) {
            val draggedDist = hypot((lastDispatchedX - downX).toDouble(), (lastDispatchedY - downY).toDouble())
            val tapFallback = isPointerDown && !isFinal && draggedDist < touchSlopPx
            activeStroke = null
            touchState = TouchState.IDLE
            cancelKeepalive()
            if (isFinal) {
                resetTouchStateLocked()
            } else {
                hadCancelledMidTap = tapFallback
            }
        }
    }

    private fun onLongPressKeepaliveTick() {
        if (!isPointerDown || touchState != TouchState.HOLDING) return
        if (!HostSessionController.isRemoteInputAuthorized()) {
            finalizeActiveStrokeImmediately()
            return
        }
        val elapsedIdle = SystemClock.uptimeMillis() - lastActivityUptimeMs
        if (elapsedIdle >= IDLE_WATCHDOG_MS) {
            finalizeActiveStrokeImmediately()
            return
        }
        val currentStroke = activeStroke ?: return
        val path = Path().apply { moveTo(lastDispatchedX, lastDispatchedY) }
        val keepaliveStroke = currentStroke.continueStroke(path, 0L, KEEPALIVE_STROKE_MS, true)
        activeStroke = keepaliveStroke
        dispatchContinuousStroke(keepaliveStroke, strokeGen, isFinal = false)
    }

    private fun onIdleWatchdogExpired() {
        if (isPointerDown || activeStroke != null) {
            finalizeActiveStrokeImmediately()
        }
    }

    private fun finalizeActiveStrokeImmediately() {
        val currentStroke = activeStroke
        val fx = lastDispatchedX
        val fy = lastDispatchedY
        val gen = ++strokeGen
        resetTouchStateLocked()

        if (currentStroke != null) {
            runCatching {
                val path = Path().apply { moveTo(fx, fy) }
                val endStroke = currentStroke.continueStroke(path, 0L, UP_STROKE_MS, false)
                dispatchGesture(
                    GestureDescription.Builder().addStroke(endStroke).build(),
                    null,
                    injectorHandler
                )
            }
        }
        @Suppress("UNUSED_VARIABLE")
        val _gen = gen
    }

    private fun resetTouchStateLocked() {
        cancelKeepalive()
        cancelWatchdog()
        touchState = TouchState.IDLE
        activeStroke = null
        isPointerDown = false
        hasPendingMove = false
        hasPendingUp = false
        hadCancelledMidTap = false
    }

    private fun dispatchTapFallback(x: Float, y: Float) {
        if (!HostSessionController.isRemoteInputAuthorized()) return
        val path = Path().apply { moveTo(x, y) }
        val stroke = GestureDescription.StrokeDescription(path, 0L, TAP_FALLBACK_MS, false)
        runCatching {
            dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, injectorHandler)
        }
    }

    private fun onPointerScroll(x: Float, y: Float, deltaY: Float, heightPx: Int) {
        // Never cancel an active continuous touch stroke with a scroll gesture
        if (isPointerDown || touchState != TouchState.IDLE) return
        val dy = (deltaY * 180f).coerceIn(-heightPx * 0.45f, heightPx * 0.45f)
        pendingScrollX = x
        pendingScrollY = y
        pendingScrollDeltaY = (pendingScrollDeltaY + dy).coerceIn(-heightPx * 0.45f, heightPx * 0.45f)
        if (!scrollScheduled) {
            scrollScheduled = true
            injectorHandler?.postDelayed(flushScrollRunnable, SCROLL_COALESCE_MS)
        }
    }

    private fun flushCoalescedScroll() {
        scrollScheduled = false
        val dy = pendingScrollDeltaY
        pendingScrollDeltaY = 0f
        if (kotlin.math.abs(dy) < 2f) return
        if (!HostSessionController.isRemoteInputAuthorized()) return
        if (isPointerDown || touchState != TouchState.IDLE) return

        val (_, heightPx) = queryPhysicalDisplayBounds()
        val startX = pendingScrollX
        val startY = pendingScrollY
        val endY = (startY + dy).coerceIn(20f, (heightPx - 20).toFloat())
        val path = Path().apply {
            moveTo(startX, startY)
            lineTo(startX, endY)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, SCROLL_SWIPE_MS, false)
        runCatching {
            dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, injectorHandler)
        }
    }

    private fun cancelPendingScroll() {
        scrollScheduled = false
        pendingScrollDeltaY = 0f
        injectorHandler?.removeCallbacks(flushScrollRunnable)
    }

    private fun scheduleKeepalive() {
        injectorHandler?.removeCallbacks(keepaliveRunnable)
        injectorHandler?.postDelayed(keepaliveRunnable, KEEPALIVE_INTERVAL_MS)
    }

    private fun cancelKeepalive() {
        injectorHandler?.removeCallbacks(keepaliveRunnable)
    }

    private fun rescheduleWatchdog() {
        injectorHandler?.removeCallbacks(watchdogRunnable)
        injectorHandler?.postDelayed(watchdogRunnable, IDLE_WATCHDOG_MS)
    }

    private fun cancelWatchdog() {
        injectorHandler?.removeCallbacks(watchdogRunnable)
    }

    private fun handleNavActionOnInjector(action: W2wProtocol.NavActionType) {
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

    companion object {
        private const val DOWN_STROKE_MS = 8L
        private const val MOVE_STROKE_MS = 10L
        private const val UP_STROKE_MS = 1L
        private const val TAP_FALLBACK_MS = 16L
        private const val KEEPALIVE_INTERVAL_MS = 300L
        private const val KEEPALIVE_STROKE_MS = 35L
        private const val IDLE_WATCHDOG_MS = 4000L
        private const val SCROLL_COALESCE_MS = 16L
        private const val SCROLL_SWIPE_MS = 40L

        @Volatile
        private var instance: RemoteInputAccessibilityService? = null

        fun isServiceEnabled(): Boolean = instance != null

        fun dispatchPointerEvent(event: W2wProtocol.ControlMessage.PointerEvent) {
            val svc = instance ?: return
            svc.postOnInjector { svc.handlePointerEventOnInjector(event) }
        }

        fun dispatchNavAction(action: W2wProtocol.NavActionType) {
            val svc = instance ?: return
            svc.postOnInjector { svc.handleNavActionOnInjector(action) }
        }

        fun cancelActiveGesture() {
            val svc = instance ?: return
            svc.postOnInjector { svc.finalizeActiveStrokeImmediately() }
        }
    }
}
