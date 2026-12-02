package com.w2w.app

import android.app.Application
import com.w2w.app.host.HostSessionController
import com.w2w.app.host.ScreenCaptureService
import com.w2w.app.log.AppLogger

class W2wApp : Application() {
    override fun onCreate() {
        super.onCreate()
        AppLogger.init(this)
        AppLogger.i("W2wApp", "Application started (version=${BuildConfig.VERSION_NAME}, code=${BuildConfig.VERSION_CODE})")
        HostSessionController.attachContext(this)
        ScreenCaptureService.ensureNotificationChannel(this)
    }
}
