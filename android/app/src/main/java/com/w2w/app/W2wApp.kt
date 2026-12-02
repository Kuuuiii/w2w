package com.w2w.app

import android.app.Application
import com.w2w.app.host.HostSessionController
import com.w2w.app.host.ScreenCaptureService

class W2wApp : Application() {
    override fun onCreate() {
        super.onCreate()
        HostSessionController.attachContext(this)
        ScreenCaptureService.ensureNotificationChannel(this)
    }
}
