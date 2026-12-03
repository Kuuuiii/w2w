package com.w2w.app.host

import android.Manifest
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.hardware.display.DisplayManager
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Process
import android.view.Display
import androidx.core.content.ContextCompat
import com.w2w.app.R
import com.w2w.app.i18n.LocaleHelper
import com.w2w.app.log.AppLogger
import com.w2w.app.media.DisplayCapabilitiesProvider
import com.w2w.app.media.HostAudioCapture
import com.w2w.app.protocol.VideoCodec
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel

/**
 * Android Host screen + internal playback audio capture foreground service.
 *
 * - Strictly bound to `foregroundServiceType="mediaProjection|microphone"` (dynamically
 *   supplying `FOREGROUND_SERVICE_TYPE_MICROPHONE` on API 30+ ONLY when `RECORD_AUDIO` is
 *   granted so Android 14/15/16 never throws `SecurityException` when audio is denied, while
 *   preventing OS background audio zero-silencing when audio is granted).
 * - Delegates hardware H.264/HEVC encoding to [HostVideoEncoder] and Android 10+ internal
 *   playback audio capture to [HostAudioCapture].
 */
class ScreenCaptureService : Service() {

    private val senderScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val videoEncoder = HostVideoEncoder(
        senderScope = senderScope,
        onPublishFrame = { frame -> HostSessionController.publishEncodedFrame(frame) },
        onDisplayInfoChanged = { w, h, rot -> HostSessionController.sendDisplayInfo(w, h, rot) }
    )
    private val audioCapture = HostAudioCapture()

    private val fgsLock = Any()

    @Volatile
    private var isInForeground: Boolean = false

    @Volatile
    private var activeFgsTypes: Int = 0

    @Volatile
    private var activePeerName: String = ""

    @Volatile
    private var activeSasCode: String = "----"

