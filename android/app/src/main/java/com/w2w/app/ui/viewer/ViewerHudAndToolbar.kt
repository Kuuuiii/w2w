package com.w2w.app.ui.viewer

import android.content.pm.ActivityInfo
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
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
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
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

@Composable
fun ViewerTopHud(
    modifier: Modifier,
    snapshot: ControllerSessionSnapshot,
    displayMode: DisplayMode,
    orientationMode: ViewerOrientationMode,
    privacyMaskEnabled: Boolean,
    onToggleToolbar: () -> Unit,
    onToggleAudio: () -> Unit,
    onToggleGamingMode: () -> Unit,
    onTogglePointerCapture: () -> Unit,
    onToggleDisplayMode: () -> Unit,
    onCycleOrientation: () -> Unit,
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

    Surface(
        color = Color.Black.copy(alpha = 0.65f),
        shape = RoundedCornerShape(bottomStart = 14.dp, bottomEnd = 14.dp),
        modifier = modifier.fillMaxWidth()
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
                            text = displayRemoteName,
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

                IconButton(onClick = onToggleToolbar) {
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

            // Compact scrollable HUD pills: Audio ON/Mute, Gaming Mode, Mouse Lock, Fit/Fill, Rotate, Telemetry
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                if (snapshot.state == ControllerConnState.CONNECTED) {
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
    onToggleInputMode: () -> Unit
) {
    val context = LocalContext.current
    Surface(
        color = Color.Black.copy(alpha = 0.78f),
        shape = RoundedCornerShape(topStart = 16.dp, topEnd = 16.dp),
        modifier = modifier.fillMaxWidth()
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

@Composable
private fun QuickKeyChip(label: String, onClick: () -> Unit) {
    FilledTonalButton(onClick = onClick) {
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
