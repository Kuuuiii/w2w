package com.w2w.app.log

import android.content.Context
import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.io.File
import java.io.FileOutputStream
import java.io.PrintWriter
import java.io.StringWriter
import java.nio.charset.StandardCharsets
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

enum class LogLevel(val shortName: String, val severity: Int) {
    INFO("INFO", 1),
    WARN("WARN", 2),
    ERROR("ERROR", 3)
}

data class LogEntry(
    val id: Long,
    val timestampMs: Long,
    val level: LogLevel,
    val tag: String,
    val message: String
) {
    fun formatTimestamp(): String =
        TIME_FORMATTER.format(Instant.ofEpochMilli(timestampMs).atZone(ZoneId.systemDefault()))

    fun formatShortTime(): String =
        SHORT_TIME_FORMATTER.format(Instant.ofEpochMilli(timestampMs).atZone(ZoneId.systemDefault()))

    fun formatLine(): String =
        "[${formatTimestamp()}] [${level.shortName}] [$tag] $message"

    companion object {
        private val TIME_FORMATTER: DateTimeFormatter =
            DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm:ss.SSS")
        private val SHORT_TIME_FORMATTER: DateTimeFormatter =
            DateTimeFormatter.ofPattern("HH:mm:ss.SSS")
    }
}

/**
 * Thread-safe in-memory ring buffer (1,500 entries) + rotating persistent file logger (`logs/w2w.log`).
 * Also registers a global uncaught exception hook to capture crash stack traces before delegating.
 */
object AppLogger {
    const val DEFAULT_MAX_ENTRIES: Int = 1500
    const val DEFAULT_MAX_FILE_BYTES: Long = 2L * 1024L * 1024L
    const val MAX_BACKUP_FILES: Int = 3

    private val lock = Any()
    private val nextId = AtomicLong(1L)
    private val uncaughtHookInstalled = AtomicBoolean(false)

    private var maxEntries: Int = DEFAULT_MAX_ENTRIES
    private var maxFileBytes: Long = DEFAULT_MAX_FILE_BYTES
    private var logFile: File? = null

    private val ringBuffer = ArrayDeque<LogEntry>(DEFAULT_MAX_ENTRIES)
    private val _entries = MutableStateFlow<List<LogEntry>>(emptyList())
    val entries: StateFlow<List<LogEntry>> = _entries.asStateFlow()

    fun init(context: Context) {
        val dir = File(context.applicationContext.filesDir, "logs")
        synchronized(lock) {
            runCatching { dir.mkdirs() }
            logFile = File(dir, "w2w.log")
            maxEntries = DEFAULT_MAX_ENTRIES
            maxFileBytes = DEFAULT_MAX_FILE_BYTES
        }
        installUncaughtExceptionHook()
        i("AppLogger", "Initialized persistent logger at ${logFilePath()}")
    }

    internal fun initForTest(
        file: File? = null,
        maxEntriesLimit: Int = DEFAULT_MAX_ENTRIES,
        maxFileSizeBytes: Long = DEFAULT_MAX_FILE_BYTES
    ) {
        synchronized(lock) {
            ringBuffer.clear()
            _entries.value = emptyList()
            maxEntries = maxEntriesLimit.coerceAtLeast(1)
            maxFileBytes = maxFileSizeBytes.coerceAtLeast(64L)
            logFile = file
            file?.parentFile?.mkdirs()
        }
    }

