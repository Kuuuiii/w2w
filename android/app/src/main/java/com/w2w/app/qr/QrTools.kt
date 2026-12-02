package com.w2w.app.qr

import android.graphics.Bitmap
import android.graphics.Color
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.EncodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.GlobalHistogramBinarizer
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import com.w2w.app.protocol.W2wProtocol
import java.net.Inet6Address
import java.net.InetAddress

sealed class ParsedDirectTarget {
    data class OfflineCode(val code: String) : ParsedDirectTarget()
    data class DirectAddress(val host: String, val port: Int, val kind: String) : ParsedDirectTarget()
}

/**
 * Pure-offline QR code generator/decoder (ZXing) and direct LAN/IPv6/offline-code target parser.
 */
object QrTools {

    private val decodeHints: Map<DecodeHintType, Any> = mapOf(
        DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
        DecodeHintType.TRY_HARDER to true,
        DecodeHintType.CHARACTER_SET to "UTF-8"
    )

    fun parseDirectTarget(
        raw: String,
        defaultPort: Int = W2wProtocol.DEFAULT_SIGNAL_PORT
    ): Result<ParsedDirectTarget> {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) {
            return Result.failure(IllegalArgumentException("Target input is empty"))
        }

        // Strip optional w2w:// scheme prefix gracefully
        val withoutScheme = if (trimmed.startsWith("w2w://", ignoreCase = true)) {
            trimmed.substring(6).trim().trimEnd('/')
        } else {
            trimmed
        }

        if (withoutScheme.isEmpty()) {
            return Result.failure(IllegalArgumentException("Target input is empty"))
        }

        // 1. Offline connection code (w2w1:...)
        val compactNoWs = withoutScheme.replace(Regex("\\s+"), "")
        if (compactNoWs.startsWith(W2wProtocol.OFFLINE_CODE_PREFIX, ignoreCase = true)) {
            val normalizedCode = W2wProtocol.OFFLINE_CODE_PREFIX +
                compactNoWs.substring(W2wProtocol.OFFLINE_CODE_PREFIX.length)
            val payload = normalizedCode.removePrefix(W2wProtocol.OFFLINE_CODE_PREFIX)
            if (payload.isEmpty()) {
                return Result.failure(IllegalArgumentException("Offline code payload is empty"))
            }
            return Result.success(ParsedDirectTarget.OfflineCode(normalizedCode))
        }

        // 2. Bracketed IPv6: [240e:390::1]:47821 or [240e:390::1]
        if (withoutScheme.startsWith("[")) {
            val closeIdx = withoutScheme.indexOf(']')
            if (closeIdx <= 1) {
                return Result.failure(IllegalArgumentException("Invalid bracketed IPv6 syntax"))
            }
            val rawHost = stripScopeId(withoutScheme.substring(1, closeIdx).trim())
            val rest = withoutScheme.substring(closeIdx + 1).trim()
            val port = when {
                rest.isEmpty() -> defaultPort
                rest.startsWith(":") -> parsePort(rest.substring(1))
                    ?: return Result.failure(IllegalArgumentException("Invalid port in IPv6 address"))
                else -> return Result.failure(IllegalArgumentException("Unexpected trailing text after IPv6"))
            }
            if (!isValidIpv6Literal(rawHost)) {
                return Result.failure(IllegalArgumentException("Invalid IPv6 address: $rawHost"))
            }
            return Result.success(
                ParsedDirectTarget.DirectAddress(
                    host = rawHost,
                    port = port,
                    kind = classifyIpv6Kind(rawHost)
                )
            )
        }

        // 3. Bare IPv6 (contains >= 2 colons): 240e:390::1
        val colonCount = withoutScheme.count { it == ':' }
        if (colonCount >= 2) {
            val rawHost = stripScopeId(withoutScheme)
            if (!isValidIpv6Literal(rawHost)) {
                return Result.failure(IllegalArgumentException("Invalid bare IPv6 address: $rawHost"))
            }
            return Result.success(
                ParsedDirectTarget.DirectAddress(
                    host = rawHost,
                    port = defaultPort,
                    kind = classifyIpv6Kind(rawHost)
                )
            )
        }

        // 4. IPv4 with optional :port: 192.168.1.88:47821 or 192.168.1.88
        val hostPart: String
        val port: Int
        if (colonCount == 1) {
            val idx = withoutScheme.indexOf(':')
            hostPart = withoutScheme.substring(0, idx).trim()
            port = parsePort(withoutScheme.substring(idx + 1).trim())
                ?: return Result.failure(IllegalArgumentException("Invalid port in IPv4 address"))
        } else {
            hostPart = withoutScheme
            port = defaultPort
        }

