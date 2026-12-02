package com.w2w.app.ui

import android.app.Activity
import android.content.Context
import android.content.pm.ActivityInfo
import android.hardware.display.DisplayManager
import android.os.Build
import android.view.Display
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AspectRatio
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.CropFree
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Mouse
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.ScreenRotation
import androidx.compose.material.icons.filled.SportsEsports
import androidx.compose.material.icons.filled.TouchApp
import androidx.compose.material.icons.filled.ViewCarousel
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInteropFilter
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.w2w.app.R
import com.w2w.app.controller.ControllerConnState
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.controller.ControllerSessionSnapshot
import com.w2w.app.i18n.findActivity
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.state.ControlInputMode
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.roundToInt

private enum class ViewerOrientationMode {
    AUTO,
    LANDSCAPE,
    PORTRAIT;

    fun next(): ViewerOrientationMode = when (this) {
        AUTO -> LANDSCAPE
        LANDSCAPE -> PORTRAIT
        PORTRAIT -> AUTO
    }

    fun toActivityOrientation(): Int = when (this) {
        AUTO -> ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        LANDSCAPE -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        PORTRAIT -> ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
    }
}

/**
 * Isolated mutable cursor holder read ONLY inside draw-phase [TouchpadCursorOverlay] or
 * imperative touch/click callbacks so 144/240Hz touch events cause ZERO Compose recompositions.
 */
