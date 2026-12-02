# Preserve JNI entry points for optional libw2w_core.so bridge
-keep class com.w2w.app.protocol.W2wNative { *; }
-keepclasseswithmembernames class * {
    native <methods>;
}

# Preserve protocol model classes for debugging and reflection safety
-keep class com.w2w.app.protocol.** { *; }
-keep class com.w2w.app.host.RemoteInputAccessibilityService { *; }
-keep class com.w2w.app.host.ScreenCaptureService { *; }

# CameraX reflection & provider classes
-keepattributes Signature, InnerClasses, EnclosingMethod
-keep class * implements androidx.camera.core.CameraXConfig$Provider { <init>(); *; }
-keep class androidx.camera.** { *; }
-keep interface androidx.camera.** { *; }

# ZXing QR encoder / decoder
-keep class com.google.zxing.** { *; }
