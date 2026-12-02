package com.w2w.app.protocol

import com.w2w.app.BuildConfig

/**
 * Rust core library (`libw2w_core.so`) JNI bridge.
 *
 * - Automatically loads `libw2w_core.so` when bundled for the target ABI.
 * - Gracefully falls back to pure Kotlin protocol implementation when running without native libs
 *   (e.g. JVM unit tests or pure Kotlin debug builds).
 */
object W2wNative {
    @Volatile
    var isNativeLoaded: Boolean = false
        private set

    @Volatile
    var loadError: String? = null
        private set

    init {
        try {
            System.loadLibrary("w2w_core")
            isNativeLoaded = true
        } catch (t: Throwable) {
            isNativeLoaded = false
            loadError = t.message ?: t::class.java.simpleName
        }
    }

    val backendLabel: String
        get() = if (isNativeLoaded) "Rust JNI (libw2w_core.so)" else "Kotlin Native-Fallback"

    fun coreVersion(): String {
        val fallback = "kotlin-${BuildConfig.VERSION_NAME}"
        if (!isNativeLoaded) return fallback
        return runCatching { nativeCoreVersion() }.getOrElse { fallback }
    }

    fun computeSasOrNull(nonceA: String, nonceB: String): String? {
        if (!isNativeLoaded) return null
        return runCatching { nativeComputeSas(nonceA, nonceB) }
            .getOrNull()
            ?.takeIf { it.length == 4 && it.all(Char::isDigit) }
    }

    fun encodeOfflineCodeOrNull(signalJson: String): String? {
        if (!isNativeLoaded) return null
        return runCatching { nativeEncodeOfflineCode(signalJson) }
            .getOrNull()
            ?.takeIf { it.startsWith(W2wProtocol.OFFLINE_CODE_PREFIX) }
    }

    fun decodeOfflineCodeOrNull(code: String): String? {
        if (!isNativeLoaded) return null
        return runCatching { nativeDecodeOfflineCode(code) }
            .getOrNull()
            ?.takeIf { it.startsWith("{") }
    }

    // Exact 4 @JvmStatic JNI methods matching crates/w2w-core/src/ffi.rs
    @JvmStatic
    private external fun nativeCoreVersion(): String

    @JvmStatic
    private external fun nativeComputeSas(nonceA: String, nonceB: String): String

    @JvmStatic
    private external fun nativeEncodeOfflineCode(signalJson: String): String

    @JvmStatic
    private external fun nativeDecodeOfflineCode(code: String): String
}