@Stable
private class CursorPositionState {
    var xNorm by mutableFloatStateOf(0.5f)
    var yNorm by mutableFloatStateOf(0.5f)
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun ViewerScreen(
    snapshot: ControllerSessionSnapshot,
    inputMode: ControlInputMode,
    controllerManager: ControllerSessionManager,
    onToggleInputMode: () -> Unit,
    onToggleGamingMode: () -> Unit,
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
        context.findActivity()?.let { findPreferredMaxRefreshMode(it).second } ?: 120f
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

    // Keep displayMode synced with VideoDecoderRenderer
    LaunchedEffect(displayMode) {
        controllerManager.setDisplayMode(displayMode)
    }

    // Manage hardware mouse Pointer Capture lifecycle with Gaming Mode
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

    // Request uncapped native max refresh rate (120 / 144 / 165 / 240 Hz) while viewing; restore on exit
    DisposableEffect(Unit) {
        val activity = context.findActivity()
        val window = activity?.window
        val prevRate = window?.attributes?.preferredRefreshRate ?: 0f
        val prevModeId = window?.attributes?.preferredDisplayModeId ?: 0
        if (activity != null && window != null) {
            runCatching {
                val (bestModeId, bestHz) = findPreferredMaxRefreshMode(activity)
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

    // Always-fresh state references for imperative touch/pointer/key handlers (zero stale closures)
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

        // Zero-copy SurfaceView with uncapped native refresh rate + Android 8+ Pointer Capture + HW Keyboard HID
        AndroidView(
            modifier = surfaceModifier,
            factory = { ctx ->
                SurfaceView(ctx).apply {
                    isFocusable = true
                    isFocusableInTouchMode = true
                    surfaceViewRef = this

                    setOnCapturedPointerListener { view, event ->
                        if (!latestConnected) return@setOnCapturedPointerListener false
                        handleCapturedMouseEvent(event, capturedMouseState, controllerManager)
                        controllerManager.setPointerCaptured(view.hasPointerCapture())
                        true
                    }

                    setOnKeyListener { view, keyCode, event ->
                        if (!latestConnected || latestShowTextInput) return@setOnKeyListener false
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
                            controllerManager.attachSurface(holder.surface)
                        }

                        override fun surfaceChanged(
                            holder: SurfaceHolder,
                            format: Int,
                            width: Int,
                            height: Int
                        ) {
                            requestSurfaceMaxRefresh(holder.surface, maxDisplayRefreshHz)
                            controllerManager.attachSurface(holder.surface)
                        }

                        override fun surfaceDestroyed(holder: SurfaceHolder) {
                            controllerManager.attachSurface(null)
                        }
                    })
                }
            }
        )

        // Fullscreen touch interception layer covering both video & black bars (below HUD/toolbar)
        Box(
            modifier = Modifier
                .fillMaxSize()
                .pointerInteropFilter { event ->
                    if (!latestConnected) return@pointerInteropFilter false
                    // If external mouse clicks in Gaming Mode, automatically request pointer capture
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

        // Zero-recomposition draw-phase virtual touchpad cursor overlay
        if (inputMode == ControlInputMode.TOUCHPAD && snapshot.state == ControllerConnState.CONNECTED) {
            TouchpadCursorOverlay(
                cursorState = cursorState,
                viewport = viewport
            )
        }

        // Top HUD bar with compact Fit/Fill, Rotate, Gaming Mode, Mouse Lock, and live telemetry pill
        Surface(
            color = Color.Black.copy(alpha = 0.65f),
            shape = RoundedCornerShape(bottomStart = 14.dp, bottomEnd = 14.dp),
            modifier = Modifier
                .fillMaxWidth()
                .align(Alignment.TopCenter)
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .statusBarsPadding()
                    .padding(horizontal = 12.dp, vertical = 6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            Text(
                                text = snapshot.remoteName.ifBlank {
                                    context.getString(R.string.viewer_unconnected_title)
                                },
                                color = Color.White,
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false)
                            )
                            ChannelBadge(snapshot.channelKind)
                        }
                        if (snapshot.videoWidth > 0 && snapshot.videoHeight > 0) {
                            Text(
                                text = "${snapshot.videoWidth}×${snapshot.videoHeight}",
                                color = Color.White.copy(alpha = 0.72f),
                                style = MaterialTheme.typography.labelSmall
                            )
                        }
                    }

                    IconButton(onClick = { showToolbar = !showToolbar }) {
                        Icon(
                            imageVector = Icons.Default.Keyboard,
                            contentDescription = context.getString(R.string.viewer_cd_toggle_toolbar),
                            tint = Color.White
                        )
                    }
                    Button(
                        onClick = onDisconnect,
                        colors = ButtonDefaults.buttonColors(containerColor = W2wDangerRed)
                    ) {
                        Icon(Icons.Default.Close, contentDescription = null, modifier = Modifier.size(16.dp))
                        Spacer(modifier = Modifier.width(4.dp))
                        Text(context.getString(R.string.viewer_btn_disconnect))
                    }
                }

                // Compact scrollable HUD pills row: Gaming Mode, Mouse Lock, Fit/Fill, Rotate, Live Telemetry
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    // Gaming Mode toggle pill
                    if (snapshot.state == ControllerConnState.CONNECTED) {
                        HudPillButton(
                            icon = Icons.Default.SportsEsports,
                            label = context.getString(
                                if (snapshot.gamingModeEnabled) {
                                    R.string.viewer_gaming_mode_on
                                } else {
                                    R.string.viewer_gaming_mode
                                }
                            ),
                            contentDescription = context.getString(R.string.viewer_cd_gaming_mode),
                            containerColor = if (snapshot.gamingModeEnabled) {
                                W2wSafeGreen.copy(alpha = 0.85f)
                            } else {
                                Color.White.copy(alpha = 0.16f)
                            },
                            onClick = onToggleGamingMode
                        )
                    }

                    // Pointer Capture toggle pill when Gaming Mode is active
                    if (snapshot.state == ControllerConnState.CONNECTED && snapshot.gamingModeEnabled) {
                        HudPillButton(
                            icon = Icons.Default.Lock,
                            label = context.getString(R.string.viewer_pointer_capture_on),
                            contentDescription = context.getString(R.string.viewer_cd_pointer_capture),
                            containerColor = if (snapshot.pointerCaptured) {
                                MaterialTheme.colorScheme.primary.copy(alpha = 0.9f)
                            } else {
                                Color.White.copy(alpha = 0.16f)
                            },
                            onClick = {
                                val sv = surfaceViewRef ?: return@HudPillButton
                                if (sv.hasPointerCapture()) {
                                    runCatching { sv.releasePointerCapture() }
                                    controllerManager.setPointerCaptured(false)
                                } else {
                                    sv.requestFocus()
                                    runCatching { sv.requestPointerCapture() }
                                    controllerManager.setPointerCaptured(sv.hasPointerCapture())
                                }
                            }
                        )
                    }

                    // Fit / Fill toggle pill
                    HudPillButton(
                        icon = if (displayMode == DisplayMode.FIT) Icons.Default.AspectRatio else Icons.Default.CropFree,
                        label = context.getString(
                            if (displayMode == DisplayMode.FIT) R.string.viewer_mode_fit else R.string.viewer_mode_fill
                        ),
                        contentDescription = context.getString(R.string.viewer_cd_display_mode),
                        onClick = {
                            displayMode = if (displayMode == DisplayMode.FIT) DisplayMode.FILL else DisplayMode.FIT
                        }
                    )

                    // Rotate Screen (Auto / Landscape / Portrait) toggle pill
                    HudPillButton(
                        icon = Icons.Default.ScreenRotation,
                        label = context.getString(
                            when (orientationMode) {
                                ViewerOrientationMode.AUTO -> R.string.viewer_rotate_auto
                                ViewerOrientationMode.LANDSCAPE -> R.string.viewer_rotate_landscape
                                ViewerOrientationMode.PORTRAIT -> R.string.viewer_rotate_portrait
                            }
                        ),
                        contentDescription = context.getString(R.string.viewer_cd_rotate_screen),
                        onClick = {
                            val next = orientationMode.next()
                            orientationMode = next
                            context.findActivity()?.requestedOrientation = next.toActivityOrientation()
                        }
                    )

                    // Live telemetry pill: UDP/TCP · HEVC/H264 · FPS · RTT ms
                    val transportLabel = if (snapshot.udpActive) "UDP" else "TCP"
                    val codecLabel = when (snapshot.activeCodec) {
                        W2wProtocol.VideoCodec.HEVC -> "HEVC"
                        W2wProtocol.VideoCodec.JPEG -> "JPEG"
                        W2wProtocol.VideoCodec.AV1 -> "AV1"
                        else -> "H264"
                    }
                    val rttText = if (snapshot.rttMs >= 0L) "${snapshot.rttMs} ms" else "-- ms"
                    Surface(
                        color = if (snapshot.udpActive) {
                            W2wSafeGreen.copy(alpha = 0.25f)
                        } else {
                            Color.White.copy(alpha = 0.14f)
                        },
                        shape = RoundedCornerShape(999.dp)
                    ) {
                        Text(
                            text = context.getString(
                                R.string.viewer_stats_pill_full,
                                transportLabel,
                                codecLabel,
                                snapshot.fps,
                                rttText
                            ),
                            color = Color.White,
                            fontFamily = FontFamily.Monospace,
                            style = MaterialTheme.typography.labelSmall,
                            fontWeight = FontWeight.Medium,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
                        )
                    }
                }
            }
        }

        // Connection status modal card when not yet connected
        if (snapshot.state != ControllerConnState.CONNECTED) {
            Card(
                modifier = Modifier
                    .align(Alignment.Center)
                    .padding(24.dp)
                    .fillMaxWidth(),
                shape = RoundedCornerShape(18.dp)
            ) {
                Column(
                    modifier = Modifier.padding(20.dp),
                    horizontalAlignment = Alignment.CenterHorizontally
                ) {
                    Text(
                        text = when (snapshot.state) {
                            ControllerConnState.CONNECTING -> context.getString(R.string.viewer_state_connecting)
                            ControllerConnState.AWAITING_HOST_APPROVAL -> context.getString(R.string.viewer_state_awaiting)
                            else -> context.getString(R.string.viewer_state_disconnected)
                        },
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold
                    )
                    Spacer(modifier = Modifier.height(8.dp))
                    if (snapshot.sasCode.isNotBlank() && snapshot.state == ControllerConnState.AWAITING_HOST_APPROVAL) {
                        Text(
                            text = context.getString(R.string.viewer_sas_label),
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                        Spacer(modifier = Modifier.height(4.dp))
                        Text(
                            text = snapshot.sasCode,
                            style = MaterialTheme.typography.displaySmall,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            color = MaterialTheme.colorScheme.primary
                        )
                        Spacer(modifier = Modifier.height(6.dp))
                    }
                    Text(
                        text = snapshot.statusText,
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    Spacer(modifier = Modifier.height(14.dp))
                    Button(onClick = onDisconnect) {
                        Text(context.getString(R.string.viewer_btn_back_home))
                    }
                }
            }
        }

        // Bottom remote control toolbar
        if (showToolbar && snapshot.state == ControllerConnState.CONNECTED) {
            Surface(
                color = Color.Black.copy(alpha = 0.78f),
                shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .align(Alignment.BottomCenter)
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    if (showTextInput) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            OutlinedTextField(
                                value = textDraft,
                                onValueChange = { textDraft = it },
                                modifier = Modifier.weight(1f),
                                placeholder = {
                                    Text(context.getString(R.string.viewer_text_input_placeholder))
                                },
                                singleLine = true
                            )
                            IconButton(onClick = {
                                textDraft.forEach { ch ->
                                    controllerManager.sendKeyTap(ch.code)
                                }
                                textDraft = ""
                            }) {
                                Icon(
                                    Icons.AutoMirrored.Filled.Send,
                                    contentDescription = context.getString(R.string.viewer_cd_send),
                                    tint = Color.White
                                )
                            }
                        }
                    }

                    LazyRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        item {
                            FilledTonalButton(onClick = onToggleInputMode) {
                                Icon(
                                    imageVector = if (inputMode == ControlInputMode.TOUCHPAD) {
                                        Icons.Default.Mouse
                                    } else {
                                        Icons.Default.TouchApp
                                    },
                                    contentDescription = null,
                                    modifier = Modifier.size(16.dp)
                                )
                                Spacer(modifier = Modifier.width(4.dp))
                                Text(
                                    if (inputMode == ControlInputMode.TOUCHPAD) {
                                        context.getString(R.string.viewer_mode_touchpad)
                                    } else {
                                        context.getString(R.string.viewer_mode_direct)
                                    }
                                )
                            }
                        }
                        item {
                            QuickKeyChip(context.getString(R.string.viewer_key_right_click)) {
                                val cx = cursorState.xNorm
                                val cy = cursorState.yNorm
                                controllerManager.sendPointer(
                                    W2wProtocol.PointerAction.DOWN,
                                    cx,
                                    cy,
                                    button = W2wProtocol.BUTTON_RIGHT
                                )
                                controllerManager.sendPointer(
                                    W2wProtocol.PointerAction.UP,
                                    cx,
                                    cy,
                                    button = W2wProtocol.BUTTON_RIGHT
                                )
                            }
                        }
                        item {
                            QuickKeyChip(context.getString(R.string.viewer_key_keyboard)) {
                                showTextInput = !showTextInput
                            }
                        }
                        item { QuickKeyChip("Esc") { controllerManager.sendKeyTap(27) } }
                        item { QuickKeyChip("Tab") { controllerManager.sendKeyTap(9) } }
                        item { QuickKeyChip("Ctrl+C") { controllerManager.sendKeyTap('C'.code, modifiers = W2wProtocol.MOD_CTRL) } }
                        item { QuickKeyChip("Ctrl+V") { controllerManager.sendKeyTap('V'.code, modifiers = W2wProtocol.MOD_CTRL) } }
                        item { QuickKeyChip("Alt+Tab") { controllerManager.sendKeyTap(9, modifiers = W2wProtocol.MOD_ALT) } }
                        item { QuickKeyChip("Win") { controllerManager.sendKeyTap(91, modifiers = W2wProtocol.MOD_META) } }
                        item { QuickKeyChip("Enter") { controllerManager.sendKeyTap(13) } }
                    }

                    if (snapshot.remotePlatform.equals(W2wProtocol.PLATFORM_ANDROID, ignoreCase = true)) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceEvenly
                        ) {
                            NavShortcutButton(
                                Icons.AutoMirrored.Filled.ArrowBack,
                                context.getString(R.string.viewer_nav_back)
                            ) {
                                controllerManager.sendAndroidNav(W2wProtocol.NavActionType.BACK)
                            }
                            NavShortcutButton(
                                Icons.Default.Home,
                                context.getString(R.string.viewer_nav_home)
                            ) {
                                controllerManager.sendAndroidNav(W2wProtocol.NavActionType.HOME)
                            }
                            NavShortcutButton(
                                Icons.Default.ViewCarousel,
                                context.getString(R.string.viewer_nav_recents)
                            ) {
                                controllerManager.sendAndroidNav(W2wProtocol.NavActionType.RECENTS)
                            }
                            NavShortcutButton(
                                Icons.Default.Notifications,
                                context.getString(R.string.viewer_nav_notifications)
                            ) {
                                controllerManager.sendAndroidNav(W2wProtocol.NavActionType.NOTIFICATIONS)
                            }
                            NavShortcutButton(
                                Icons.Default.PowerSettingsNew,
                                context.getString(R.string.viewer_nav_power)
                            ) {
                                controllerManager.sendAndroidNav(W2wProtocol.NavActionType.POWER_DIALOG)
                            }
                        }
                    }
                }
            }
        }
    }
}