    private fun installUncaughtExceptionHook() {
        if (!uncaughtHookInstalled.compareAndSet(false, true)) return
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, throwable ->
            runCatching {
                e("UncaughtException", "Fatal crash on thread '${thread.name}'", throwable)
            }
            previous?.uncaughtException(thread, throwable)
        }
    }

    fun i(tag: String, msg: String) {
        record(LogLevel.INFO, tag, msg, null)
    }

    fun w(tag: String, msg: String) {
        record(LogLevel.WARN, tag, msg, null)
    }

    fun e(tag: String, msg: String, throwable: Throwable? = null) {
        record(LogLevel.ERROR, tag, msg, throwable)
    }

    private fun record(level: LogLevel, tag: String, msg: String, throwable: Throwable?) {
        val fullMsg = if (throwable != null) {
            val sw = StringWriter()
            throwable.printStackTrace(PrintWriter(sw))
            "$msg\n${sw.toString().trimEnd()}"
        } else {
            msg
        }

        // Forward to Android logcat safely (no-op in pure JVM unit tests)
        runCatching {
            when (level) {
                LogLevel.INFO -> Log.i("w2w/$tag", msg)
                LogLevel.WARN -> Log.w("w2w/$tag", msg)
                LogLevel.ERROR -> if (throwable != null) {
                    Log.e("w2w/$tag", msg, throwable)
                } else {
                    Log.e("w2w/$tag", msg)
                }
            }
        }

        val entry = LogEntry(
            id = nextId.getAndIncrement(),
            timestampMs = System.currentTimeMillis(),
            level = level,
            tag = tag,
            message = fullMsg
        )

        val snapshot: List<LogEntry>
        synchronized(lock) {
            while (ringBuffer.size >= maxEntries) {
                ringBuffer.removeFirst()
            }
            ringBuffer.addLast(entry)
            snapshot = ringBuffer.toList()
            appendToFileLocked(entry.formatLine())
        }
        _entries.value = snapshot
    }

    private fun appendToFileLocked(line: String) {
        val file = logFile ?: return
        runCatching {
            file.parentFile?.let { if (!it.exists()) it.mkdirs() }
            val bytes = (line + "\n").toByteArray(StandardCharsets.UTF_8)
            if (file.exists() && file.length() + bytes.size > maxFileBytes) {
                rotateFilesLocked(file)
            }
            FileOutputStream(file, true).use { fos ->
                fos.write(bytes)
                fos.flush()
            }
        }
    }

    private fun rotateFilesLocked(baseFile: File) {
        val oldest = File(baseFile.parentFile, "${baseFile.name}.$MAX_BACKUP_FILES")
        if (oldest.exists()) {
            oldest.delete()
        }
        for (idx in (MAX_BACKUP_FILES - 1) downTo 1) {
            val src = File(baseFile.parentFile, "${baseFile.name}.$idx")
            val dst = File(baseFile.parentFile, "${baseFile.name}.${idx + 1}")
            if (src.exists()) {
                if (dst.exists()) dst.delete()
                src.renameTo(dst)
            }
        }
        val firstBackup = File(baseFile.parentFile, "${baseFile.name}.1")
        if (firstBackup.exists()) firstBackup.delete()
        if (baseFile.exists()) {
            baseFile.renameTo(firstBackup)
        }
    }

    fun clear() {
        synchronized(lock) {
            ringBuffer.clear()
            logFile?.let { base ->
                runCatching {
                    if (base.exists()) FileOutputStream(base, false).close()
                    for (idx in 1..MAX_BACKUP_FILES) {
                        val backup = File(base.parentFile, "${base.name}.$idx")
                        if (backup.exists()) backup.delete()
                    }
                }
            }
        }
        _entries.value = emptyList()
    }

    fun filterEntries(
        source: List<LogEntry>,
        minLevel: LogLevel? = null,
        query: String? = null
    ): List<LogEntry> {
        val q = query?.trim()?.takeIf { it.isNotEmpty() }
        return source.filter { entry ->
            val levelOk = minLevel == null || entry.level.severity >= minLevel.severity
            val queryOk = q == null ||
                entry.tag.contains(q, ignoreCase = true) ||
                entry.message.contains(q, ignoreCase = true) ||
                entry.level.shortName.contains(q, ignoreCase = true)
            levelOk && queryOk
        }
    }

    fun exportText(minLevel: LogLevel? = null, query: String? = null): String {
        val current = synchronized(lock) { ringBuffer.toList() }
        return filterEntries(current, minLevel, query)
            .joinToString("\n") { it.formatLine() }
    }

    fun logFilePath(): String = synchronized(lock) { logFile?.absolutePath.orEmpty() }
}
