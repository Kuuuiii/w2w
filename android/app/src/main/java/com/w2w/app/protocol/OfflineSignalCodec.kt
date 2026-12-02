package com.w2w.app.protocol

import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.zip.DataFormatException
import java.util.zip.Deflater
import java.util.zip.Inflater

/**
 * L1 LAN UDP 47820 discovery beacon JSON payload, wire-compatible with `w2w-proto::LanBeacon`.
 */
data class LanBeacon(
    val v: Int = W2wProtocol.PROTOCOL_VERSION,
    val deviceId: String,
    val deviceName: String,
    val platform: String = W2wProtocol.PLATFORM_ANDROID,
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
                obj.has("signal_port") -> obj.optInt("signal_port", W2wProtocol.DEFAULT_SIGNAL_PORT)
                obj.has("listen_port") -> obj.optInt("listen_port", W2wProtocol.DEFAULT_SIGNAL_PORT)
                else -> W2wProtocol.DEFAULT_SIGNAL_PORT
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
                v = obj.optInt("v", W2wProtocol.PROTOCOL_VERSION),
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
        if (iceUfrag.isNotEmpty()) put("ice_ufrag", iceUfrag)
        if (icePwd.isNotEmpty()) put("ice_pwd", icePwd)
        if (dtlsFingerprint.isNotEmpty()) put("dtls_fingerprint", dtlsFingerprint)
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
         * Parses Rust `str0m` SDP lines (`a=candidate:`) or structured JSON candidates.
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

/**
 * L2 offline compact connection signal encoded as `w2w1:<base64url(deflate(json))>`.
 */
data class CompactSignal(
    val v: Int = W2wProtocol.PROTOCOL_VERSION,
    val role: String, // "offer" | "answer"
    val sessionId: String,
    val deviceName: String,
    val platform: String = W2wProtocol.PLATFORM_ANDROID,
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
                v = obj.optInt("v", W2wProtocol.PROTOCOL_VERSION),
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

object OfflineSignalCodec {
    fun encodeOfflineCode(signal: CompactSignal): String {
        val json = signal.toJsonString()
        W2wNative.encodeOfflineCodeOrNull(json)?.let { return it }
        val compressed = deflateRaw(json.toByteArray(StandardCharsets.UTF_8))
        val b64 = Base64.getUrlEncoder().withoutPadding().encodeToString(compressed)
        return W2wProtocol.OFFLINE_CODE_PREFIX + b64
    }

    fun decodeOfflineCode(code: String): CompactSignal {
        val trimmed = code.trim().replace("\n", "").replace("\r", "").replace(" ", "")
        require(trimmed.startsWith(W2wProtocol.OFFLINE_CODE_PREFIX)) {
            "Invalid offline code format: must start with ${W2wProtocol.OFFLINE_CODE_PREFIX}"
        }
        W2wNative.decodeOfflineCodeOrNull(trimmed)?.let { json ->
            return CompactSignal.fromJsonString(json)
        }
        val payload = trimmed.removePrefix(W2wProtocol.OFFLINE_CODE_PREFIX)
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
                    if (out.size() > W2wProtocol.MAX_INFLATED_SIGNAL_BYTES) {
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
}
