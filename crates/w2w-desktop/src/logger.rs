//! Thread-safe global ring-buffer logger with automatic rotating file persistence.
//!
//! Log files are stored in the OS standard user log directory (never inside the repository):
//! - Windows: `%LOCALAPPDATA%\w2w\logs\w2w.log` (fallback `%TEMP%\w2w\logs\w2w.log`)
//! - macOS: `$HOME/Library/Logs/w2w/w2w.log`
//! - Linux: `$XDG_STATE_HOME/w2w/logs/w2w.log` or `$HOME/.local/state/w2w/logs/w2w.log`

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of log entries retained in memory.
pub const MAX_MEMORY_ENTRIES: usize = 2_000;

/// Rotate the active log file once it exceeds 2 MiB.
pub const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum number of rotated archive files (`.1` .. `.4`).
pub const MAX_LOG_ARCHIVES: usize = 4;

/// Active log filename inside [`log_directory`].
pub const LOG_FILE_NAME: &str = "w2w.log";

/// Severity level for a diagnostic log entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
        }
    }
}

/// Single structured log record retained in the in-memory ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp: String,
    pub level: LogLevel,
    pub tag: String,
    pub message: String,
}

impl LogEntry {
    /// Format as a single human-readable diagnostic log line.
    pub fn format_line(&self) -> String {
        format!(
            "[{}] [{}] [{}] {}",
            self.timestamp,
            self.level.as_str(),
            self.tag,
            self.message
        )
    }

    /// Check whether this entry matches an optional level filter and case-insensitive search query.
    pub fn matches(&self, filter_level: Option<LogLevel>, query_lower: &str) -> bool {
        if let Some(level) = filter_level {
            if self.level != level {
                return false;
            }
        }
        if query_lower.is_empty() {
            return true;
        }
        self.tag.to_ascii_lowercase().contains(query_lower)
            || self.message.to_ascii_lowercase().contains(query_lower)
            || self.timestamp.to_ascii_lowercase().contains(query_lower)
            || self
                .level
                .as_str()
                .to_ascii_lowercase()
                .contains(query_lower)
    }
}

/// Internal ring-buffer + rotating-file logger state (also directly unit-testable).
struct RingLogger {
    entries: VecDeque<LogEntry>,
    next_seq: u64,
    max_entries: usize,
    log_dir: Option<PathBuf>,
    file: Option<File>,
    current_file_bytes: u64,
    max_file_bytes: u64,
    file_initialized: bool,
}

impl RingLogger {
    fn new(max_entries: usize, log_dir: Option<PathBuf>, max_file_bytes: u64) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_entries.min(256)),
            next_seq: 1,
            max_entries: max_entries.max(1),
            log_dir,
            file: None,
            current_file_bytes: 0,
            max_file_bytes: max_file_bytes.max(1024),
            file_initialized: false,
        }
    }

    fn ensure_file_open(&mut self) {
        if self.file_initialized {
            return;
        }
        self.file_initialized = true;
        let Some(dir) = self.log_dir.clone() else {
            return;
        };
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join(LOG_FILE_NAME);
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
            self.current_file_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
            self.file = Some(file);
        }
    }

    fn rotate_if_needed(&mut self, incoming_bytes: u64) {
        if self.current_file_bytes.saturating_add(incoming_bytes) <= self.max_file_bytes {
            return;
        }
        let Some(dir) = self.log_dir.clone() else {
            return;
        };
        // Drop current handle before renaming files (required on Windows).
        self.file = None;

        rotate_log_files(&dir, LOG_FILE_NAME, MAX_LOG_ARCHIVES);

        let active_path = dir.join(LOG_FILE_NAME);
        if let Ok(file) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&active_path)
        {
            self.current_file_bytes = 0;
            self.file = Some(file);
        }
    }

    fn push(&mut self, level: LogLevel, tag: &str, message: &str) {
        let entry = LogEntry {
            seq: self.next_seq,
            timestamp: format_utc_hms_millis(SystemTime::now()),
            level,
            tag: tag.to_string(),
            message: message.to_string(),
        };
        self.next_seq = self.next_seq.wrapping_add(1);

        if self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        let line = entry.format_line();
        self.entries.push_back(entry);

        self.ensure_file_open();
        let line_with_nl = format!("{line}\n");
        let bytes = line_with_nl.as_bytes();
        self.rotate_if_needed(bytes.len() as u64);
        if let Some(file) = self.file.as_mut() {
            if file.write_all(bytes).is_ok() {
                let _ = file.flush();
                self.current_file_bytes =
                    self.current_file_bytes.saturating_add(bytes.len() as u64);
            }
        }
    }

    fn snapshot(&self) -> Vec<LogEntry> {
        self.entries.iter().cloned().collect()
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    fn export_text(&self, filter_level: Option<LogLevel>, query: &str) -> String {
        let query_lower = query.trim().to_ascii_lowercase();
        let mut out = String::new();
        for entry in &self.entries {
            if entry.matches(filter_level, &query_lower) {
                out.push_str(&entry.format_line());
                out.push('\n');
            }
        }
        out
    }
}