/**
 * Draw-only composable for the virtual touchpad cursor: reads [CursorPositionState] ONLY inside
 * [Canvas]'s draw lambda so 240Hz pointer movement causes zero Compose recompositions or relayouts.
 */
@Composable
private fun TouchpadCursorOverlay(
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

@Composable
private fun HudPillButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    contentDescription: String,
    containerColor: Color = Color.White.copy(alpha = 0.16f),
    onClick: () -> Unit
) {
    Surface(
        color = containerColor,
        shape = RoundedCornerShape(999.dp),
        modifier = Modifier.clickable(onClick = onClick)
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Icon(
                imageVector = icon,
                contentDescription = contentDescription,
                tint = Color.White,
                modifier = Modifier.size(14.dp)
            )
            Text(
                text = label,
                color = Color.White,
                style = MaterialTheme.typography.labelSmall,
                fontWeight = FontWeight.Medium
            )
        }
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

private fun findPreferredMaxRefreshMode(activity: Activity): Pair<Int, Float> {
    val display = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        activity.display
    } else {
        val dm = activity.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        dm?.getDisplay(Display.DEFAULT_DISPLAY)
    } ?: return 0 to 120f

    val currentMode = display.mode
    val allModes = runCatching { display.supportedModes }.getOrNull().orEmpty()
    val sameResModes = allModes.filter {
        it.physicalWidth == currentMode.physicalWidth && it.physicalHeight == currentMode.physicalHeight
    }
    val best = sameResModes.maxByOrNull { it.refreshRate }
        ?: allModes.maxByOrNull { it.refreshRate }
        ?: currentMode
    return best.modeId to best.refreshRate.coerceIn(60f, 240f)
}

