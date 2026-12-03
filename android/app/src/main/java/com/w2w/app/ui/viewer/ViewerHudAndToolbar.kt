package com.w2w.app.ui.viewer

import android.content.Context
import android.content.pm.ActivityInfo
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsIgnoringVisibility
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material.icons.filled.AspectRatio
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.CropFree
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Keyboard
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Mouse
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.RestartAlt
import androidx.compose.material.icons.filled.ScreenRotation
import androidx.compose.material.icons.filled.SportsEsports
import androidx.compose.material.icons.filled.TouchApp
import androidx.compose.material.icons.filled.Tune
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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import com.w2w.app.R
import com.w2w.app.controller.ControllerConnState
import com.w2w.app.controller.ControllerSessionManager
import com.w2w.app.controller.ControllerSessionSnapshot
import com.w2w.app.media.DisplayMode
import com.w2w.app.protocol.NavActionType
import com.w2w.app.protocol.PointerAction
import com.w2w.app.protocol.VideoCodec
import com.w2w.app.protocol.W2wProtocol
import com.w2w.app.state.ControlInputMode
import com.w2w.app.ui.components.ChannelBadge
import com.w2w.app.ui.components.PrivacyMaskUtils
import com.w2w.app.ui.theme.W2wDangerRed
import com.w2w.app.ui.theme.W2wSafeGreen
import com.w2w.app.ui.theme.W2wWarningAmber
import kotlinx.coroutines.delay
import java.util.Locale
import kotlin.math.roundToInt

private const val VIEWER_PREFS_NAME = "w2w_viewer_prefs"
private const val KEY_PILL_DOCK_RIGHT = "pill_dock_right"
private const val KEY_PILL_Y_FRACTION = "pill_y_fraction"

