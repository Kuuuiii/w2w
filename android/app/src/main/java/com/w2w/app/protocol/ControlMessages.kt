package com.w2w.app.protocol

import com.w2w.app.log.AppLogger
import org.json.JSONObject

/**
 * Pointer / touch action kind aligned with `crates/w2w-proto/src/control.rs`.
 */
enum class PointerAction(val wireName: String) {
    MOVE("move"),
    DOWN("down"),
    UP("up"),
    SCROLL("scroll");

    companion object {
        fun fromWire(value: String): PointerAction =
            entries.firstOrNull { it.wireName.equals(value, ignoreCase = true) } ?: MOVE
    }
}

/**
 * Android system navigation buttons aligned with `crates/w2w-proto/src/control.rs`.
 */
enum class NavActionType(val wireName: String) {
    BACK("back"),
    HOME("home"),
    RECENTS("recents"),
    POWER_DIALOG("power_dialog"),
    NOTIFICATIONS("notifications");

    companion object {
        fun fromWire(value: String): NavActionType =
            entries.firstOrNull { it.wireName.equals(value, ignoreCase = true) } ?: BACK
    }
}

/**
 * Reliable ordered JSON control channel messages exchanged over `w2w-ctrl` / `"WK"`.
 */
sealed class ControlMessage {
    abstract fun toJsonString(): String

