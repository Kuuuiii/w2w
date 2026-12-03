package com.w2w.app.ui.viewer

import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Rect
import android.os.Build
import android.view.InputDevice
import android.view.MotionEvent
import android.view.SurfaceView
import android.view.ViewTreeObserver
import android.view.Window
import android.view.WindowManager
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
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
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.w2w.app.controller.ControllerConnState
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.controller.ControllerSessionSnapshot
import com.w2w.app.i18n.findActivity
import com.w2w.app.media.ActiveContentRect
import com.w2w.app.media.DisplayCapabilitiesProvider
import com.w2w.app.media.DisplayMode
import com.w2w.app.media.ViewportTransform
import com.w2w.app.state.ControlInputMode
import kotlinx.coroutines.delay
import kotlin.math.abs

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
    val configuration = LocalConfiguration.current
    val localView = LocalView.current
    val isLandscape = configuration.orientation == Configuration.ORIENTATION_LANDSCAPE

    var rootSize by remember { mutableStateOf(IntSize(1, 1)) }
    var stageSize by remember { mutableStateOf(IntSize(1, 1)) }
    var displayMode by remember { mutableStateOf(DisplayMode.FIT) }
    var orientationMode by remember { mutableStateOf(ViewerOrientationMode.AUTO) }
    var hudExpanded by remember { mutableStateOf(true) }
    var userInteractedWithHud by remember { mutableStateOf(false) }
    var showConnectHint by remember { mutableStateOf(false) }
    var showToolbar by remember { mutableStateOf(false) }
    var showTextInput by remember { mutableStateOf(false) }
    var textDraft by remember { mutableStateOf("") }
    var surfaceViewRef by remember { mutableStateOf<SurfaceView?>(null) }

    val cursorState = remember { CursorPositionState() }
    val zoomPanState = remember { ViewportZoomPanState() }
    val touchState = remember { TouchGestureState() }
    val capturedMouseState = remember { CapturedMouseState() }
    val edgeSnapPx = remember(density) { with(density) { 12.dp.toPx() } }
    val maxExclusionHeightPx = remember(density) { with(density) { 196.dp.roundToPx() } }
    val edgeExclusionWidthPx = remember(density) { with(density) { 28.dp.roundToPx() } }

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
        stageSize,
        snapshot.videoWidth,
        snapshot.videoHeight,
        displayMode,
        activeContentRect,
        zoomPanState.zoom,
        zoomPanState.panX,
        zoomPanState.panY
    ) {
        ViewportTransform.compute(
            containerWidth = stageSize.width.toFloat(),
            containerHeight = stageSize.height.toFloat(),
            videoWidth = snapshot.videoWidth.toFloat(),
            videoHeight = snapshot.videoHeight.toFloat(),
            mode = displayMode,
            activeRect = activeContentRect,
            zoom = zoomPanState.zoom,
            panX = zoomPanState.panX,
            panY = zoomPanState.panY
        )
    }

    LaunchedEffect(displayMode, viewport.zoom, viewport.panX, viewport.panY) {
        if (zoomPanState.panX != viewport.panX || zoomPanState.panY != viewport.panY) {
            zoomPanState.update(viewport.zoom, viewport.panX, viewport.panY)
        }
        controllerManager.setViewportTransform(displayMode, viewport.zoom, viewport.panX, viewport.panY)
    }

    // API 29+: exclude <=200dp along left & right edges so dragging Windows scrollbars
    // does not accidentally trigger Android's system back gesture.
    DisposableEffect(localView, rootSize) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && rootSize.width > 0 && rootSize.height > 0) {
            val h = minOf(rootSize.height, maxExclusionHeightPx)
            val top = ((rootSize.height - h) / 2).coerceAtLeast(0)
            val bottom = top + h
            val w = minOf(edgeExclusionWidthPx, rootSize.width / 4).coerceAtLeast(1)
            localView.systemGestureExclusionRects = listOf(
                Rect(0, top, w, bottom),
                Rect(rootSize.width - w, top, rootSize.width, bottom)
            )
        }
        onDispose {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                localView.systemGestureExclusionRects = emptyList()
            }
        }
    }

    // Auto-collapse top HUD 2.5s after connecting so 100% of the remote screen is unobstructed;
    // respect manual HUD interactions so we never yank the menu away while the user is using it.
    LaunchedEffect(snapshot.state) {
        if (snapshot.state == ControllerConnState.CONNECTED) {
            userInteractedWithHud = false
            showConnectHint = true
            delay(2500L)
            if (!userInteractedWithHud) {
                hudExpanded = false
            }
            delay(1500L)
            showConnectHint = false
        } else {
            zoomPanState.reset()
            hudExpanded = true
            userInteractedWithHud = false
            showToolbar = false
            showTextInput = false
            showConnectHint = false
        }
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

    val lifecycleOwner = LocalLifecycleOwner.current
    val latestShowTextInput by rememberUpdatedState(showTextInput)

    // Re-enforce immersive system-bar hiding across orientation changes and soft-keyboard dismissal
    LaunchedEffect(isLandscape, showTextInput) {
        if (!showTextInput) {
            val window = context.findActivity()?.window ?: return@LaunchedEffect
            applyViewerImmersiveBars(window)
        }
    }

    // Re-enforce immersive system-bar hiding when returning from background, permission sheets,
    // or notification shade pulls on OEM ROMs (ColorOS/RealmeUI, HarmonyOS, MIUI, OneUI).
    DisposableEffect(lifecycleOwner, localView) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME && !latestShowTextInput) {
                context.findActivity()?.window?.let { applyViewerImmersiveBars(it) }
            }
        }
        val focusListener = ViewTreeObserver.OnWindowFocusChangeListener { hasFocus ->
            if (hasFocus && !latestShowTextInput) {
                context.findActivity()?.window?.let { applyViewerImmersiveBars(it) }
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        localView.viewTreeObserver.addOnWindowFocusChangeListener(focusListener)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            if (localView.viewTreeObserver.isAlive) {
                localView.viewTreeObserver.removeOnWindowFocusChangeListener(focusListener)
            }
        }
    }

    // Enter true immersive fullscreen + keep screen on + uncapped native refresh rate; restore on exit
    DisposableEffect(Unit) {
        val activity = context.findActivity()
        val window = activity?.window
        val prevRate = window?.attributes?.preferredRefreshRate ?: 0f
        val prevModeId = window?.attributes?.preferredDisplayModeId ?: 0
        val prevCutoutMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && window != null) {
            window.attributes.layoutInDisplayCutoutMode
        } else {
            0
        }
        val hadKeepScreenOn = window != null &&
            (window.attributes.flags and WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) != 0
        val prevInsetsController = window?.let { WindowCompat.getInsetsController(it, it.decorView) }
        val prevLightStatusBars = prevInsetsController?.isAppearanceLightStatusBars
        val prevLightNavBars = prevInsetsController?.isAppearanceLightNavigationBars

        if (activity != null && window != null) {
            runCatching {
                window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                val (bestModeId, bestHz) = DisplayCapabilitiesProvider.findPreferredMaxRefreshMode(activity)
                val lp = window.attributes
                lp.preferredRefreshRate = bestHz
                if (bestModeId != 0) {
                    lp.preferredDisplayModeId = bestModeId
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    lp.layoutInDisplayCutoutMode =
                        WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    lp.layoutInDisplayCutoutMode =
                        WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                }
                window.attributes = lp
                applyViewerImmersiveBars(window)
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
                    if (!hadKeepScreenOn) {
                        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                    }
                    val lp = window.attributes
                    lp.preferredRefreshRate = prevRate
                    lp.preferredDisplayModeId = prevModeId
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                        lp.layoutInDisplayCutoutMode = prevCutoutMode
                    }
                    window.attributes = lp
                    val controller = WindowCompat.getInsetsController(window, window.decorView)
                    if (prevLightStatusBars != null) {
                        controller.isAppearanceLightStatusBars = prevLightStatusBars
                    }
                    if (prevLightNavBars != null) {
                        controller.isAppearanceLightNavigationBars = prevLightNavBars
                    }
                    controller.show(WindowInsetsCompat.Type.systemBars())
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
    val latestStageSize by rememberUpdatedState(stageSize)
    val latestVideoWidth by rememberUpdatedState(snapshot.videoWidth)
    val latestVideoHeight by rememberUpdatedState(snapshot.videoHeight)
    val latestDisplayMode by rememberUpdatedState(displayMode)
    val latestActiveRect by rememberUpdatedState(activeContentRect)
    val latestConnected by rememberUpdatedState(snapshot.state == ControllerConnState.CONNECTED)
    val latestGamingMode by rememberUpdatedState(snapshot.gamingModeEnabled)
    val latestGlActive by rememberUpdatedState(snapshot.glRenderingActive)
    val latestEdgeSnapPx by rememberUpdatedState(edgeSnapPx)

    // Layer 0: Pure black full-glass stage (zero system/Scaffold gray borders)
    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black)
            .onSizeChanged { rootSize = it }
    ) {
        // Layer 1: Cutout-safe video stage (in FIT landscape, horizontal cutout only -> 0 vertical padding!)
        val stageCutoutModifier = when {
            displayMode == DisplayMode.FILL -> Modifier
            isLandscape -> Modifier.windowInsetsPadding(
                WindowInsets.displayCutout.only(WindowInsetsSides.Horizontal)
            )
            else -> Modifier.windowInsetsPadding(WindowInsets.displayCutout)
        }

        Box(
            modifier = Modifier
                .fillMaxSize()
                .then(stageCutoutModifier)
                .onSizeChanged { stageSize = it }
        ) {
            // When GLES renderer is active, SurfaceView fills the stage so FIT/FILL/zoom/pan
            // draw natively into the full EGLSurface without clipping or layout thrashing.
            // If EGL falls back on rare legacy devices, preserve FIT aspect ratio via Box sizing.
            val surfaceModifier = if (!snapshot.glRenderingActive &&
                displayMode == DisplayMode.FIT &&
                stageSize.width > 1 &&
                stageSize.height > 1
            ) {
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

            // Full-stage touch interception layer sharing the exact same origin as ViewerSurfaceCanvas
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
                        val liveViewport = ViewportTransform.compute(
                            containerWidth = latestStageSize.width.toFloat(),
                            containerHeight = latestStageSize.height.toFloat(),
                            videoWidth = latestVideoWidth.toFloat(),
                            videoHeight = latestVideoHeight.toFloat(),
                            mode = latestDisplayMode,
                            activeRect = latestActiveRect,
                            zoom = zoomPanState.zoom,
                            panX = zoomPanState.panX,
                            panY = zoomPanState.panY
                        )
                        handleViewerTouch(
                            event = event,
                            viewport = liveViewport,
                            mode = latestInputMode,
                            state = touchState,
                            cursorState = cursorState,
                            edgeSnapPx = latestEdgeSnapPx,
                            onPointer = { action, nx, ny, button, dy ->
                                controllerManager.sendPointer(action, nx, ny, button, dy)
                            },
                            onViewportTransformChange = if (latestGlActive) {
                                { nextZoom, nextPanX, nextPanY ->
                                    zoomPanState.update(nextZoom, nextPanX, nextPanY)
                                    controllerManager.setViewportTransform(
                                        latestDisplayMode,
                                        nextZoom,
                                        nextPanX,
                                        nextPanY
                                    )
                                }
                            } else {
                                null
                            }
                        )
                        true
                    }
            )

            if (inputMode == ControlInputMode.TOUCHPAD && snapshot.state == ControllerConnState.CONNECTED) {
                TouchpadCursorOverlay(cursorState = cursorState, viewport = viewport)
            }
        }

        // Layer 2: Click-outside dismiss scrim when the top HUD is expanded in a connected session
        if (snapshot.state == ControllerConnState.CONNECTED && hudExpanded) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null
                    ) {
                        userInteractedWithHud = true
                        hudExpanded = false
                    }
            )
        }

        if (snapshot.state != ControllerConnState.CONNECTED || hudExpanded) {
            val hasPanOffset = abs(viewport.panX) > 2f || abs(viewport.panY) > 2f
            ViewerTopHud(
                modifier = Modifier.align(Alignment.TopCenter),
                snapshot = snapshot,
                inputMode = inputMode,
                displayMode = displayMode,
                orientationMode = orientationMode,
                showToolbar = showToolbar,
                privacyMaskEnabled = privacyMaskEnabled,
                canCollapse = snapshot.state == ControllerConnState.CONNECTED,
                zoom = viewport.zoom,
                hasPanOffset = hasPanOffset,
                onCollapse = {
                    userInteractedWithHud = true
                    hudExpanded = false
                },
                onToggleInputMode = {
                    userInteractedWithHud = true
                    onToggleInputMode()
                },
                onToggleToolbar = {
                    userInteractedWithHud = true
                    showToolbar = !showToolbar
                },
                onToggleAudio = {
                    userInteractedWithHud = true
                    onToggleAudio()
                },
                onToggleGamingMode = {
                    userInteractedWithHud = true
                    onToggleGamingMode()
                },
                onTogglePointerCapture = {
                    userInteractedWithHud = true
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
                    userInteractedWithHud = true
                    zoomPanState.reset()
                    displayMode = if (displayMode == DisplayMode.FIT) DisplayMode.FILL else DisplayMode.FIT
                },
                onCycleOrientation = {
                    userInteractedWithHud = true
                    val next = orientationMode.next()
                    orientationMode = next
                    context.findActivity()?.requestedOrientation = next.toActivityOrientation()
                },
                onResetZoom = {
                    userInteractedWithHud = true
                    zoomPanState.reset()
                    controllerManager.setViewportTransform(displayMode, 1f, 0f, 0f)
                },
                onDisconnect = onDisconnect
            )
        } else {
            ViewerFloatingPill(
                rootSize = rootSize,
                onExpand = {
                    userInteractedWithHud = true
                    hudExpanded = true
                }
            )
        }

        if (showConnectHint && snapshot.state == ControllerConnState.CONNECTED && !showToolbar) {
            ViewerConnectHintPill(modifier = Modifier.align(Alignment.BottomCenter))
        }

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
                onToggleInputMode = onToggleInputMode,
                onCloseToolbar = {
                    showToolbar = false
                    showTextInput = false
                }
            )
        }
    }
}

private fun applyViewerImmersiveBars(window: Window) {
    runCatching {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.isAppearanceLightStatusBars = false
        controller.isAppearanceLightNavigationBars = false
        controller.hide(WindowInsetsCompat.Type.systemBars())
    }
}