enum class ViewerOrientationMode {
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
 * Compact single-row floating top HUD shown while connecting or when explicitly expanded from
 * [ViewerFloatingPill]. Always clears the phone's top status bar (even when transient or forced
 * visible by OEM ROMs) and display cutout in both portrait and landscape without shrinking the
 * underlying full-bleed video stage.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ViewerTopHud(
    modifier: Modifier,
    snapshot: ControllerSessionSnapshot,
    inputMode: ControlInputMode,
    displayMode: DisplayMode,
    orientationMode: ViewerOrientationMode,
    showToolbar: Boolean,
    privacyMaskEnabled: Boolean,
    canCollapse: Boolean,
    zoom: Float = 1f,
    hasPanOffset: Boolean = false,
    onCollapse: () -> Unit,
    onToggleInputMode: () -> Unit,
    onToggleToolbar: () -> Unit,
    onToggleAudio: () -> Unit,
    onToggleGamingMode: () -> Unit,
    onTogglePointerCapture: () -> Unit,
    onToggleDisplayMode: () -> Unit,
    onCycleOrientation: () -> Unit,
    onResetZoom: () -> Unit = {},
    onDisconnect: () -> Unit
) {
    val context = LocalContext.current
    val displayRemoteName = when {
        snapshot.remoteName.isBlank() -> context.getString(R.string.viewer_unconnected_title)
        privacyMaskEnabled && PrivacyMaskUtils.looksLikeIpOrEndpoint(snapshot.remoteName) ->
            PrivacyMaskUtils.maskIp(snapshot.remoteName)
        privacyMaskEnabled -> PrivacyMaskUtils.maskAddressesInText(snapshot.remoteName)
        else -> snapshot.remoteName
    }
    val topHudSafeInsets = WindowInsets.statusBarsIgnoringVisibility
        .union(WindowInsets.displayCutout)
        .only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal)

    Box(
        modifier = modifier
            .fillMaxWidth()
            .windowInsetsPadding(topHudSafeInsets)
            .padding(horizontal = 8.dp, vertical = 6.dp)
    ) {
        Surface(
            color = Color.Black.copy(alpha = 0.80f),
            shape = RoundedCornerShape(14.dp),
            border = BorderStroke(0.5.dp, Color.White.copy(alpha = 0.16f)),
            modifier = Modifier.fillMaxWidth()
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 10.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
            // Compact scrollable identity + control pills in a single row (~44dp total height)
            Row(
                modifier = Modifier
                    .weight(1f)
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = displayRemoteName,
                    color = Color.White,
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.widthIn(max = 120.dp)
                )
                ChannelBadge(snapshot.channelKind)
                if (!snapshot.isTcpEncrypted && snapshot.state == ControllerConnState.CONNECTED) {
                    Surface(
                        color = W2wWarningAmber.copy(alpha = 0.25f),
                        shape = RoundedCornerShape(6.dp)
                    ) {
                        Text(
                            text = context.getString(R.string.viewer_badge_unencrypted),
                            color = W2wWarningAmber,
                            style = MaterialTheme.typography.labelSmall,
                            fontWeight = FontWeight.Bold,
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 2.dp)
                        )
                    }
                }

                if (snapshot.state == ControllerConnState.CONNECTED) {
                    HudPillButton(
                        icon = if (inputMode == ControlInputMode.TOUCHPAD) {
                            Icons.Default.Mouse
                        } else {
                            Icons.Default.TouchApp
                        },
                        label = context.getString(
                            if (inputMode == ControlInputMode.TOUCHPAD) {
                                R.string.viewer_mode_touchpad
                            } else {
                                R.string.viewer_mode_direct
                            }
                        ),
                        contentDescription = context.getString(
                            if (inputMode == ControlInputMode.TOUCHPAD) {
                                R.string.viewer_mode_touchpad
                            } else {
                                R.string.viewer_mode_direct
                            }
                        ),
                        containerColor = if (inputMode == ControlInputMode.TOUCHPAD) {
                            Color(0xFF6366F1).copy(alpha = 0.85f)
                        } else {
                            Color.White.copy(alpha = 0.16f)
                        },
                        onClick = onToggleInputMode
                    )

                    HudPillButton(
                        icon = Icons.Default.Keyboard,
                        label = context.getString(R.string.viewer_key_keyboard),
                        contentDescription = context.getString(R.string.viewer_cd_toggle_toolbar),
                        containerColor = if (showToolbar) {
                            MaterialTheme.colorScheme.primary.copy(alpha = 0.85f)
                        } else {
                            Color.White.copy(alpha = 0.16f)
                        },
                        onClick = onToggleToolbar
                    )

                    HudPillButton(
                        icon = if (snapshot.audioEnabled) {
                            Icons.AutoMirrored.Filled.VolumeUp
                        } else {
                            Icons.AutoMirrored.Filled.VolumeOff
                        },
                        label = context.getString(
                            if (snapshot.audioEnabled) R.string.viewer_audio_on else R.string.viewer_audio_muted
                        ),
                        contentDescription = context.getString(R.string.viewer_cd_audio_toggle),
                        containerColor = if (snapshot.audioEnabled) {
                            Color(0xFF0EA5E9).copy(alpha = 0.85f)
                        } else {
                            Color.White.copy(alpha = 0.16f)
                        },
                        onClick = onToggleAudio
                    )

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
                        onClick = onTogglePointerCapture
                    )
                }

                HudPillButton(
                    icon = if (displayMode == DisplayMode.FIT) Icons.Default.AspectRatio else Icons.Default.CropFree,
                    label = context.getString(
                        if (displayMode == DisplayMode.FIT) R.string.viewer_mode_fit else R.string.viewer_mode_fill
                    ),
                    contentDescription = context.getString(R.string.viewer_cd_display_mode),
                    onClick = onToggleDisplayMode
                )

                if (snapshot.state == ControllerConnState.CONNECTED && (zoom > 1.01f || hasPanOffset)) {
                    HudPillButton(
                        icon = Icons.Default.RestartAlt,
                        label = String.format(Locale.US, "%.1f×", zoom),
                        contentDescription = context.getString(R.string.viewer_cd_reset_zoom),
                        containerColor = Color(0xFFF59E0B).copy(alpha = 0.85f),
                        onClick = onResetZoom
                    )
                }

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
                    onClick = onCycleOrientation
                )

                val transportLabel = if (snapshot.udpActive) "UDP" else "TCP"
                val codecLabel = when (snapshot.activeCodec) {
                    VideoCodec.HEVC -> "HEVC"
                    VideoCodec.JPEG -> "JPEG"
                    VideoCodec.AV1 -> "AV1"
                    else -> "H264"
                }
                val rttText = if (snapshot.rttMs >= 0L) "${snapshot.rttMs}ms" else "--ms"
                val resSuffix = if (snapshot.videoWidth > 0 && snapshot.videoHeight > 0) {
                    " · ${snapshot.videoWidth}×${snapshot.videoHeight}"
                } else {
                    ""
                }
                val telemetrySuffix = buildString {
                    if (snapshot.captureUs > 0 || snapshot.encodeUs > 0) {
                        append(
                            String.format(
                                Locale.US,
                                " · C%.1f/E%.1fms",
                                snapshot.captureUs / 1000f,
                                snapshot.encodeUs / 1000f
                            )
                        )
                    }
                    if (snapshot.encBitrateKbps > 0L) {
                        append(String.format(Locale.US, " · %.1fMbps", snapshot.encBitrateKbps / 1000f))
                    }
                }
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
                        ) + resSuffix + telemetrySuffix,
                        color = Color.White,
                        fontFamily = FontFamily.Monospace,
                        style = MaterialTheme.typography.labelSmall,
                        fontWeight = FontWeight.Medium,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                    )
                }
            }

            if (canCollapse) {
                Surface(
                    color = Color.White.copy(alpha = 0.14f),
                    shape = CircleShape,
                    modifier = Modifier
                        .size(32.dp)
                        .clickable(onClick = onCollapse)
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Default.KeyboardArrowUp,
                            contentDescription = context.getString(R.string.viewer_cd_hide_hud),
                            tint = Color.White,
                            modifier = Modifier.size(18.dp)
                        )
                    }
                }
            }

            Button(
                onClick = onDisconnect,
                colors = ButtonDefaults.buttonColors(containerColor = W2wDangerRed),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 0.dp),
                modifier = Modifier.height(32.dp)
            ) {
                Icon(Icons.Default.Close, contentDescription = null, modifier = Modifier.size(14.dp))
                Spacer(modifier = Modifier.width(3.dp))
                Text(
                    text = context.getString(R.string.viewer_btn_disconnect),
                    style = MaterialTheme.typography.labelMedium
                )
            }
        }
        }
    }
}