static GLOBAL_LOGGER: OnceLock<Mutex<RingLogger>> = OnceLock::new();

fn global_logger() -> &'static Mutex<RingLogger> {
    GLOBAL_LOGGER.get_or_init(|| {
        Mutex::new(RingLogger::new(
            MAX_MEMORY_ENTRIES,
            log_directory(),
            MAX_LOG_FILE_BYTES,
        ))
    })
}

/// Initialize the global logger and ensure the persistent rotating log file is ready.
pub fn init_logger() {
    if let Ok(mut guard) = global_logger().lock() {
        guard.ensure_file_open();
    }
}

/// Record an `INFO` diagnostic entry.
pub fn log_info(tag: &str, msg: impl AsRef<str>) {
    if let Ok(mut guard) = global_logger().lock() {
        guard.push(LogLevel::Info, tag, msg.as_ref());
    }
}

/// Record a `WARN` diagnostic entry.
pub fn log_warn(tag: &str, msg: impl AsRef<str>) {
    if let Ok(mut guard) = global_logger().lock() {
        guard.push(LogLevel::Warn, tag, msg.as_ref());
    }
}

/// Record an `ERROR` diagnostic entry.
pub fn log_error(tag: &str, msg: impl AsRef<str>) {
    if let Ok(mut guard) = global_logger().lock() {
        guard.push(LogLevel::Error, tag, msg.as_ref());
    }
}

/// Return a snapshot copy of all entries currently in the in-memory ring buffer.
pub fn snapshot_logs() -> Vec<LogEntry> {
    global_logger()
        .lock()
        .map(|g| g.snapshot())
        .unwrap_or_default()
}

/// Clear all entries from the in-memory ring buffer (does not delete persisted log files).
pub fn clear_logs() {
    if let Ok(mut guard) = global_logger().lock() {
        guard.clear();
    }
}

/// Export entries matching `filter_level` and case-insensitive `query` as plain text.
pub fn export_logs_text(filter_level: Option<LogLevel>, query: &str) -> String {
    global_logger()
        .lock()
        .map(|g| g.export_text(filter_level, query))
        .unwrap_or_default()
}

/// Resolve the OS standard log directory for `w2w-desktop` without hardcoded absolute paths.
pub fn log_directory() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            if !local_app_data.is_empty() {
                return Some(PathBuf::from(local_app_data).join("w2w").join("logs"));
            }
        }
        if let Some(temp) = std::env::var_os("TEMP") {
            if !temp.is_empty() {
                return Some(PathBuf::from(temp).join("w2w").join("logs"));
            }
        }
        Some(std::env::temp_dir().join("w2w").join("logs"))
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            if !home.is_empty() {
                return Some(PathBuf::from(home).join("Library").join("Logs").join("w2w"));
            }
        }
        Some(std::env::temp_dir().join("w2w").join("logs"))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("w2w").join("logs"));
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            if !home.is_empty() {
                return Some(
                    PathBuf::from(home)
                        .join(".local")
                        .join("state")
                        .join("w2w")
                        .join("logs"),
                );
            }
        }
        Some(std::env::temp_dir().join("w2w").join("logs"))
    }
}

/// Full path of the active rotating log file (`w2w.log`).
pub fn log_file_path() -> Option<PathBuf> {
    log_directory().map(|dir| dir.join(LOG_FILE_NAME))
}

/// Open the OS log directory in the native file manager (`explorer` / `open` / `xdg-open`).
pub fn open_log_directory() -> Result<(), String> {
    let dir = log_directory().ok_or_else(|| "Unable to resolve OS log directory".to_string())?;
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create log directory: {e}"))?;

    #[cfg(target_os = "windows")]
    let spawn_res = Command::new("explorer").arg(&dir).spawn();

    #[cfg(target_os = "macos")]
    let spawn_res = Command::new("open").arg(&dir).spawn();

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let spawn_res = Command::new("xdg-open").arg(&dir).spawn();

    spawn_res
        .map(|_| ())
        .map_err(|e| format!("Failed to open log directory: {e}"))
}