    private var mediaProjection: MediaProjection? = null
    private var controlThread: HandlerThread? = null
    private var controlHandler: Handler? = null
    private var displayListener: DisplayManager.DisplayListener? = null
    private var pendingReconfigureRunnable: Runnable? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        activeInstance = this
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                AppLogger.i("ScreenCapture", "Stop requested from notification action")
                stopCaptureInternal()
                HostSessionController.stopAllSharingAndListening(
                    LocaleHelper.getString(this, R.string.host_status_stopped_notif)
                )
                stopSelf()
                return START_NOT_STICKY
            }

            ACTION_REQUEST_KEYFRAME -> {
                videoEncoder.requestKeyFrame()
                return START_STICKY
            }

            ACTION_REFRESH_FGS_TYPES -> {
                refreshForegroundServiceTypesInternal()
                return START_STICKY
            }

            ACTION_START -> {
                val peerName = intent.getStringExtra(EXTRA_PEER_NAME)
                    ?: LocaleHelper.getString(this, R.string.host_remote_controller_fallback)
                val sasCode = intent.getStringExtra(EXTRA_SAS_CODE) ?: "----"
                val resultCode = intent.getIntExtra(EXTRA_RESULT_CODE, -1)
                val projectionData: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(EXTRA_PROJECTION_DATA, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(EXTRA_PROJECTION_DATA)
                }

                startForegroundWithCompliance(peerName, sasCode)

                if (projectionData == null) {
                    stopSelf()
                    return START_NOT_STICKY
                }
                startCapturePipeline(resultCode, projectionData)
                return START_STICKY
            }
        }
        return START_NOT_STICKY
    }

    private fun hasRecordAudioPermission(): Boolean =
        ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED

    private fun resolveForegroundServiceTypes(): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return 0
        var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && hasRecordAudioPermission()) {
            types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        }
        return types
    }

    private fun startForegroundWithCompliance(peerName: String, sasCode: String) {
        synchronized(fgsLock) {
            activePeerName = peerName
            activeSasCode = sasCode
            val notification = HostNotificationHelper.buildSharingNotification(
                context = this,
                peerName = peerName,
                sasCode = sasCode,
                stopAction = ACTION_STOP
            )
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val fgsTypes = resolveForegroundServiceTypes()
                try {
                    startForeground(
                        HostNotificationHelper.NOTIFICATION_ID,
                        notification,
                        fgsTypes
                    )
                    activeFgsTypes = fgsTypes
                    isInForeground = true
                    AppLogger.i(
                        "ScreenCapture",
                        "Foreground service started/updated (types=0x${fgsTypes.toString(16)}, recordAudio=${hasRecordAudioPermission()})"
                    )
                } catch (se: SecurityException) {
                    if (fgsTypes != ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION) {
                        AppLogger.w(
                            "ScreenCapture",
                            "startForeground(MEDIA_PROJECTION|MICROPHONE) rejected (${se.message}); falling back to MEDIA_PROJECTION only"
                        )
                        startForeground(
                            HostNotificationHelper.NOTIFICATION_ID,
                            notification,
                            ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                        )
                        activeFgsTypes = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                        isInForeground = true
                    } else {
                        throw se
                    }
                }
            } else {
                startForeground(HostNotificationHelper.NOTIFICATION_ID, notification)
                isInForeground = true
            }
        }
    }

    fun refreshForegroundServiceTypesInternal() {
        synchronized(fgsLock) {
            if (!isInForeground || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
            val desiredTypes = resolveForegroundServiceTypes()
            if (desiredTypes == activeFgsTypes) return
            val peer = activePeerName.ifBlank {
                LocaleHelper.getString(this, R.string.host_remote_controller_fallback)
            }
            startForegroundWithCompliance(peer, activeSasCode)
        }
    }

    private fun startCapturePipeline(resultCode: Int, projectionData: Intent) {
        stopCaptureInternal()

        val ctrlThread = HandlerThread("w2w-capture-ctrl", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
        val ctrlHandler = Handler(ctrlThread.looper)
        controlThread = ctrlThread
        controlHandler = ctrlHandler

        val pm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = pm.getMediaProjection(resultCode, projectionData) ?: run {
            AppLogger.e("ScreenCapture", "getMediaProjection returned null (resultCode=$resultCode)")
            stopCaptureInternal()
            stopSelf()
            return
        }
        mediaProjection = projection

        projection.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                AppLogger.w("ScreenCapture", "MediaProjection stopped by system")
                stopCaptureInternal()
                HostSessionController.stopAllSharingAndListening(
                    LocaleHelper.getString(this@ScreenCaptureService, R.string.host_status_stopped_system)
                )
                stopSelf()
            }

            override fun onCapturedContentResize(width: Int, height: Int) {
                if (!videoEncoder.isRunning) return
                if (width > 0 && height > 0) {
                    scheduleDebouncedReconfigure(overrideRawW = width, overrideRawH = height, force = false)
                }
            }
        }, ctrlHandler)

        val spec = queryLiveDisplaySpec()
        val started = videoEncoder.start(
            projection = projection,
            spec = spec,
            preferredCodec = effectivePreferredCodec(),
            requestedBitrateBps = desiredBitrateBps,
            gamingMode = gamingModeEnabled,
            peerMaxLongEdge = peerMaxLongEdge(),
            callbackHandler = ctrlHandler
        )
        if (!started) {
            stopCaptureInternal()
            stopSelf()
            return
        }

        registerDisplayListener(ctrlHandler)
        syncAudioCaptureState()
    }

    private fun syncAudioCaptureState() {
        val projection = mediaProjection ?: run {
            HostSessionController.onAudioCaptureRunningChanged(false)
            return
        }
        if (!videoEncoder.isRunning) {
            HostSessionController.onAudioCaptureRunningChanged(false)
            return
        }
        val targetDurationUs = HostAudioCapture.normalizeFrameDurationUs(desiredAudioFrameDurationUs)
        if (audioCaptureEnabled && HostSessionController.isAudioNegotiated()) {
            val needRestart = audioCapture.isCapturing && audioCapture.activeFrameDurationUs != targetDurationUs
            if (needRestart) {
                audioCapture.stop()
            }
            if (!audioCapture.isCapturing) {
                // Ensure FGS includes MICROPHONE on API 30+ before AudioRecord.startRecording()
                // so Android 14/15/16 does not silently zero-out background playback audio.
                refreshForegroundServiceTypesInternal()
                val started = audioCapture.start(
                    context = this,
                    mediaProjection = projection,
                    frameDurationUs = targetDurationUs,
                    onCaptureStopped = {
                        HostSessionController.onAudioCaptureRunningChanged(false)
                    },
                    onAudioFrame = { audioFrame ->
                        HostSessionController.publishAudioFrame(audioFrame)
                    }
                )
                HostSessionController.onAudioCaptureRunningChanged(started && audioCapture.isCapturing)
            } else {
                HostSessionController.onAudioCaptureRunningChanged(true)
            }
        } else {
            if (audioCapture.isCapturing) {
                audioCapture.stop()
            }
            HostSessionController.onAudioCaptureRunningChanged(false)
        }
    }

    private fun registerDisplayListener(handler: Handler) {
        val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager ?: return
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) = Unit
            override fun onDisplayRemoved(displayId: Int) = Unit
            override fun onDisplayChanged(displayId: Int) {
                if (displayId != Display.DEFAULT_DISPLAY || !videoEncoder.isRunning) return
                scheduleDebouncedReconfigure(overrideRawW = null, overrideRawH = null, force = false)
            }
        }
        displayListener = listener
        dm.registerDisplayListener(listener, handler)
    }

    private fun scheduleDebouncedReconfigure(
        overrideRawW: Int?,
        overrideRawH: Int?,
        force: Boolean
    ) {
        val handler = controlHandler ?: return
        pendingReconfigureRunnable?.let { handler.removeCallbacks(it) }
        val task = Runnable {
            if (!videoEncoder.isRunning) return@Runnable
            videoEncoder.reconfigureIfChanged(
                spec = queryLiveDisplaySpec(),
                overrideRawW = overrideRawW,
                overrideRawH = overrideRawH,
                preferredCodec = effectivePreferredCodec(),
                requestedBitrateBps = desiredBitrateBps,
                gamingMode = gamingModeEnabled,
                peerMaxLongEdge = peerMaxLongEdge(),
                force = force
            )
        }
        pendingReconfigureRunnable = task
        handler.postDelayed(task, if (force) 20L else RESIZE_DEBOUNCE_MS)
    }

    private fun queryLiveDisplaySpec(): DisplaySpec {
        val phys = DisplayCapabilitiesProvider.queryPhysicalMetrics(this)
        var targetFps = phys.maxRefreshHz
        val peerCap = peerMaxRefreshHz
        if (peerCap > 0) targetFps = minOf(targetFps, peerCap)
        val explicitFps = desiredTargetFps
        if (explicitFps > 0) targetFps = minOf(targetFps, explicitFps)
        targetFps = targetFps.coerceIn(30, 240)

        return DisplaySpec(
            rawWidth = phys.rawWidth,
            rawHeight = phys.rawHeight,
            dpi = phys.dpi,
            rotationDeg = phys.rotationDeg,
            localMaxFps = phys.maxRefreshHz,
            targetFps = targetFps
        )
    }

    fun applyConfigUpdate() {
        if (!videoEncoder.isRunning) return
        val spec = queryLiveDisplaySpec()
        val targetCodec = HostEncoderFactory.resolveEffectiveCodec(effectivePreferredCodec())
        if (videoEncoder.needsReconfigure(targetCodec, spec.targetFps, gamingModeEnabled, peerMaxLongEdge())) {
            scheduleDebouncedReconfigure(overrideRawW = null, overrideRawH = null, force = true)
        } else if (desiredBitrateBps > 0) {
            videoEncoder.setDynamicBitrateBps(desiredBitrateBps)
        }
    }

    fun applyAudioToggle() {
        controlHandler?.post { syncAudioCaptureState() } ?: syncAudioCaptureState()
    }

    private fun stopCaptureInternal() {
        val wasRunning = videoEncoder.isRunning
        if (wasRunning) {
            AppLogger.i("ScreenCapture", "Stopping capture pipeline")
        }

        displayListener?.let { listener ->
            runCatching {
                val dm = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
                dm?.unregisterDisplayListener(listener)
            }
        }
        displayListener = null

        pendingReconfigureRunnable?.let { controlHandler?.removeCallbacks(it) }
        pendingReconfigureRunnable = null

        audioCapture.stop()
        HostSessionController.onAudioCaptureRunningChanged(false)
        videoEncoder.stop()

        runCatching { mediaProjection?.stop() }
        mediaProjection = null

        controlThread?.quitSafely()
        controlThread = null
        controlHandler = null
    }

    override fun onDestroy() {
        stopCaptureInternal()
        synchronized(fgsLock) {
            isInForeground = false
            activeFgsTypes = 0
        }
        senderScope.cancel()
        if (activeInstance === this) {
            activeInstance = null
        }
        super.onDestroy()
    }

    companion object {
        private const val RESIZE_DEBOUNCE_MS = 120L

        private const val ACTION_START = "com.w2w.app.action.START_CAPTURE"
        private const val ACTION_STOP = "com.w2w.app.action.STOP_CAPTURE"
        private const val ACTION_REQUEST_KEYFRAME = "com.w2w.app.action.REQUEST_KEYFRAME"
        private const val ACTION_REFRESH_FGS_TYPES = "com.w2w.app.action.REFRESH_FGS_TYPES"

        private const val EXTRA_RESULT_CODE = "extra_result_code"
        private const val EXTRA_PROJECTION_DATA = "extra_projection_data"
        private const val EXTRA_PEER_NAME = "extra_peer_name"
        private const val EXTRA_SAS_CODE = "extra_sas_code"

        @Volatile
        private var activeInstance: ScreenCaptureService? = null

        @Volatile
        private var gamingModeEnabled: Boolean = false

        @Volatile
        private var desiredCodec: VideoCodec = VideoCodec.H264

        @Volatile
        private var desiredTargetFps: Int = 0

        @Volatile
        private var desiredBitrateBps: Int = 0

        @Volatile
        private var peerMaxRefreshHz: Int = 0

        @Volatile
        private var peerMaxWidth: Int = 0

        @Volatile
        private var peerMaxHeight: Int = 0

        @Volatile
        private var peerSupportsHevc: Boolean = true

        @Volatile
        private var audioCaptureEnabled: Boolean = true

        @Volatile
        private var desiredAudioFrameDurationUs: Int = HostAudioCapture.DEFAULT_FRAME_DURATION_US

        private fun peerMaxLongEdge(): Int = maxOf(peerMaxWidth, peerMaxHeight)

        private fun effectivePreferredCodec(): VideoCodec =
            if (desiredCodec == VideoCodec.HEVC && !peerSupportsHevc) VideoCodec.H264 else desiredCodec

        fun resetSessionTuning() {
            gamingModeEnabled = false
            desiredCodec = VideoCodec.H264
            desiredTargetFps = 0
            desiredBitrateBps = 0
            peerMaxRefreshHz = 0
            peerMaxWidth = 0
            peerMaxHeight = 0
            peerSupportsHevc = true
            desiredAudioFrameDurationUs = HostAudioCapture.DEFAULT_FRAME_DURATION_US
        }

        fun setAudioCaptureEnabled(enabled: Boolean) {
            audioCaptureEnabled = enabled
            activeInstance?.applyAudioToggle()
        }

        fun setAudioFrameDurationUs(durationUs: Int) {
            desiredAudioFrameDurationUs = HostAudioCapture.normalizeFrameDurationUs(durationUs)
            activeInstance?.applyAudioToggle()
        }

        fun applyAudioToggleNow() {
            activeInstance?.applyAudioToggle()
        }

        /**
         * Upgrades the running foreground service to include `FOREGROUND_SERVICE_TYPE_MICROPHONE`
         * when `RECORD_AUDIO` is granted mid-session (must be called before [HostAudioCapture.start]).
         */
        fun refreshForegroundServiceTypes() {
            activeInstance?.refreshForegroundServiceTypesInternal()
        }

        fun updatePeerMaxRefreshHz(maxHz: Int) {
            if (maxHz in 30..360) {
                peerMaxRefreshHz = maxHz
                activeInstance?.applyConfigUpdate()
            }
        }

        fun updatePeerDisplayCapabilities(
            maxWidth: Int,
            maxHeight: Int,
            maxRefreshHz: Int,
            supportsHevc: Boolean
        ) {
            if (maxWidth > 0 && maxHeight > 0) {
                peerMaxWidth = maxWidth
                peerMaxHeight = maxHeight
            }
            if (maxRefreshHz in 30..360) {
                peerMaxRefreshHz = maxRefreshHz
            }
            peerSupportsHevc = supportsHevc
            if (!supportsHevc && desiredCodec == VideoCodec.HEVC) {
                desiredCodec = VideoCodec.H264
            }
            activeInstance?.applyConfigUpdate()
        }

        fun updateGamingConfig(
            enabled: Boolean,
            targetFps: Int,
            targetBitrateKbps: Int,
            preferredCodec: VideoCodec
        ) {
            gamingModeEnabled = enabled
            desiredTargetFps = targetFps.coerceIn(0, 240)
            desiredBitrateBps = if (targetBitrateKbps > 0) {
                (targetBitrateKbps.toLong() * 1000L).coerceIn(
                    HostEncoderFactory.MIN_BITRATE_BPS.toLong(),
                    HostEncoderFactory.MAX_BITRATE_BPS.toLong()
                ).toInt()
            } else {
                0
            }
            desiredCodec = preferredCodec
            activeInstance?.applyConfigUpdate()
        }

        fun updateLiveBitrateBps(bitrateBps: Int) {
            desiredBitrateBps = bitrateBps.coerceIn(
                HostEncoderFactory.MIN_BITRATE_BPS,
                HostEncoderFactory.MAX_BITRATE_BPS
            )
            activeInstance?.videoEncoder?.setDynamicBitrateBps(desiredBitrateBps)
        }

        fun requestKeyFrameNow(context: Context?) {
            val inst = activeInstance
            if (inst != null) {
                inst.videoEncoder.requestKeyFrame()
                return
            }
            if (context != null) {
                runCatching {
                    val intent = Intent(context, ScreenCaptureService::class.java).apply {
                        action = ACTION_REQUEST_KEYFRAME
                    }
                    context.startService(intent)
                }
            }
        }

        fun ensureNotificationChannel(context: Context) {
            HostNotificationHelper.ensureChannel(context)
        }

        fun startSharing(
            context: Context,
            resultCode: Int,
            projectionData: Intent,
            peerName: String,
            sasCode: String
        ) {
            val intent = Intent(context, ScreenCaptureService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_RESULT_CODE, resultCode)
                putExtra(EXTRA_PROJECTION_DATA, projectionData)
                putExtra(EXTRA_PEER_NAME, peerName)
                putExtra(EXTRA_SAS_CODE, sasCode)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stopSharing(context: Context) {
            resetSessionTuning()
            runCatching {
                context.stopService(Intent(context, ScreenCaptureService::class.java))
            }
        }
    }
}
