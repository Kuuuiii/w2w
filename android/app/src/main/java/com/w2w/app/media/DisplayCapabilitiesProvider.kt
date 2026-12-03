package com.w2w.app.media

import android.app.Activity
import android.content.Context
import android.hardware.display.DisplayManager
import android.os.Build
import android.util.DisplayMetrics
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import com.w2w.app.protocol.ControlMessage
import kotlin.math.roundToInt

data class PhysicalDisplayMetrics(
    val rawWidth: Int,
    val rawHeight: Int,
    val dpi: Int,
    val rotationDeg: Int,
    val maxRefreshHz: Int
)

/**
 * Single source of truth for physical display bounds, rotation, max refresh rate,
 * and HDR10 / HEVC display capabilities across Host, Accessibility, and Viewer layers.
 */
object DisplayCapabilitiesProvider {

    fun queryPhysicalMetrics(context: Context): PhysicalDisplayMetrics {
        val dm = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
        val wm = context.getSystemService(Context.WINDOW_SERVICE) as WindowManager

        var rawW: Int
        var rawH: Int
        var dpi: Int
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = wm.maximumWindowMetrics.bounds
            rawW = bounds.width()
            rawH = bounds.height()
            dpi = context.resources.configuration.densityDpi
        } else {
            val metrics = DisplayMetrics()
            if (display != null) {
                @Suppress("DEPRECATION")
                display.getRealMetrics(metrics)
            } else {
                @Suppress("DEPRECATION")
                wm.defaultDisplay?.getRealMetrics(metrics)
            }
            rawW = metrics.widthPixels
            rawH = metrics.heightPixels
            dpi = metrics.densityDpi
        }

        if (rawW <= 0) rawW = 1080
        if (rawH <= 0) rawH = 1920
        if (dpi <= 0) dpi = 320

        val rotDeg = when (display?.rotation ?: Surface.ROTATION_0) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }

        return PhysicalDisplayMetrics(
            rawWidth = rawW,
            rawHeight = rawH,
            dpi = dpi,
            rotationDeg = rotDeg,
            maxRefreshHz = queryDisplayMaxRefreshHz(display)
        )
    }

    fun queryPhysicalBounds(context: Context): Pair<Int, Int> {
        val metrics = queryPhysicalMetrics(context)
        return metrics.rawWidth to metrics.rawHeight
    }

    fun queryDisplayMaxRefreshHz(display: Display?): Int {
        if (display == null) return 60
        val currentMode = display.mode
        val supported = runCatching { display.supportedModes }.getOrNull().orEmpty()
        val sameResModes = supported.filter {
            it.physicalWidth == currentMode.physicalWidth && it.physicalHeight == currentMode.physicalHeight
        }
        val bestHz = sameResModes.maxOfOrNull { it.refreshRate }
            ?: supported.maxOfOrNull { it.refreshRate }
            ?: currentMode.refreshRate
        return bestHz.roundToInt().coerceIn(60, 240)
    }

    fun findPreferredMaxRefreshMode(activity: Activity): Pair<Int, Float> {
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

    fun queryLocalDisplayCapabilities(context: Context): ControlMessage.DisplayCapabilities {
        val dm = context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        val display = dm?.getDisplay(Display.DEFAULT_DISPLAY)
        val mode = display?.mode
        val maxW = mode?.physicalWidth?.takeIf { it > 0 } ?: 1080
        val maxH = mode?.physicalHeight?.takeIf { it > 0 } ?: 1920
        val maxHz = queryDisplayMaxRefreshHz(display)
        val hevcDec = HardwareCodecCatalog.isHardwareHevcDecodeSupported()
        val hevcEnc = HardwareCodecCatalog.isHardwareHevcEncodeSupported()
        val supportsHevc = hevcDec || hevcEnc
        val encCodecs = com.w2w.app.protocol.W2wProtocol.CODEC_BIT_H264 or
            (if (hevcEnc) com.w2w.app.protocol.W2wProtocol.CODEC_BIT_HEVC else 0)
        val decCodecs = com.w2w.app.protocol.W2wProtocol.CODEC_BIT_H264 or
            (if (hevcDec) com.w2w.app.protocol.W2wProtocol.CODEC_BIT_HEVC else 0)
        val supportsHdr10 = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE && display != null) {
            runCatching {
                val hdrTypes = display.mode.supportedHdrTypes
                hdrTypes.contains(Display.HdrCapabilities.HDR_TYPE_HDR10)
            }.getOrDefault(false)
        } else if (display != null) {
            runCatching {
                @Suppress("DEPRECATION")
                val hdrTypes = display.hdrCapabilities?.supportedHdrTypes
                hdrTypes != null && hdrTypes.contains(Display.HdrCapabilities.HDR_TYPE_HDR10)
            }.getOrDefault(false)
        } else {
            false
        }
        return ControlMessage.DisplayCapabilities(
            maxWidth = maxW,
            maxHeight = maxH,
            maxRefreshHz = maxHz,
            supportsHevc = supportsHevc,
            supportsHdr10 = supportsHdr10,
            encCodecs = encCodecs,
            decCodecs = decCodecs,
            hdr10Display = supportsHdr10,
            supportsGdrEnc = false,
            supportsGdrDec = false,
            gamepadBackend = "android_input"
        )
    }
}