/**
 * Draggable translucent floating handle shown when [ViewerTopHud] is collapsed.
 * Defaults to the right-edge vertical center (sitting inside the landscape pillarbox black bar
 * so zero pixels of a 16:9 remote desktop are occluded), snaps to left/right edge on drag end,
 * respects status bar / display cutout / navigation bar safe bounds, and fades when idle.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ViewerFloatingPill(
    rootSize: IntSize,
    onExpand: () -> Unit
) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val layoutDirection = LocalLayoutDirection.current
    val pillSizeDp = 40.dp
    val pillSizePx = with(density) { pillSizeDp.toPx() }
    val marginPx = with(density) { 10.dp.toPx() }
    val safeTopInsets = WindowInsets.statusBarsIgnoringVisibility.union(WindowInsets.displayCutout)
    val safeBottomInsets = WindowInsets.navigationBars.union(WindowInsets.displayCutout)
    val safeLeftPx = safeTopInsets.getLeft(density, layoutDirection).toFloat()
    val safeRightPx = safeTopInsets.getRight(density, layoutDirection).toFloat()
    val safeTopPx = safeTopInsets.getTop(density).toFloat()
    val safeBottomPx = safeBottomInsets.getBottom(density).toFloat()

    val prefs = remember(context) {
        context.getSharedPreferences(VIEWER_PREFS_NAME, Context.MODE_PRIVATE)
    }

    var dockRight by remember { mutableStateOf(prefs.getBoolean(KEY_PILL_DOCK_RIGHT, true)) }
    var yFraction by remember {
        mutableFloatStateOf(prefs.getFloat(KEY_PILL_Y_FRACTION, 0.5f).coerceIn(0f, 1f))
    }
    var isDragging by remember { mutableStateOf(false) }
    var dragX by remember { mutableFloatStateOf(0f) }
    var dragY by remember { mutableFloatStateOf(0f) }
    var interactionTick by remember { mutableIntStateOf(0) }
    var isDimmed by remember { mutableStateOf(false) }

    LaunchedEffect(interactionTick, isDragging) {
        if (isDragging) {
            isDimmed = false
            return@LaunchedEffect
        }
        isDimmed = false
        delay(3000L)
        isDimmed = true
    }

    val targetAlpha by animateFloatAsState(
        targetValue = if (isDimmed && !isDragging) 0.35f else 0.88f,
        animationSpec = tween(durationMillis = 300),
        label = "floatingPillAlpha"
    )

    val minX = safeLeftPx + marginPx
    val maxX = (rootSize.width - pillSizePx - safeRightPx - marginPx).coerceAtLeast(minX)
    val minY = safeTopPx + marginPx
    val maxY = (rootSize.height - pillSizePx - safeBottomPx - marginPx).coerceAtLeast(minY)

    val resolvedX = if (isDragging) {
        dragX.coerceIn(minX, maxX)
    } else if (dockRight) {
        maxX
    } else {
        minX
    }
    val resolvedY = if (isDragging) {
        dragY.coerceIn(minY, maxY)
    } else {
        (minY + (maxY - minY) * yFraction).coerceIn(minY, maxY)
    }

    Surface(
        color = Color.Black.copy(alpha = 0.72f),
        shape = CircleShape,
        border = BorderStroke(1.dp, Color.White.copy(alpha = 0.32f)),
        modifier = Modifier
            .offset { IntOffset(resolvedX.roundToInt(), resolvedY.roundToInt()) }
            .size(pillSizeDp)
            .alpha(targetAlpha)
            .pointerInput(rootSize) {
                detectDragGestures(
                    onDragStart = {
                        isDragging = true
                        dragX = resolvedX
                        dragY = resolvedY
                        interactionTick++
                    },
                    onDrag = { change, dragAmount ->
                        change.consume()
                        dragX = (dragX + dragAmount.x).coerceIn(minX, maxX)
                        dragY = (dragY + dragAmount.y).coerceIn(minY, maxY)
                    },
                    onDragEnd = {
                        val centerX = dragX + pillSizePx * 0.5f
                        val nextDockRight = centerX >= rootSize.width * 0.5f
                        val spanY = (maxY - minY).coerceAtLeast(1f)
                        val nextYFraction = ((dragY - minY) / spanY).coerceIn(0f, 1f)
                        dockRight = nextDockRight
                        yFraction = nextYFraction
                        prefs.edit()
                            .putBoolean(KEY_PILL_DOCK_RIGHT, nextDockRight)
                            .putFloat(KEY_PILL_Y_FRACTION, nextYFraction)
                            .apply()
                        isDragging = false
                        interactionTick++
                    },
                    onDragCancel = {
                        isDragging = false
                        interactionTick++
                    }
                )
            }
            .clickable {
                interactionTick++
                onExpand()
            }
    ) {
        Box(contentAlignment = Alignment.Center) {
            Icon(
                imageVector = Icons.Default.Tune,
                contentDescription = context.getString(R.string.viewer_cd_open_menu),
                tint = Color.White,
                modifier = Modifier.size(20.dp)
            )
        }
    }
}

/**
 * Lightweight, non-blocking hint shown briefly on first connect so users immediately know
 * where to reopen controls or disconnect once the top bar auto-collapses.
 */