        val octets = parseIpv4Octets(hostPart)
            ?: return Result.failure(IllegalArgumentException("Invalid IPv4 address: $hostPart"))
        val kind = if (octets[0] == 100 && octets[1] in 64..127) "overlay" else "lan"
        return Result.success(
            ParsedDirectTarget.DirectAddress(
                host = hostPart,
                port = port,
                kind = kind
            )
        )
    }

    fun generateQrBitmap(content: String, sizePx: Int = 512): Bitmap? {
        if (content.isBlank() || sizePx <= 0) return null
        return runCatching {
            val hints = mapOf(
                EncodeHintType.CHARACTER_SET to "UTF-8",
                EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M,
                EncodeHintType.MARGIN to 2
            )
            val matrix = QRCodeWriter().encode(content, BarcodeFormat.QR_CODE, sizePx, sizePx, hints)
            val width = matrix.width
            val height = matrix.height
            val pixels = IntArray(width * height)
            for (y in 0 until height) {
                val rowOffset = y * width
                for (x in 0 until width) {
                    pixels[rowOffset + x] = if (matrix.get(x, y)) Color.BLACK else Color.WHITE
                }
            }
            Bitmap.createBitmap(pixels, width, height, Bitmap.Config.ARGB_8888)
        }.getOrNull()
    }

    fun decodeQrFromYuv(data: ByteArray, width: Int, height: Int): String? {
        if (width <= 0 || height <= 0 || data.size < width * height) return null
        val reader = MultiFormatReader().apply { setHints(decodeHints) }
        return try {
            // 1. Try centered viewfinder crop first: boosts contrast & binarization accuracy when
            //    scanning a bright monitor QR surrounded by dark UI/background.
            val cropSide = (minOf(width, height) * 0.78f).toInt().coerceAtLeast(1)
            val cropLeft = ((width - cropSide) / 2).coerceAtLeast(0)
            val cropTop = ((height - cropSide) / 2).coerceAtLeast(0)
            if (cropSide < minOf(width, height)) {
                val cropped = PlanarYUVLuminanceSource(
                    data,
                    width,
                    height,
                    cropLeft,
                    cropTop,
                    cropSide,
                    cropSide,
                    false
                )
                tryDecodeLuminance(reader, cropped)?.let { return it }
            }

            // 2. Fallback to full frame for wide/off-center QR codes.
            val fullSource = PlanarYUVLuminanceSource(
                data,
                width,
                height,
                0,
                0,
                width,
                height,
                false
            )
            tryDecodeLuminance(reader, fullSource)
        } catch (_: Throwable) {
            null
        } finally {
            reader.reset()
        }
    }

    fun decodeQrFromBitmap(bitmap: Bitmap): String? {
        val scaled = downscaleIfNeeded(bitmap, maxSide = 1400)
        val reader = MultiFormatReader().apply { setHints(decodeHints) }
        return try {
            val width = scaled.width
            val height = scaled.height
            val pixels = IntArray(width * height)
            scaled.getPixels(pixels, 0, width, 0, 0, width, height)
            val source = RGBLuminanceSource(width, height, pixels)
            tryDecodeLuminance(reader, source)
        } catch (_: Throwable) {
            null
        } finally {
            reader.reset()
            if (scaled !== bitmap && !scaled.isRecycled) {
                scaled.recycle()
            }
        }
    }

    private fun tryDecodeLuminance(
        reader: MultiFormatReader,
        source: com.google.zxing.LuminanceSource
    ): String? {
        runCatching {
            return reader.decodeWithState(BinaryBitmap(HybridBinarizer(source))).text
        }
        reader.reset()
        runCatching {
            return reader.decodeWithState(BinaryBitmap(GlobalHistogramBinarizer(source))).text
        }
        reader.reset()
        if (source.isRotateSupported) {
            runCatching {
                return reader.decodeWithState(BinaryBitmap(HybridBinarizer(source.invert()))).text
            }
        }
        return null
    }

    private fun downscaleIfNeeded(bitmap: Bitmap, maxSide: Int): Bitmap {
        val maxDim = maxOf(bitmap.width, bitmap.height)
        if (maxDim <= maxSide) return bitmap
        val scale = maxSide.toFloat() / maxDim.toFloat()
        val targetW = (bitmap.width * scale).toInt().coerceAtLeast(1)
        val targetH = (bitmap.height * scale).toInt().coerceAtLeast(1)
        return Bitmap.createScaledBitmap(bitmap, targetW, targetH, true)
    }

    private fun parsePort(rawPort: String): Int? {
        if (rawPort.isEmpty() || !rawPort.all { it.isDigit() }) return null
        val port = rawPort.toIntOrNull() ?: return null
        return port.takeIf { it in 1..65535 }
    }

    private fun parseIpv4Octets(host: String): IntArray? {
        val parts = host.split('.')
        if (parts.size != 4) return null
        val result = IntArray(4)
        for (i in 0 until 4) {
            val p = parts[i]
            if (p.isEmpty() || p.length > 3 || !p.all { it.isDigit() }) return null
            val v = p.toIntOrNull() ?: return null
            if (v !in 0..255) return null
            result[i] = v
        }
        return result
    }

    private fun isValidIpv6Literal(host: String): Boolean {
        if (host.isEmpty() || !host.contains(':') || host.contains(":::")) return false
        for (ch in host) {
            val ok = ch in '0'..'9' || ch in 'a'..'f' || ch in 'A'..'F' || ch == ':' || ch == '.'
            if (!ok) return false
        }
        // Only called after strict literal character check, so InetAddress.getByName never performs DNS lookup
        return runCatching {
            InetAddress.getByName(host) is Inet6Address
        }.getOrDefault(false)
    }

    private fun classifyIpv6Kind(host: String): String =
        if (host.lowercase().startsWith("fd7a:115c:a1e0:")) "overlay" else "ipv6"

    private fun stripScopeId(ip: String): String {
        val idx = ip.indexOf('%')
        return if (idx > 0) ip.substring(0, idx) else ip
    }
}
