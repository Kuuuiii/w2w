package com.w2w.app.protocol

import com.w2w.app.log.AppLogger
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import java.util.zip.DataFormatException
import java.util.zip.Deflater
import java.util.zip.Inflater

/**
 * w2w 跨四端（Windows / macOS / Linux / Android）统一协议实现。
 * 与 crates/w2w-proto 保持 100% 字节级互通。
 */
object W2wProtocol {
    const val PROTOCOL_VERSION: Int = 1
    const val UDP_DISCOVERY_PORT: Int = 47820
    const val LAN_MULTICAST_ADDR_V4: String = "239.255.47.82"
    const val DEFAULT_SIGNAL_PORT: Int = 47821
    const val OFFLINE_CODE_PREFIX: String = "w2w1:"

    val MEDIA_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), '2'.code.toByte())
    val MEDIA_CHUNK_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), 'C'.code.toByte())
    val CONTROL_STREAM_MAGIC: ByteArray = byteArrayOf('W'.code.toByte(), 'K'.code.toByte())

    const val MEDIA_HEADER_SIZE: Int = 24
    const val MEDIA_CHUNK_HEADER_SIZE: Int = 12
    const val MAX_MEDIA_PAYLOAD_BYTES: Int = 32 * 1024 * 1024
    const val MAX_CONTROL_PAYLOAD_BYTES: Int = 256 * 1024
    const val MAX_INFLATED_SIGNAL_BYTES: Int = 256 * 1024

    const val CODEC_H264: Int = 1
    const val CODEC_JPEG: Int = 2
    const val CODEC_RGBA: Int = 3
    const val CODEC_HEVC: Int = 4
    const val CODEC_AV1: Int = 5

    enum class VideoCodec(val code: Int, val wireName: String) {
        H264(CODEC_H264, "H264"),
        JPEG(CODEC_JPEG, "Jpeg"),
        RGBA(CODEC_RGBA, "Rgba"),
        HEVC(CODEC_HEVC, "Hevc"),
        AV1(CODEC_AV1, "Av1");

        companion object {
            fun fromCode(code: Int): VideoCodec? = entries.firstOrNull { it.code == code }

            fun fromWireName(raw: String): VideoCodec = when (raw.trim().lowercase()) {
                "h264", "avc" -> H264
                "jpeg", "jpg" -> JPEG
                "rgba" -> RGBA
                "hevc", "h265" -> HEVC
                "av1" -> AV1
                else -> H264
            }
        }
    }

    const val FLAG_KEYFRAME: Int = 0x01
    const val FLAG_ROTATION_SHIFT: Int = 1
    const val FLAG_ROTATION_MASK: Int = 0x06
    const val FRAME_FLAG_GAMING_MODE: Int = 0x08

    // 能力位掩码（协商启用 RequestKeyframe / DisplayInfo / 低延迟 / Gaming UDP 特性）
    const val CAP_KEYFRAME_REQUEST: Int = 1 shl 0
    const val CAP_DISPLAY_INFO: Int = 1 shl 1
    const val CAP_LOW_LATENCY: Int = 1 shl 2
    const val CAP_UDP_MEDIA: Int = 1 shl 3
    const val CAP_BINARY_INPUT: Int = 1 shl 4
    const val CAP_FEC: Int = 1 shl 5
    const val CAP_GAMING_240HZ: Int = 1 shl 6
    const val CAP_CODEC_HEVC: Int = 1 shl 7
    const val CAP_INTRA_REFRESH: Int = 1 shl 8
    const val CAP_HDR10: Int = 1 shl 9

    const val LOCAL_CAPABILITIES: Int =
        CAP_KEYFRAME_REQUEST or
            CAP_DISPLAY_INFO or
            CAP_LOW_LATENCY or
            CAP_UDP_MEDIA or
            CAP_BINARY_INPUT or
            CAP_FEC or
            CAP_GAMING_240HZ or
            CAP_CODEC_HEVC

    fun rotationDegFromFlags(flags: Int): Int = ((flags shr FLAG_ROTATION_SHIFT) and 0x03) * 90

    fun flagsWithRotation(
        keyframe: Boolean,
        rotationDeg: Int,
        gamingMode: Boolean = false
    ): Int {
        val rotCode = (((rotationDeg % 360) + 360) % 360) / 90
        return (if (keyframe) FLAG_KEYFRAME else 0) or
            ((rotCode and 0x03) shl FLAG_ROTATION_SHIFT) or
            (if (gamingMode) FRAME_FLAG_GAMING_MODE else 0)
    }

    const val PLATFORM_ANDROID: String = "android"
    const val PLATFORM_WINDOWS: String = "windows"
    const val PLATFORM_LINUX: String = "linux"
    const val PLATFORM_MACOS: String = "macos"

    // 键盘修饰键掩码，与 crates/w2w-proto/src/control.rs 完全一致
    const val MOD_SHIFT: Int = 0x01
    const val MOD_CTRL: Int = 0x02
    const val MOD_ALT: Int = 0x04
    const val MOD_META: Int = 0x08

    // 鼠标按键编号，与 crates/w2w-proto/src/control.rs 完全一致
    const val BUTTON_LEFT: Int = 0
    const val BUTTON_RIGHT: Int = 1
    const val BUTTON_MIDDLE: Int = 2

    private val secureRandom = SecureRandom()

    fun randomHex(byteCount: Int): String {
        val bytes = ByteArray(byteCount)
        secureRandom.nextBytes(bytes)
        return bytes.joinToString("") { "%02x".format(it) }
    }

    /**
     * 与 crates/w2w-proto::compute_sas_code 完全一致的顺序无关 4 位 SAS 校验码派生：
     * SHA-256("w2w-sas-v1:" + min(a, b) + ":" + max(a, b)) 取前 4 字节大端 u32 % 10_000。
     */
    fun computeSasCode(nonceA: String, nonceB: String): String {
        val (first, second) = if (nonceA <= nonceB) nonceA to nonceB else nonceB to nonceA
        W2wNative.deriveSas4OrNull("$first:$second")?.let { return it }
        val md = MessageDigest.getInstance("SHA-256")
        md.update("w2w-sas-v1:".toByteArray(StandardCharsets.UTF_8))
        md.update(first.toByteArray(StandardCharsets.UTF_8))
        md.update(":".toByteArray(StandardCharsets.UTF_8))
        md.update(second.toByteArray(StandardCharsets.UTF_8))
        val digest = md.digest()
        val value = ((digest[0].toInt() and 0xFF) shl 24) or
            ((digest[1].toInt() and 0xFF) shl 16) or
            ((digest[2].toInt() and 0xFF) shl 8) or
            (digest[3].toInt() and 0xFF)
        val positive = value.toLong() and 0xFFFFFFFFL
        return "%04d".format(positive % 10_000L)
    }

    fun deriveSas4(vararg parts: String): String {
        return when (parts.size) {
            0 -> randomSas4()
            1 -> computeSasCode(parts[0], "")
            2 -> computeSasCode(parts[0], parts[1])
            else -> computeSasCode(parts.first(), parts.drop(1).joinToString("|"))
        }
    }

    fun randomSas4(): String = "%04d".format(secureRandom.nextInt(10_000))

    // -------------------------------------------------------------------------
    // L1: LAN UDP 47820 JSON 发现信标（与 w2w-proto::LanBeacon 严格一致）
    // -------------------------------------------------------------------------

    data class LanBeacon(
        val v: Int = PROTOCOL_VERSION,
        val deviceId: String,
        val deviceName: String,
        val platform: String = PLATFORM_ANDROID,
        val signalPort: Int,
        val hostReady: Boolean,
        val overlayIps: List<String> = emptyList(),
        val pubkeyFp: String? = null
    ) {
        fun toJsonString(): String {
            val obj = JSONObject()
            obj.put("v", v)
            obj.put("device_id", deviceId)
            obj.put("device_name", deviceName)
            obj.put("platform", platform)
            obj.put("signal_port", signalPort)
            obj.put("host_ready", hostReady)
            val arr = JSONArray()
            overlayIps.forEach { arr.put(it) }
            obj.put("overlay_ips", arr)
            if (!pubkeyFp.isNullOrBlank()) {
                obj.put("pubkey_fp", pubkeyFp)
            }
            return obj.toString()
        }

        companion object {
            fun fromJsonString(raw: String): LanBeacon {
                val obj = JSONObject(raw)
                val port = when {
                    obj.has("signal_port") -> obj.optInt("signal_port", DEFAULT_SIGNAL_PORT)
                    obj.has("listen_port") -> obj.optInt("listen_port", DEFAULT_SIGNAL_PORT)
                    else -> DEFAULT_SIGNAL_PORT
                }
                val overlayList = mutableListOf<String>()
                val arr = obj.optJSONArray("overlay_ips")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val ip = arr.optString(i, "").trim()
                        if (ip.isNotEmpty()) overlayList.add(ip)
                    }
                }
                val fp = if (obj.has("pubkey_fp") && !obj.isNull("pubkey_fp")) {
                    obj.optString("pubkey_fp").takeIf { it.isNotBlank() }
                } else {
                    null
                }
                return LanBeacon(
                    v = obj.optInt("v", PROTOCOL_VERSION),
                    deviceId = obj.getString("device_id"),
                    deviceName = obj.optString("device_name", "Unknown Device"),
                    platform = obj.optString("platform", "unknown"),
                    signalPort = port,
                    hostReady = obj.optBoolean("host_ready", false),
                    overlayIps = overlayList,
                    pubkeyFp = fp
                )
            }
        }
    }

    // -------------------------------------------------------------------------
    // L2: 离线紧凑连接码 w2w1:<base64url(deflate(json))>
    // 严格兼容 w2w-proto::CompactSignal (sdp_or_offer) 与结构化候选地址
    // -------------------------------------------------------------------------

    data class IceCandidateInfo(
        val ip: String,
        val port: Int,
        val kind: String = "lan",
        val transport: String = "tcp"
    ) {
        fun toJson(): JSONObject = JSONObject().apply {
            put("ip", ip)
            put("port", port)
            put("kind", kind)
            put("transport", transport)
        }

        companion object {
            fun fromJson(obj: JSONObject): IceCandidateInfo = IceCandidateInfo(
                ip = obj.getString("ip"),
                port = obj.getInt("port"),
                kind = obj.optString("kind", "lan"),
                transport = obj.optString("transport", "tcp")
            )
        }
    }

    data class SdpMin(
        val iceUfrag: String,
        val icePwd: String,
        val dtlsFingerprint: String,
        val candidates: List<IceCandidateInfo>
    ) {
        fun toJson(): JSONObject = JSONObject().apply {
            put("ice_ufrag", iceUfrag)
            put("ice_pwd", icePwd)
            put("dtls_fingerprint", dtlsFingerprint)
            val arr = JSONArray()
            candidates.forEach { arr.put(it.toJson()) }
            put("candidates", arr)
        }

        companion object {
            fun fromJson(obj: JSONObject): SdpMin {
                val list = mutableListOf<IceCandidateInfo>()
                val arr = obj.optJSONArray("candidates")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        arr.optJSONObject(i)?.let { list.add(IceCandidateInfo.fromJson(it)) }
                    }
                }
                return SdpMin(
                    iceUfrag = obj.optString("ice_ufrag", ""),
                    icePwd = obj.optString("ice_pwd", ""),
                    dtlsFingerprint = obj.optString("dtls_fingerprint", ""),
                    candidates = list
                )
            }

            /**
             * 解析 Rust str0m 标准 SDP 文本里的 `a=candidate:` 行，提取 IP 与端口候选。
             */
            fun parseFromSdpOrJson(raw: String): SdpMin {
                val trimmed = raw.trim()
                if (trimmed.startsWith("{")) {
                    runCatching { return fromJson(JSONObject(trimmed)) }
                }
                val candidates = mutableListOf<IceCandidateInfo>()
                var ufrag = ""
                var pwd = ""
                var fp = ""
                trimmed.lineSequence().forEach { line ->
                    val l = line.trim()
                    when {
                        l.startsWith("a=ice-ufrag:") -> ufrag = l.removePrefix("a=ice-ufrag:").trim()
                        l.startsWith("a=ice-pwd:") -> pwd = l.removePrefix("a=ice-pwd:").trim()
                        l.startsWith("a=fingerprint:") -> fp = l.removePrefix("a=fingerprint:").trim()
                        l.startsWith("a=candidate:") -> {
                            // RFC 8445: a=candidate:<foundation> <component> <proto> <prio> <ip> <port> typ <type> ...
                            val parts = l.removePrefix("a=candidate:").trim().split(Regex("\\s+"))
                            if (parts.size >= 6) {
                                val proto = parts[2].lowercase()
                                val ip = parts[4]
                                val port = parts[5].toIntOrNull()
                                if (port != null && port in 1..65535) {
                                    val kind = when {
                                        ip.startsWith("100.") || ip.startsWith("fd7a:115c:a1e0:") -> "overlay"
                                        ip.contains(':') -> "ipv6"
                                        else -> "lan"
                                    }
                                    candidates.add(IceCandidateInfo(ip, port, kind, proto))
                                }
                            }
                        }
                    }
                }
                return SdpMin(ufrag, pwd, fp, candidates)
            }
        }
    }

    data class CompactSignal(
        val v: Int = PROTOCOL_VERSION,
        val role: String, // "offer" | "answer"
        val sessionId: String,
        val deviceName: String,
        val platform: String = PLATFORM_ANDROID,
        val sasNonce: String,
        val sdpMin: SdpMin,
        val rawSdpOrOffer: String? = null
    ) {
        fun toJsonString(): String {
            val sdpString = rawSdpOrOffer ?: sdpMin.toJson().toString()
            return JSONObject().apply {
                put("v", v)
                put("role", role)
                put("session_id", sessionId)
                put("device_name", deviceName)
                put("platform", platform)
                put("sas_nonce", sasNonce)
                put("sdp_or_offer", sdpString)
            }.toString()
        }

        companion object {
            fun fromJsonString(raw: String): CompactSignal {
                val obj = JSONObject(raw)
                val sdpText = if (obj.has("sdp_or_offer") && !obj.isNull("sdp_or_offer")) {
                    obj.getString("sdp_or_offer")
                } else {
                    null
                }
                val parsedSdpMin = when {
                    obj.has("sdp_min") && !obj.isNull("sdp_min") ->
                        SdpMin.fromJson(obj.getJSONObject("sdp_min"))
                    sdpText != null ->
                        SdpMin.parseFromSdpOrJson(sdpText)
                    else ->
                        SdpMin("", "", "", emptyList())
                }
                return CompactSignal(
                    v = obj.optInt("v", PROTOCOL_VERSION),
                    role = obj.optString("role", "offer"),
                    sessionId = obj.getString("session_id"),
                    deviceName = obj.optString("device_name", "w2w-peer"),
                    platform = obj.optString("platform", "unknown"),
                    sasNonce = obj.optString("sas_nonce", ""),
                    sdpMin = parsedSdpMin,
                    rawSdpOrOffer = sdpText
                )
            }
        }
    }

    fun encodeOfflineCode(signal: CompactSignal): String {
        val json = signal.toJsonString()
        W2wNative.encodeOfflineCodeOrNull(json)?.let { return it }
        val compressed = deflateRaw(json.toByteArray(StandardCharsets.UTF_8))
        val b64 = Base64.getUrlEncoder().withoutPadding().encodeToString(compressed)
        return OFFLINE_CODE_PREFIX + b64
    }

    fun decodeOfflineCode(code: String): CompactSignal {
        val trimmed = code.trim().replace("\n", "").replace("\r", "").replace(" ", "")
        require(trimmed.startsWith(OFFLINE_CODE_PREFIX)) {
            "连接码格式无效，必须以 $OFFLINE_CODE_PREFIX 开头"
        }
        W2wNative.decodeOfflineCodeOrNull(trimmed)?.let { json ->
            return CompactSignal.fromJsonString(json)
        }
        val payload = trimmed.removePrefix(OFFLINE_CODE_PREFIX)
        val compressed = Base64.getUrlDecoder().decode(payload)
        val jsonBytes = inflateAuto(compressed)
        val json = String(jsonBytes, StandardCharsets.UTF_8)
        return CompactSignal.fromJsonString(json)
    }

    private fun deflateRaw(input: ByteArray): ByteArray {
        val deflater = Deflater(Deflater.BEST_COMPRESSION, true)
        return try {
            deflater.setInput(input)
            deflater.finish()
            val out = ByteArrayOutputStream(input.size)
            val buffer = ByteArray(1024)
            while (!deflater.finished()) {
                val count = deflater.deflate(buffer)
                if (count <= 0) break
                out.write(buffer, 0, count)
            }
            out.toByteArray()
        } finally {
            deflater.end()
        }
    }

    private fun inflateAuto(compressed: ByteArray): ByteArray {
        return try {
            inflateWithMode(compressed, nowrap = true)
        } catch (_: DataFormatException) {
            inflateWithMode(compressed, nowrap = false)
        }
    }

    private fun inflateWithMode(compressed: ByteArray, nowrap: Boolean): ByteArray {
        val inflater = Inflater(nowrap)
        return try {
            inflater.setInput(compressed)
            val out = ByteArrayOutputStream(compressed.size * 2)
            val buffer = ByteArray(1024)
            while (!inflater.finished()) {
                val count = inflater.inflate(buffer)
                if (count == 0) {
                    if (inflater.needsInput() || inflater.needsDictionary()) break
                } else {
                    out.write(buffer, 0, count)
                    if (out.size() > MAX_INFLATED_SIGNAL_BYTES) {
                        throw IllegalArgumentException("Offline signal payload exceeds limit")
                    }
                }
            }
            val result = out.toByteArray()
            if (result.isEmpty()) throw DataFormatException("Empty inflated payload")
            result
        } finally {
            inflater.end()
        }
    }

    // -------------------------------------------------------------------------
    // 媒体帧大端头 (24 字节) 与分片头 (12 字节 "WC")
    // -------------------------------------------------------------------------

    data class MediaFrameHeader(
        val codec: Int,
        val flags: Int,
        val width: Int,
        val height: Int,
        val seq: Long,
        val timestampMs: Long,
        val payloadLen: Int
    ) {
        val isKeyframe: Boolean get() = (flags and FLAG_KEYFRAME) != 0
        val rotationDeg: Int get() = rotationDegFromFlags(flags)
        val isGamingMode: Boolean get() = (flags and FRAME_FLAG_GAMING_MODE) != 0
        val videoCodec: VideoCodec? get() = VideoCodec.fromCode(codec)

        fun encodeInto(out: ByteArray, offset: Int = 0, overridePayloadLen: Int = payloadLen) {
            require(out.size - offset >= MEDIA_HEADER_SIZE) {
                "Destination buffer requires $MEDIA_HEADER_SIZE bytes"
            }
            require(width in 0..0xFFFF) { "width out of u16 range: $width" }
            require(height in 0..0xFFFF) { "height out of u16 range: $height" }
            require(overridePayloadLen in 0..MAX_MEDIA_PAYLOAD_BYTES) {
                "payloadLen out of range: $overridePayloadLen"
            }
            out[offset] = MEDIA_MAGIC[0]
            out[offset + 1] = MEDIA_MAGIC[1]
            out[offset + 2] = codec.toByte()
            out[offset + 3] = flags.toByte()
            out[offset + 4] = ((width ushr 8) and 0xFF).toByte()
            out[offset + 5] = (width and 0xFF).toByte()
            out[offset + 6] = ((height ushr 8) and 0xFF).toByte()
            out[offset + 7] = (height and 0xFF).toByte()
            val seqInt = (seq and 0xFFFFFFFFL).toInt()
            out[offset + 8] = ((seqInt ushr 24) and 0xFF).toByte()
            out[offset + 9] = ((seqInt ushr 16) and 0xFF).toByte()
            out[offset + 10] = ((seqInt ushr 8) and 0xFF).toByte()
            out[offset + 11] = (seqInt and 0xFF).toByte()
            out[offset + 12] = ((timestampMs ushr 56) and 0xFFL).toByte()
            out[offset + 13] = ((timestampMs ushr 48) and 0xFFL).toByte()
            out[offset + 14] = ((timestampMs ushr 40) and 0xFFL).toByte()
            out[offset + 15] = ((timestampMs ushr 32) and 0xFFL).toByte()
            out[offset + 16] = ((timestampMs ushr 24) and 0xFFL).toByte()
            out[offset + 17] = ((timestampMs ushr 16) and 0xFFL).toByte()
            out[offset + 18] = ((timestampMs ushr 8) and 0xFFL).toByte()
            out[offset + 19] = (timestampMs and 0xFFL).toByte()
            out[offset + 20] = ((overridePayloadLen ushr 24) and 0xFF).toByte()
            out[offset + 21] = ((overridePayloadLen ushr 16) and 0xFF).toByte()
            out[offset + 22] = ((overridePayloadLen ushr 8) and 0xFF).toByte()
            out[offset + 23] = (overridePayloadLen and 0xFF).toByte()
        }

        fun encode(): ByteArray {
            val out = ByteArray(MEDIA_HEADER_SIZE)
            encodeInto(out, 0, payloadLen)
            return out
        }

        companion object {
            fun decode(bytes: ByteArray, offset: Int = 0): MediaFrameHeader {
                require(bytes.size - offset >= MEDIA_HEADER_SIZE) {
                    "MediaFrameHeader requires $MEDIA_HEADER_SIZE bytes"
                }
                require(bytes[offset] == MEDIA_MAGIC[0] && bytes[offset + 1] == MEDIA_MAGIC[1]) {
                    "Invalid media frame magic"
                }
                val buf = ByteBuffer.wrap(bytes, offset + 2, MEDIA_HEADER_SIZE - 2)
                    .order(ByteOrder.BIG_ENDIAN)
                val codec = buf.get().toInt() and 0xFF
                val flags = buf.get().toInt() and 0xFF
                val width = buf.short.toInt() and 0xFFFF
                val height = buf.short.toInt() and 0xFFFF
                val seq = buf.int.toLong() and 0xFFFFFFFFL
                val timestampMs = buf.long
                val payloadLen = buf.int
                require(payloadLen in 0..MAX_MEDIA_PAYLOAD_BYTES) {
                    "Invalid media payload length: $payloadLen"
                }
                return MediaFrameHeader(
                    codec = codec,
                    flags = flags,
                    width = width,
                    height = height,
                    seq = seq,
                    timestampMs = timestampMs,
                    payloadLen = payloadLen
                )
            }
        }
    }

    data class MediaFrame(
        val header: MediaFrameHeader,
        val payload: ByteArray
    ) {
        fun encode(): ByteArray {
            val headerBytes = header.copy(payloadLen = payload.size).encode()
            val out = ByteArray(MEDIA_HEADER_SIZE + payload.size)
            System.arraycopy(headerBytes, 0, out, 0, MEDIA_HEADER_SIZE)
            System.arraycopy(payload, 0, out, MEDIA_HEADER_SIZE, payload.size)
            return out
        }

        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is MediaFrame) return false
            return header == other.header && payload.contentEquals(other.payload)
        }

        override fun hashCode(): Int = 31 * header.hashCode() + payload.contentHashCode()

        companion object {
            fun decode(bytes: ByteArray): MediaFrame {
                val header = MediaFrameHeader.decode(bytes, 0)
                require(bytes.size >= MEDIA_HEADER_SIZE + header.payloadLen) {
                    "Truncated media frame payload"
                }
                val payload = bytes.copyOfRange(
                    MEDIA_HEADER_SIZE,
                    MEDIA_HEADER_SIZE + header.payloadLen
                )
                return MediaFrame(header, payload)
            }
        }
    }

    // -------------------------------------------------------------------------
    // 控制通道消息 (JSON, 与 crates/w2w-proto/src/control.rs 严格对齐)
    // -------------------------------------------------------------------------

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

    sealed class ControlMessage {
        abstract fun toJsonString(): String

        data class AuthRequest(
            val controllerName: String,
            val controllerPlatform: String = PLATFORM_ANDROID,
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
            val button: Int = BUTTON_LEFT,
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
                        button = obj.optInt("button", BUTTON_LEFT),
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

                    else -> {
                        AppLogger.w("W2wProtocol", "Ignoring unknown ControlMessage type: '$type'")
                        null
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // L3: 结构化失败诊断三元组
    // -------------------------------------------------------------------------

    enum class DiagnosticSeverity {
        INFO,
        WARNING,
        ERROR
    }

    data class DiagnosticTriplet(
        val localNet: String,
        val remoteNet: String,
        val failureReason: String,
        val suggestedAction: String,
        val severity: DiagnosticSeverity = DiagnosticSeverity.ERROR
    )
}