    data class AuthRequest(
        val controllerName: String,
        val controllerPlatform: String = W2wProtocol.PLATFORM_ANDROID,
        val sasCode: String,
        val caps: Int = 0
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "auth_request")
            put("controller_name", controllerName)
            put("controller_platform", controllerPlatform)
            put("sas_code", sasCode)
            put("caps", caps)
        }.toString()
    }

    data class AuthDecision(
        val accepted: Boolean,
        val reason: String? = null,
        val caps: Int = 0
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "auth_decision")
            put("accepted", accepted)
            if (reason != null) put("reason", reason)
            put("caps", caps)
        }.toString()
    }

    data class PointerEvent(
        val action: PointerAction,
        val xNorm: Float,
        val yNorm: Float,
        val button: Int = W2wProtocol.BUTTON_LEFT,
        val deltaY: Float = 0f
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "pointer_event")
            put("action", action.wireName)
            put("x_norm", xNorm.coerceIn(0f, 1f).toDouble())
            put("y_norm", yNorm.coerceIn(0f, 1f).toDouble())
            put("button", button)
            put("delta_y", deltaY.toDouble())
        }.toString()
    }

    data class KeyEvent(
        val keyCode: Int,
        val pressed: Boolean,
        val modifiers: Int = 0
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "key_event")
            put("key_code", keyCode)
            put("pressed", pressed)
            put("modifiers", modifiers)
        }.toString()
    }

    data class AndroidNavAction(
        val action: NavActionType
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "android_nav_action")
            put("action", action.wireName)
        }.toString()
    }

    data class Ping(
        val seq: Long,
        val sentMs: Long
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "ping")
            put("seq", seq)
            put("sent_ms", sentMs)
        }.toString()
    }

    data class Pong(
        val seq: Long,
        val echoedMs: Long
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "pong")
            put("seq", seq)
            put("echoed_ms", echoedMs)
        }.toString()
    }

    data class Disconnect(
        val reason: String
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "disconnect")
            put("reason", reason)
        }.toString()
    }

    data class FrameAck(
        val seq: Long,
        val receivedMs: Long
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "frame_ack")
            put("seq", seq)
            put("received_ms", receivedMs)
        }.toString()
    }

    data object RequestKeyframe : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "request_keyframe")
        }.toString()
    }

    data class DisplayInfo(
        val width: Int,
        val height: Int,
        val rotationDeg: Int = 0,
        val contentLeft: Float = 0f,
        val contentTop: Float = 0f,
        val contentRight: Float = 1f,
        val contentBottom: Float = 1f
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "display_info")
            put("width", width)
            put("height", height)
            put("rotation_deg", rotationDeg)
            put("content_left", contentLeft.coerceIn(0f, 1f).toDouble())
            put("content_top", contentTop.coerceIn(0f, 1f).toDouble())
            put("content_right", contentRight.coerceIn(0f, 1f).toDouble())
            put("content_bottom", contentBottom.coerceIn(0f, 1f).toDouble())
        }.toString()
    }

    data class DisplayCapabilities(
        val maxWidth: Int,
        val maxHeight: Int,
        val maxRefreshHz: Int,
        val supportsHevc: Boolean,
        val supportsHdr10: Boolean = false
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "display_capabilities")
            put("max_width", maxWidth)
            put("max_height", maxHeight)
            put("max_refresh_hz", maxRefreshHz)
            put("supports_hevc", supportsHevc)
            put("supports_hdr10", supportsHdr10)
        }.toString()
    }

    data class GamingChannelOffer(
        val udpPort: Int,
        val pubkeySec1B64: String,
        val preferredCodec: VideoCodec,
        val targetFps: Int,
        val targetBitrateKbps: Int,
        val gamingMode: Boolean
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "gaming_channel_offer")
            put("udp_port", udpPort)
            put("pubkey_sec1_b64", pubkeySec1B64)
            put("preferred_codec", preferredCodec.wireName)
            put("target_fps", targetFps)
            put("target_bitrate_kbps", targetBitrateKbps)
            put("gaming_mode", gamingMode)
        }.toString()
    }

    data class GamingChannelAccept(
        val udpPort: Int,
        val pubkeySec1B64: String,
        val selectedCodec: VideoCodec,
        val acceptedFps: Int,
        val accepted: Boolean
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "gaming_channel_accept")
            put("udp_port", udpPort)
            put("pubkey_sec1_b64", pubkeySec1B64)
            put("selected_codec", selectedCodec.wireName)
            put("accepted_fps", acceptedFps)
            put("accepted", accepted)
        }.toString()
    }

    data class GamingModeConfig(
        val enabled: Boolean,
        val targetFps: Int,
        val targetBitrateKbps: Int,
        val preferredCodec: VideoCodec
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "gaming_mode_config")
            put("enabled", enabled)
            put("target_fps", targetFps)
            put("target_bitrate_kbps", targetBitrateKbps)
            put("preferred_codec", preferredCodec.wireName)
        }.toString()
    }

    data class AudioConfig(
        val enabled: Boolean,
        val sampleRateHz: Int = 48_000,
        val channels: Int = 2,
        val codec: AudioCodec = AudioCodec.ADPCM,
        val frameDurationMs: Int = 10
    ) : ControlMessage() {
        override fun toJsonString(): String = JSONObject().apply {
            put("type", "audio_config")
            put("enabled", enabled)
            put("sample_rate_hz", sampleRateHz)
            put("channels", channels)
            put("codec", codec.wireName)
            put("frame_duration_ms", frameDurationMs)
        }.toString()
    }

    companion object {
        fun fromJsonString(raw: String): ControlMessage? {
            val obj = JSONObject(raw)
            return when (val type = obj.optString("type", "").lowercase()) {
                "auth_request" -> AuthRequest(
                    controllerName = obj.optString("controller_name", "Unknown Controller"),
                    controllerPlatform = obj.optString("controller_platform", "unknown"),
                    sasCode = obj.optString("sas_code", "0000"),
                    caps = obj.optInt("caps", 0)
                )

                "auth_decision" -> {
                    val reasonVal = if (obj.has("reason") && !obj.isNull("reason")) {
                        obj.optString("reason")
                    } else {
                        null
                    }
                    AuthDecision(
                        accepted = obj.optBoolean("accepted", false),
                        reason = reasonVal,
                        caps = obj.optInt("caps", 0)
                    )
                }

                "pointer_event" -> PointerEvent(
                    action = PointerAction.fromWire(obj.optString("action", "move")),
                    xNorm = obj.optDouble("x_norm", 0.0).toFloat().coerceIn(0f, 1f),
                    yNorm = obj.optDouble("y_norm", 0.0).toFloat().coerceIn(0f, 1f),
                    button = obj.optInt("button", W2wProtocol.BUTTON_LEFT),
                    deltaY = obj.optDouble("delta_y", 0.0).toFloat()
                )

                "key_event" -> KeyEvent(
                    keyCode = obj.optInt("key_code", 0),
                    pressed = obj.optBoolean("pressed", false),
                    modifiers = obj.optInt("modifiers", 0)
                )

                "android_nav_action" -> AndroidNavAction(
                    action = NavActionType.fromWire(obj.optString("action", "back"))
                )

                "ping" -> Ping(
                    seq = obj.optLong("seq", 0L),
                    sentMs = obj.optLong("sent_ms", 0L)
                )

                "pong" -> Pong(
                    seq = obj.optLong("seq", 0L),
                    echoedMs = if (obj.has("echoed_ms")) {
                        obj.optLong("echoed_ms", 0L)
                    } else {
                        obj.optLong("sent_ms", 0L)
                    }
                )

                "disconnect" -> Disconnect(
                    reason = obj.optString("reason", "peer_disconnected")
                )

                "frame_ack" -> FrameAck(
                    seq = obj.optLong("seq", 0L),
                    receivedMs = obj.optLong("received_ms", 0L)
                )

                "request_keyframe" -> RequestKeyframe

                "display_info" -> DisplayInfo(
                    width = obj.optInt("width", 0),
                    height = obj.optInt("height", 0),
                    rotationDeg = obj.optInt("rotation_deg", 0),
                    contentLeft = obj.optDouble("content_left", 0.0).toFloat().coerceIn(0f, 1f),
                    contentTop = obj.optDouble("content_top", 0.0).toFloat().coerceIn(0f, 1f),
                    contentRight = obj.optDouble("content_right", 1.0).toFloat().coerceIn(0f, 1f),
                    contentBottom = obj.optDouble("content_bottom", 1.0).toFloat().coerceIn(0f, 1f)
                )

                "display_capabilities" -> DisplayCapabilities(
                    maxWidth = obj.optInt("max_width", 1920),
                    maxHeight = obj.optInt("max_height", 1080),
                    maxRefreshHz = obj.optInt("max_refresh_hz", 60),
                    supportsHevc = obj.optBoolean("supports_hevc", false),
                    supportsHdr10 = obj.optBoolean("supports_hdr10", false)
                )

                "gaming_channel_offer" -> GamingChannelOffer(
                    udpPort = obj.optInt("udp_port", 0),
                    pubkeySec1B64 = obj.optString("pubkey_sec1_b64", ""),
                    preferredCodec = VideoCodec.fromWireName(obj.optString("preferred_codec", "H264")),
                    targetFps = obj.optInt("target_fps", 60),
                    targetBitrateKbps = obj.optInt("target_bitrate_kbps", 8000),
                    gamingMode = obj.optBoolean("gaming_mode", false)
                )

                "gaming_channel_accept" -> GamingChannelAccept(
                    udpPort = obj.optInt("udp_port", 0),
                    pubkeySec1B64 = obj.optString("pubkey_sec1_b64", ""),
                    selectedCodec = VideoCodec.fromWireName(obj.optString("selected_codec", "H264")),
                    acceptedFps = obj.optInt("accepted_fps", 60),
                    accepted = obj.optBoolean("accepted", false)
                )

                "gaming_mode_config" -> GamingModeConfig(
                    enabled = obj.optBoolean("enabled", false),
                    targetFps = obj.optInt("target_fps", 60),
                    targetBitrateKbps = obj.optInt("target_bitrate_kbps", 8000),
                    preferredCodec = VideoCodec.fromWireName(obj.optString("preferred_codec", "H264"))
                )

                "audio_config" -> AudioConfig(
                    enabled = obj.optBoolean("enabled", false),
                    sampleRateHz = obj.optInt("sample_rate_hz", 48_000),
                    channels = obj.optInt("channels", 2).coerceIn(1, 2),
                    codec = AudioCodec.fromWireName(obj.optString("codec", "Adpcm")),
                    frameDurationMs = obj.optInt("frame_duration_ms", 10).coerceIn(5, 60)
                )

                else -> {
                    AppLogger.w("W2wProtocol", "Ignoring unknown ControlMessage type: '$type'")
                    null
                }
            }
        }
    }
}
