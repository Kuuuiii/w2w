package com.w2w.app.ui

import android.app.Activity
import android.content.Context
import android.content.pm.ActivityInfo
import android.hardware.display.DisplayManager
import android.os.Build
import android.view.Display
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.AspectRatio
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.CropFree
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.Mouse
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.ScreenRotation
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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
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
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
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

@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun ViewerScreen(
    snapshot: ControllerSessionSnapshot,
    inputMode: ControlInputMode,
    controllerManager: ControllerSessionManager,
    onToggleInputMode: () -> Unit,
    onDisconnect: () -> Unit
) {
    val context = LocalContext.current
    val density = LocalDensity.current

    var containerSize by remember { mutableStateOf(IntSize(1, 1)) }
    var displayMode by remember { mutableStateOf(DisplayMode.FIT) }
    var orientationMode by remember { mutableStateOf(ViewerOrientationMode.AUTO) }
    var cursorNormX by remember { mutableFloatStateOf(0.5f) }
    var cursorNormY by remember { mutableFloatStateOf(0.5f) }
    var showToolbar by remember { mutableStateOf(true) }
    var showTextInput by remember { mutableStateOf(false) }
    var textDraft by remember { mutableStateOf("") }

    val touchState = remember { TouchGestureState() }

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

    // Request true 120 Hz window display mode & refresh rate while viewing; restore on exit
    DisposableEffect(Unit) {
        val activity = context.findActivity()
        val window = activity?.window
        val prevRate = window?.attributes?.preferredRefreshRate ?: 0f
        val prevModeId = window?.attributes?.preferredDisplayModeId ?: 0
        if (activity != null && window != null) {
            runCatching {
                val bestModeId = findPreferred120HzModeId(activity)
                val lp = window.attributes
                lp.preferredRefreshRate = 120f
                if (bestModeId != 0) {
                    lp.preferredDisplayModeId = bestModeId
                }
                window.attributes = lp
            }
        }
        onDispose {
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

    // Always-fresh state references for the touch gesture handler (prevents stale closures)
    val latestInputMode by rememberUpdatedState(inputMode)
    val latestViewport by rememberUpdatedState(viewport)
    val latestConnected by rememberUpdatedState(snapshot.state == ControllerConnState.CONNECTED)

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

        // Zero-copy SurfaceView: sized to exact video aspect in FIT mode, or full container in FILL mode
        AndroidView(
            modifier = surfaceModifier,
            factory = { ctx ->
                SurfaceView(ctx).apply {
                    holder.addCallback(object : SurfaceHolder.Callback {
                        override fun surfaceCreated(holder: SurfaceHolder) {
                            requestSurface120Hz(holder.surface)
                            controllerManager.attachSurface(holder.surface)
                        }

                        override fun surfaceChanged(
                            holder: SurfaceHolder,
                            format: Int,
                            width: Int,
                            height: Int
                        ) {
                            requestSurface120Hz(holder.surface)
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
                    handleViewerTouch(
                        event = event,
                        viewport = latestViewport,
                        mode = latestInputMode,
                        state = touchState,
                        getCursor = { cursorNormX to cursorNormY },
                        setCursor = { nx, ny ->
                            cursorNormX = nx.coerceIn(0f, 1f)
                            cursorNormY = ny.coerceIn(0f, 1f)
                        },
                        onPointer = { action, nx, ny, button, dy ->
                            controllerManager.sendPointer(action, nx, ny, button, dy)
                        }
                    )
                    true
                }
        )

        // Virtual touchpad cursor mapped accurately through forward ViewportTransform
        if (inputMode == ControlInputMode.TOUCHPAD && snapshot.state == ControllerConnState.CONNECTED) {
            val cursorHalfPx = with(density) { 10.dp.toPx() }.roundToInt()
            val (cursorScreenX, cursorScreenY) = ViewportTransform.remoteToScreen(
                viewport = viewport,
                xNorm = cursorNormX,
                yNorm = cursorNormY
            )
            Box(
                modifier = Modifier
                    .offset {
                        IntOffset(
                            cursorScreenX.roundToInt() - cursorHalfPx,
                            cursorScreenY.roundToInt() - cursorHalfPx
                        )
                    }
                    .size(20.dp)
                    .background(Color.White.copy(alpha = 0.9f), CircleShape)
            )
        }

        // Top HUD bar with compact Fit/Fill, Rotate, and live FPS · RTT ms pills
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

                // Compact HUD pills row: Fit/Fill, Rotate, Live FPS · RTT ms
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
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

                    Spacer(modifier = Modifier.weight(1f))

                    // Live FPS · RTT ms pill
                    val rttText = if (snapshot.rttMs >= 0L) "${snapshot.rttMs} ms" else "-- ms"
                    Surface(
                        color = Color.White.copy(alpha = 0.14f),
                        shape = RoundedCornerShape(999.dp)
                    ) {
                        Text(
                            text = context.getString(R.string.viewer_stats_pill, snapshot.fps, rttText),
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
                                controllerManager.sendPointer(
                                    W2wProtocol.PointerAction.DOWN,
                                    cursorNormX,
                                    cursorNormY,
                                    button = W2wProtocol.BUTTON_RIGHT
                                )
                                controllerManager.sendPointer(
                                    W2wProtocol.PointerAction.UP,
                                    cursorNormX,
                                    cursorNormY,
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

@Composable
private fun HudPillButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    contentDescription: String,
    onClick: () -> Unit
) {
    Surface(
        color = Color.White.copy(alpha = 0.16f),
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

private fun requestSurface120Hz(surface: Surface) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && surface.isValid) {
        runCatching {
            surface.setFrameRate(
                120f,
                Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE
            )
        }
    }
}

private fun findPreferred120HzModeId(activity: Activity): Int {
    val display = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        activity.display
    } else {
        val dm = activity.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        dm?.getDisplay(Display.DEFAULT_DISPLAY)
    } ?: return 0

    val currentMode = display.mode
    val sameResModes = runCatching { display.supportedModes }.getOrNull().orEmpty().filter {
        it.physicalWidth == currentMode.physicalWidth && it.physicalHeight == currentMode.physicalHeight
    }
    val best = sameResModes.firstOrNull { it.refreshRate in 115f..125f }
        ?: sameResModes.filter { it.refreshRate <= 125f }.maxByOrNull { it.refreshRate }
    return best?.modeId ?: 0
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
    getCursor: () -> Pair<Float, Float>,
    setCursor: (Float, Float) -> Unit,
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
                setCursor(mapped.first, mapped.second)
                onPointer(W2wProtocol.PointerAction.DOWN, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_POINTER_DOWN -> {
            if (event.pointerCount >= 2) {
                if (state.directDownActive) {
                    val (cx, cy) = getCursor()
                    onPointer(W2wProtocol.PointerAction.UP, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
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
                    val (cx, cy) = getCursor()
                    onPointer(W2wProtocol.PointerAction.SCROLL, cx, cy, W2wProtocol.BUTTON_LEFT, deltaPx / 120f)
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
                setCursor(mapped.first, mapped.second)
                onPointer(W2wProtocol.PointerAction.MOVE, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            } else {
                val dx = event.x - state.lastX
                val dy = event.y - state.lastY
                state.lastX = event.x
                state.lastY = event.y
                if (hypot((event.x - state.downX).toDouble(), (event.y - state.downY).toDouble()) > 10.0) {
                    state.moved = true
                }
                val (cx, cy) = getCursor()
                val (dNormX, dNormY) = ViewportTransform.touchpadDeltaToNorm(viewport, dx, dy, gain = 1.4f)
                val nx = (cx + dNormX).coerceIn(0f, 1f)
                val ny = (cy + dNormY).coerceIn(0f, 1f)
                setCursor(nx, ny)
                onPointer(W2wProtocol.PointerAction.MOVE, nx, ny, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_UP -> {
            val (cx, cy) = getCursor()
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
                setCursor(mapped.first, mapped.second)
                onPointer(W2wProtocol.PointerAction.UP, mapped.first, mapped.second, W2wProtocol.BUTTON_LEFT, 0f)
            } else if (!state.moved) {
                onPointer(W2wProtocol.PointerAction.DOWN, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
                onPointer(W2wProtocol.PointerAction.UP, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
            }
        }

        MotionEvent.ACTION_CANCEL -> {
            if (state.directDownActive) {
                val (cx, cy) = getCursor()
                onPointer(W2wProtocol.PointerAction.UP, cx, cy, W2wProtocol.BUTTON_LEFT, 0f)
                state.directDownActive = false
            }
            state.twoFingerMode = false
        }
    }
}