fn rotate_log_files(dir: &Path, base_name: &str, max_archives: usize) {
    if max_archives == 0 {
        let _ = fs::remove_file(dir.join(base_name));
        return;
    }

    let oldest = dir.join(format!("{base_name}.{max_archives}"));
    let _ = fs::remove_file(&oldest);

    for idx in (1..max_archives).rev() {
        let src = dir.join(format!("{base_name}.{idx}"));
        let dst = dir.join(format!("{base_name}.{}", idx + 1));
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }

    let active = dir.join(base_name);
    let first_archive = dir.join(format!("{base_name}.1"));
    if active.exists() {
        let _ = fs::rename(&active, &first_archive);
    }
}

/// Format a `SystemTime` as UTC `HH:MM:SS.mmm`.
pub fn format_utc_hms_millis(time: SystemTime) -> String {
    let dur = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let secs_of_day = total_secs % 86_400;
    let hours = secs_of_day / 3_600;
    let minutes = (secs_of_day % 3_600) / 60;
    let seconds = secs_of_day % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_evicts_oldest_entries_beyond_capacity() {
        let mut logger = RingLogger::new(5, None, MAX_LOG_FILE_BYTES);
        for i in 1..=8 {
            logger.push(LogLevel::Info, "test", &format!("msg-{i}"));
        }
        let snap = logger.snapshot();
        assert_eq!(snap.len(), 5);
        assert_eq!(snap[0].message, "msg-4");
        assert_eq!(snap[4].message, "msg-8");
        assert_eq!(snap[0].seq, 4);
        assert_eq!(snap[4].seq, 8);
    }

    #[test]
    fn filter_and_export_logs_respects_level_and_query() {
        let mut logger = RingLogger::new(50, None, MAX_LOG_FILE_BYTES);
        logger.push(LogLevel::Info, "engine", "Started desktop engine");
        logger.push(LogLevel::Warn, "net", "No Global IPv6 detected");
        logger.push(LogLevel::Error, "qr", "Failed to decode QR image");
        logger.push(LogLevel::Info, "qr", "Decoded w2w1 payload");

        let all = logger.export_text(None, "");
        assert_eq!(all.lines().count(), 4);

        let only_errors = logger.export_text(Some(LogLevel::Error), "");
        assert_eq!(only_errors.lines().count(), 1);
        assert!(only_errors.contains("[ERROR] [qr] Failed to decode QR image"));

        let qr_query = logger.export_text(None, "QR");
        assert_eq!(qr_query.lines().count(), 2);

        let qr_info = logger.export_text(Some(LogLevel::Info), "decoded");
        assert_eq!(qr_info.lines().count(), 1);
        assert!(qr_info.contains("Decoded w2w1 payload"));

        logger.clear();
        assert!(logger.snapshot().is_empty());
    }

    #[test]
    fn rotating_log_file_creates_archives_and_respects_limit() {
        let unique = format!(
            "w2w-logger-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let temp_dir = std::env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&temp_dir);

        let mut logger = RingLogger::new(100, Some(temp_dir.clone()), 1024);
        let payload = "x".repeat(220);
        for i in 0..35 {
            logger.push(LogLevel::Info, "rotate", &format!("{i:02}-{payload}"));
        }
        drop(logger);

        assert!(temp_dir.join(LOG_FILE_NAME).exists());
        assert!(temp_dir.join(format!("{LOG_FILE_NAME}.1")).exists());
        assert!(temp_dir.join(format!("{LOG_FILE_NAME}.2")).exists());
        // Archive count must never exceed MAX_LOG_ARCHIVES (.4)
        assert!(!temp_dir
            .join(format!("{LOG_FILE_NAME}.{}", MAX_LOG_ARCHIVES + 1))
            .exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn utc_timestamp_format_is_hh_mm_ss_mmm() {
        let ts = format_utc_hms_millis(UNIX_EPOCH + std::time::Duration::from_millis(3_723_456));
        assert_eq!(ts, "01:02:03.456");
    }

    #[test]
    fn log_directory_resolves_non_empty_path() {
        let dir = log_directory().expect("OS log directory should resolve");
        assert!(!dir.as_os_str().is_empty());
        let file = log_file_path().expect("log file path should resolve");
        assert_eq!(
            file.file_name().and_then(|s| s.to_str()),
            Some(LOG_FILE_NAME)
        );
    }
}
