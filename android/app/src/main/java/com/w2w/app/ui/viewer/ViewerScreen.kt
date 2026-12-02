package com.w2w.app.ui.viewer

import android.content.pm.ActivityInfo
import android.view.InputDevice
import android.view.MotionEvent
import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInteropFilter
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.IntSize
import com.w2w.app.controller.ControllerConnState
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.controller.ControllerSessionSnapshot
import com.w2w.app.i18n.findActivity
import com.w2w.app.media.ActiveContentRect
import com.w2w.app.media.DisplayCapabilitiesProvider
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.ViewportTransform
import com.w2w.app.state.ControlInputMode

@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun ViewerScreen(
    snapshot: ControllerSessionSnapshot,
    inputMode: ControlInputMode,
    privacyMaskEnabled: Boolean,
    controllerManager: ControllerSessionManager,
    onToggleInputMode: () -> Unit,
    onToggleGamingMode: () -> Unit,
    onToggleAudio: () -> Unit,
    onDisconnect: () -> Unit
) {
    val context = LocalContext.current
    val density = LocalDensity.current

    var containerSize by remember { mutableStateOf(IntSize(1, 1)) }
    var displayMode by remember { mutableStateOf(DisplayMode.FIT) }
    var orientationMode by remember { mutableStateOf(ViewerOrientationMode.AUTO) }
    var showToolbar by remember { mutableStateOf(true) }
    var showTextInput by remember { mutableStateOf(false) }
    var textDraft by remember { mutableStateOf("") }
    var surfaceViewRef by remember { mutableStateOf<SurfaceView?>(null) }

    val cursorState = remember { CursorPositionState() }
    val touchState = remember { TouchGestureState() }
    val capturedMouseState = remember { CapturedMouseState() }

    val maxDisplayRefreshHz = remember(context) {
        context.findActivity()?.let { DisplayCapabilitiesProvider.findPreferredMaxRefreshMode(it).second } ?: 120f
    }

    val activeContentRect = remember(snapshot.displayInfo) {
        snapshot.displayInfo?.let { info ->
            ActiveContentRect(
                left = info.contentLeft,
                top = info.contentTop,
                right = info.contentRight,
                bottom = info.contentBottom
            )
        } ?: ActiveContentRect()
    }

    val viewport = remember(
        containerSize,
        snapshot.videoWidth,
        snapshot.videoHeight,
        displayMode,
        activeContentRect
    ) {
        ViewportTransform.compute(
            containerWidth = containerSize.width.toFloat(),
            containerHeight = containerSize.height.toFloat(),
            videoWidth = snapshot.videoWidth.toFloat(),
            videoHeight = snapshot.videoHeight.toFloat(),
            mode = displayMode,
            activeRect = activeContentRect
        )
    }

    LaunchedEffect(displayMode) {
        controllerManager.setDisplayMode(displayMode)
    }

    LaunchedEffect(snapshot.gamingModeEnabled, snapshot.state) {
        val sv = surfaceViewRef ?: return@LaunchedEffect
        if (snapshot.state != ControllerConnState.CONNECTED || !snapshot.gamingModeEnabled) {
            if (sv.hasPointerCapture()) {
                runCatching { sv.releasePointerCapture() }
            }
            controllerManager.setPointerCaptured(false)
        } else if (hasExternalHardwareMouse()) {
            sv.requestFocus()
            runCatching { sv.requestPointerCapture() }
            controllerManager.setPointerCaptured(sv.hasPointerCapture())
        }
    }

    // Request uncapped native max refresh rate while viewing; restore on exit
    DisposableEffect(Unit) {
        val activity = context.findActivity()
        val window = activity?.window
        val prevRate = window?.attributes?.preferredRefreshRate ?: 0f
        val prevModeId = window?.attributes?.preferredDisplayModeId ?: 0
        if (activity != null && window != null) {
            runCatching {
                val (bestModeId, bestHz) = DisplayCapabilitiesProvider.findPreferredMaxRefreshMode(activity)
                val lp = window.attributes
                lp.preferredRefreshRate = bestHz
                if (bestModeId != 0) {
                    lp.preferredDisplayModeId = bestModeId
                }
                window.attributes = lp
            }
        }
        onDispose {
            surfaceViewRef?.let { sv ->
                if (sv.hasPointerCapture()) {
                    runCatching { sv.releasePointerCapture() }
                }
            }
            controllerManager.setPointerCaptured(false)
            if (window != null) {
                runCatching {
                    val lp = window.attributes
                    lp.preferredRefreshRate = prevRate
                    lp.preferredDisplayModeId = prevModeId
                    window.attributes = lp
                }
            }
            activity?.let { act ->
                if (act.requestedOrientation != ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED) {
                    act.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                }
            }
        }
    }

    val latestInputMode by rememberUpdatedState(inputMode)
    val latestViewport by rememberUpdatedState(viewport)
    val latestConnected by rememberUpdatedState(snapshot.state == ControllerConnState.CONNECTED)
    val latestGamingMode by rememberUpdatedState(snapshot.gamingModeEnabled)
    val latestShowTextInput by rememberUpdatedState(showTextInput)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black)
            .onSizeChanged { containerSize = it }
    ) {
        val surfaceModifier = if (displayMode == DisplayMode.FIT && containerSize.width > 1 && containerSize.height > 1) {
            with(density) {
                Modifier
                    .align(Alignment.Center)
                    .size(
                        width = viewport.contentWidth.toDp(),
                        height = viewport.contentHeight.toDp()
                    )
            }
        } else {
            Modifier.fillMaxSize()
        }

        ViewerSurfaceCanvas(
            modifier = surfaceModifier,
            maxDisplayRefreshHz = maxDisplayRefreshHz,
            controllerManager = controllerManager,
            capturedMouseState = capturedMouseState,
            isConnectedProvider = { latestConnected },
            showTextInputProvider = { latestShowTextInput },
            onSurfaceViewCreated = { surfaceViewRef = it }
        )

        // Fullscreen touch interception layer covering both video & black bars (below HUD/toolbar)
        Box(
            modifier = Modifier
                .fillMaxSize()
                .pointerInteropFilter { event ->
                    if (!latestConnected) return@pointerInteropFilter false
                    if (latestGamingMode &&
                        event.actionMasked == MotionEvent.ACTION_DOWN &&
                        (event.source and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE
                    ) {
                        surfaceViewRef?.let { sv ->
                            if (!sv.hasPointerCapture()) {
                                sv.requestFocus()
                                runCatching { sv.requestPointerCapture() }
                                controllerManager.setPointerCaptured(sv.hasPointerCapture())
                                return@pointerInteropFilter true
                            }
                        }
                    }
                    handleViewerTouch(
                        event = event,
                        viewport = latestViewport,
                        mode = latestInputMode,
                        state = touchState,
                        cursorState = cursorState,
                        onPointer = { action, nx, ny, button, dy ->
                            controllerManager.sendPointer(action, nx, ny, button, dy)
                        }
                    )
                    true
                }
        )

        if (inputMode == ControlInputMode.TOUCHPAD && snapshot.state == ControllerConnState.CONNECTED) {
            TouchpadCursorOverlay(cursorState = cursorState, viewport = viewport)
        }

        ViewerTopHud(
            modifier = Modifier.align(Alignment.TopCenter),
            snapshot = snapshot,
            displayMode = displayMode,
            orientationMode = orientationMode,
            privacyMaskEnabled = privacyMaskEnabled,
            onToggleToolbar = { showToolbar = !showToolbar },
            onToggleAudio = onToggleAudio,
            onToggleGamingMode = onToggleGamingMode,
            onTogglePointerCapture = {
                val sv = surfaceViewRef ?: return@ViewerTopHud
                if (sv.hasPointerCapture()) {
                    runCatching { sv.releasePointerCapture() }
                    controllerManager.setPointerCaptured(false)
                } else {
                    sv.requestFocus()
                    runCatching { sv.requestPointerCapture() }
                    controllerManager.setPointerCaptured(sv.hasPointerCapture())
                }
            },
            onToggleDisplayMode = {
                displayMode = if (displayMode == DisplayMode.FIT) DisplayMode.FILL else DisplayMode.FIT
            },
            onCycleOrientation = {
                val next = orientationMode.next()
                orientationMode = next
                context.findActivity()?.requestedOrientation = next.toActivityOrientation()
            },
            onDisconnect = onDisconnect
        )

        if (snapshot.state != ControllerConnState.CONNECTED) {
            ViewerConnectingOverlay(
                modifier = Modifier.align(Alignment.Center),
                snapshot = snapshot,
                privacyMaskEnabled = privacyMaskEnabled,
                onDisconnect = onDisconnect
            )
        }

        if (showToolbar && snapshot.state == ControllerConnState.CONNECTED) {
            ViewerBottomToolbar(
                modifier = Modifier.align(Alignment.BottomCenter),
                snapshot = snapshot,
                inputMode = inputMode,
                showTextInput = showTextInput,
                textDraft = textDraft,
                cursorState = cursorState,
                controllerManager = controllerManager,
                onTextDraftChanged = { textDraft = it },
                onToggleTextInput = { showTextInput = !showTextInput },
                onToggleInputMode = onToggleInputMode
            )
        }
    }
}