private fun hasExternalHardwareMouse(): Boolean = runCatching {
    InputDevice.getDeviceIds().any { id ->
        val dev = InputDevice.getDevice(id) ?: return@any false
        val src = dev.sources
        ((src and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE) ||
            ((src and InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE)
    }
}.getOrDefault(false)

private fun extractModifierMask(event: KeyEvent): Int {
    var mask = 0
    if (event.isShiftPressed) mask = mask or W2wProtocol.MOD_SHIFT
    if (event.isCtrlPressed) mask = mask or W2wProtocol.MOD_CTRL
    if (event.isAltPressed) mask = mask or W2wProtocol.MOD_ALT
    if (event.isMetaPressed) mask = mask or W2wProtocol.MOD_META
    return mask
}

private class CapturedMouseState {
    var lastButtonsMask: Int = 0
}

private fun handleCapturedMouseEvent(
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
            val dx = event.x.roundToInt()
            val dy = event.y.roundToInt()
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

@Composable
private fun QuickKeyChip(label: String, onClick: () -> Unit) {
    FilledTonalButton(onClick = onClick) {
        Text(label, style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
private fun NavShortcutButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    onClick: () -> Unit
) {
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        IconButton(onClick = onClick) {
            Icon(icon, contentDescription = label, tint = Color.White)
        }
        Text(label, color = Color.White.copy(alpha = 0.85f), style = MaterialTheme.typography.labelSmall)
    }
}

private class TouchGestureState {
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

private fun handleViewerTouch(
    event: MotionEvent,
    viewport: ViewportRect,
    mode: ControlInputMode,
    state: TouchGestureState,
    cursorState: CursorPositionState,
    onPointer: (W2wProtocol.PointerAction, Float, Float, Int, Float) -> Unit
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
                onPointer(W2wProtocol.PointerAction.DOWN, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_POINTER_DOWN -> {
            if (event.pointerCount >= 2) {
                if (state.directDownActive) {
                    onPointer(
                        W2wProtocol.PointerAction.UP,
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
                        W2wProtocol.PointerAction.SCROLL,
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
                onPointer(W2wProtocol.PointerAction.MOVE, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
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
                onPointer(W2wProtocol.PointerAction.MOVE, nx, ny, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_UP -> {
            val cx = cursorState.xNorm
            val cy = cursorState.yNorm
            if (state.twoFingerMode) {
                val elapsed = System.currentTimeMillis() - state.downTimeMs
                if (elapsed < 260L && !state.moved) {
                    onPointer(W2wProtocol.PointerAction.DOWN, cx, cy, W2wProtocol.BUTTON_RIGHT, 0f)
                    onPointer(W2wProtocol.PointerAction.UP, cx, cy, W2wProtocol.BUTTON_RIGHT, 0f)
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
                onPointer(W2wProtocol.PointerAction.UP, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            } else if (!state.moved) {
                onPointer(W2wProtocol.PointerAction.DOWN, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
                onPointer(W2wProtocol.PointerAction.UP, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_CANCEL -> {
            if (state.directDownActive) {
                onPointer(
                    W2wProtocol.PointerAction.UP,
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