@Composable
fun ViewerConnectHintPill(modifier: Modifier = Modifier) {
    val context = LocalContext.current
    Surface(
        color = Color.Black.copy(alpha = 0.72f),
        shape = RoundedCornerShape(999.dp),
        border = BorderStroke(0.5.dp, Color.White.copy(alpha = 0.22f)),
        modifier = modifier
            .navigationBarsPadding()
            .padding(bottom = 14.dp)
    ) {
        Text(
            text = context.getString(R.string.viewer_pill_hint),
            color = Color.White.copy(alpha = 0.92f),
            style = MaterialTheme.typography.labelSmall,
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
        )
    }
}

@Composable
fun ViewerConnectingOverlay(
    modifier: Modifier,
    snapshot: ControllerSessionSnapshot,
    privacyMaskEnabled: Boolean,
    onDisconnect: () -> Unit
) {
    val context = LocalContext.current
    val shownStatus = if (privacyMaskEnabled) {
        PrivacyMaskUtils.maskAddressesInText(snapshot.statusText)
    } else {
        snapshot.statusText
    }
    Card(
        modifier = modifier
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
                text = shownStatus,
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

@Composable
fun ViewerBottomToolbar(
    modifier: Modifier,
    snapshot: ControllerSessionSnapshot,
    inputMode: ControlInputMode,
    showTextInput: Boolean,
    textDraft: String,
    cursorState: CursorPositionState,
    controllerManager: ControllerSessionManager,
    onTextDraftChanged: (String) -> Unit,
    onToggleTextInput: () -> Unit,
    onToggleInputMode: () -> Unit,
    onCloseToolbar: () -> Unit
) {
    val context = LocalContext.current
    Surface(
        color = Color.Black.copy(alpha = 0.82f),
        shape = RoundedCornerShape(topStart = 14.dp, topEnd = 14.dp),
        border = BorderStroke(0.5.dp, Color.White.copy(alpha = 0.14f)),
        modifier = modifier
            .fillMaxWidth()
            .imePadding()
            .navigationBarsPadding()
            .windowInsetsPadding(WindowInsets.displayCutout.only(WindowInsetsSides.Horizontal))
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            if (showTextInput) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    OutlinedTextField(
                        value = textDraft,
                        onValueChange = onTextDraftChanged,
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
                        onTextDraftChanged("")
                    }) {
                        Icon(
                            Icons.AutoMirrored.Filled.Send,
                            contentDescription = context.getString(R.string.viewer_cd_send),
                            tint = Color.White
                        )
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                LazyRow(
                    modifier = Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    item {
                        FilledTonalButton(
                            onClick = onToggleInputMode,
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 0.dp),
                            modifier = Modifier.height(34.dp)
                        ) {
                            Icon(
                                imageVector = if (inputMode == ControlInputMode.TOUCHPAD) {
                                    Icons.Default.Mouse
                                } else {
                                    Icons.Default.TouchApp
                                },
                                contentDescription = null,
                                modifier = Modifier.size(15.dp)
                            )
                            Spacer(modifier = Modifier.width(4.dp))
                            Text(
                                text = if (inputMode == ControlInputMode.TOUCHPAD) {
                                    context.getString(R.string.viewer_mode_touchpad)
                                } else {
                                    context.getString(R.string.viewer_mode_direct)
                                },
                                style = MaterialTheme.typography.labelMedium
                            )
                        }
                    }
                    item {
                        QuickKeyChip(context.getString(R.string.viewer_key_right_click)) {
                            val cx = cursorState.xNorm
                            val cy = cursorState.yNorm
                            controllerManager.sendPointer(PointerAction.DOWN, cx, cy, button = W2wProtocol.BUTTON_RIGHT)
                            controllerManager.sendPointer(PointerAction.UP, cx, cy, button = W2wProtocol.BUTTON_RIGHT)
                        }
                    }
                    item {
                        QuickKeyChip(context.getString(R.string.viewer_key_keyboard), onClick = onToggleTextInput)
                    }
                    item { QuickKeyChip("Esc") { controllerManager.sendKeyTap(27) } }
                    item { QuickKeyChip("Tab") { controllerManager.sendKeyTap(9) } }
                    item { QuickKeyChip("Ctrl+C") { controllerManager.sendKeyTap('C'.code, modifiers = W2wProtocol.MOD_CTRL) } }
                    item { QuickKeyChip("Ctrl+V") { controllerManager.sendKeyTap('V'.code, modifiers = W2wProtocol.MOD_CTRL) } }
                    item { QuickKeyChip("Alt+Tab") { controllerManager.sendKeyTap(9, modifiers = W2wProtocol.MOD_ALT) } }
                    item { QuickKeyChip("Win") { controllerManager.sendKeyTap(91, modifiers = W2wProtocol.MOD_META) } }
                    item { QuickKeyChip("Enter") { controllerManager.sendKeyTap(13) } }
                }

                Surface(
                    color = Color.White.copy(alpha = 0.14f),
                    shape = CircleShape,
                    modifier = Modifier
                        .size(32.dp)
                        .clickable(onClick = onCloseToolbar)
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(
                            imageVector = Icons.Default.Close,
                            contentDescription = context.getString(R.string.viewer_cd_close_toolbar),
                            tint = Color.White,
                            modifier = Modifier.size(16.dp)
                        )
                    }
                }
            }

            if (snapshot.remotePlatform.equals(W2wProtocol.PLATFORM_ANDROID, ignoreCase = true)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceEvenly
                ) {
                    NavShortcutButton(
                        Icons.AutoMirrored.Filled.ArrowBack,
                        context.getString(R.string.viewer_nav_back)
                    ) { controllerManager.sendAndroidNav(NavActionType.BACK) }
                    NavShortcutButton(
                        Icons.Default.Home,
                        context.getString(R.string.viewer_nav_home)
                    ) { controllerManager.sendAndroidNav(NavActionType.HOME) }
                    NavShortcutButton(
                        Icons.Default.ViewCarousel,
                        context.getString(R.string.viewer_nav_recents)
                    ) { controllerManager.sendAndroidNav(NavActionType.RECENTS) }
                    NavShortcutButton(
                        Icons.Default.Notifications,
                        context.getString(R.string.viewer_nav_notifications)
                    ) { controllerManager.sendAndroidNav(NavActionType.NOTIFICATIONS) }
                    NavShortcutButton(
                        Icons.Default.PowerSettingsNew,
                        context.getString(R.string.viewer_nav_power)
                    ) { controllerManager.sendAndroidNav(NavActionType.POWER_DIALOG) }
                }
            }
        }
    }
}

@Composable
private fun HudPillButton(
    icon: ImageVector,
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
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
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

@Composable
private fun QuickKeyChip(label: String, onClick: () -> Unit) {
    FilledTonalButton(
        onClick = onClick,
        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 0.dp),
        modifier = Modifier.height(34.dp)
    ) {
        Text(label, style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
private fun NavShortcutButton(
    icon: ImageVector,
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
