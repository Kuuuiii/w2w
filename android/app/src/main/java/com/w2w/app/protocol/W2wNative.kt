package com.w2w.app.protocol

/**
 * Rust 核心库 (libw2w_core.so) JNI 桥接层。
 *
 * 设计原则：
 * - 若 APK 已打包对应 ABI 的 libw2w_core.so，则自动加载并优先调用 Rust Core；
 * - 若当前运行环境未包含 .so（例如纯 Kotlin 调试包或 JVM 单元测试），则优雅降级到纯 Kotlin 协议实现，绝不崩溃。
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
        if (!isNativeLoaded) return "kotlin-1.0.0"
        return runCatching { nativeCoreVersion() }.getOrElse { "kotlin-1.0.0" }
    }

    fun deriveSas4OrNull(seed: String): String? {
        if (!isNativeLoaded) return null
        return runCatching { nativeDeriveSas4(seed) }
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

    // 预留标准 JNI 导出签名，与 crates/w2w-core jni 模块严格对应
    private external fun nativeCoreVersion(): String
    private external fun nativeDeriveSas4(seed: String): String
    private external fun nativeEncodeOfflineCode(signalJson: String): String
    private external fun nativeDecodeOfflineCode(code: String): String
}
