//! Terminal logging / evidence capture (PRD FR-09).
//!
//! Logging is opt-in, per session, and writes to a file created with mode
//! `0600` inside a directory we own. Remote output is treated as sensitive: it
//! is written raw, never uploaded, and never placed in the app database. The
//! database only keeps a small index (path, times, size).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use crate::error::{AppError, AppResult};

/// Roll to a new file once a log exceeds this size, so a long-running session
/// cannot fill the disk with one unbounded file.
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct LogOptions {
    pub label: Option<String>,
    pub session_id: Option<String>,
    pub mode: String,
    pub timestamps: bool,
}

struct ActiveLog {
    id: String,
    path: PathBuf,
    file: File,
    bytes: u64,
    rot_index: u32,
    timestamps: bool,
    line_start: bool,
    session_id: Option<String>,
    label: Option<String>,
}

/// Manager of live log files, keyed by runtime session id.
pub struct LogManager {
    dir: PathBuf,
    active: Mutex<HashMap<String, ActiveLog>>,
}

/// A filename-safe rendering of an arbitrary label.
pub fn sanitize(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for c in segment.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches(|c| c == '_' || c == '.');
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

/// Build a standardized NOC audit log filename: `{Device}_{Host}_{Timestamp}.log`.
pub fn build_audit_log_filename(device_title: &str, host: Option<&str>, ts: &str) -> String {
    let safe_title = sanitize(device_title);
    let safe_ts = sanitize(ts);
    match host.map(str::trim).filter(|h| !h.is_empty()) {
        Some(h) => {
            let safe_host = sanitize(h);
            if safe_title.eq_ignore_ascii_case(&safe_host) || safe_title.contains(&safe_host) {
                format!("{safe_title}_{safe_ts}.log")
            } else {
                format!("{safe_title}_{safe_host}_{safe_ts}.log")
            }
        }
        None => format!("{safe_title}_{safe_ts}.log"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiParseState {
    Ground,
    Esc,
    SingleCharset,
    Csi,
    Osc,
    OscEsc,
    StringSeq,
    StringEsc,
}

/// Stateful streaming filter that turns raw PTY bytes (ANSI colors, cursor
/// control, `--More--` carriage-return erasures, interactive backspaces) into
/// clean, human-readable plain-text NOC audit log lines with optional
/// `[YYYY-MM-DD HH:MM:SS] ` line prefixes.
#[derive(Debug, Clone)]
pub struct AuditLogFilter {
    pub clean_ansi: bool,
    pub timestamps: bool,
    state: AnsiParseState,
    csi_params: String,
    line_buf: Vec<char>,
    cursor: usize,
    utf8_tail: Vec<u8>,
}

impl AuditLogFilter {
    pub fn new(clean_ansi: bool, timestamps: bool) -> Self {
        Self {
            clean_ansi,
            timestamps,
            state: AnsiParseState::Ground,
            csi_params: String::new(),
            line_buf: Vec::new(),
            cursor: 0,
            utf8_tail: Vec::new(),
        }
    }

    pub fn process_chunk(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.process_chunk_with_prefix(chunk, None)
    }

    pub fn process_chunk_with_prefix(
        &mut self,
        chunk: &[u8],
        override_prefix: Option<&str>,
    ) -> Vec<u8> {
        if !self.clean_ansi && !self.timestamps {
            return chunk.to_vec();
        }
        let mut combined = Vec::with_capacity(self.utf8_tail.len() + chunk.len());
        combined.extend_from_slice(&self.utf8_tail);
        combined.extend_from_slice(chunk);
        self.utf8_tail.clear();

        let text = match std::str::from_utf8(&combined) {
            Ok(s) => s.to_string(),
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                let valid = std::str::from_utf8(&combined[..valid_up_to]).unwrap_or("");
                if err.error_len().is_none() {
                    self.utf8_tail.extend_from_slice(&combined[valid_up_to..]);
                    valid.to_string()
                } else {
                    String::from_utf8_lossy(&combined).into_owned()
                }
            }
        };

        if !self.clean_ansi {
            // Raw text with line timestamps only.
            let ts = override_prefix.map(str::to_string).unwrap_or_else(|| {
                chrono::Local::now()
                    .format("[%Y-%m-%d %H:%M:%S] ")
                    .to_string()
            });
            let mut out = String::with_capacity(text.len() + 32);
            for ch in text.chars() {
                if self.line_buf.is_empty() {
                    out.push_str(&ts);
                    self.line_buf.push('1');
                }
                out.push(ch);
                if ch == '\n' {
                    self.line_buf.clear();
                }
            }
            return out.into_bytes();
        }

        let ts_prefix = if self.timestamps {
            Some(override_prefix.map(str::to_string).unwrap_or_else(|| {
                chrono::Local::now()
                    .format("[%Y-%m-%d %H:%M:%S] ")
                    .to_string()
            }))
        } else {
            None
        };

        let mut out = String::new();
        for ch in text.chars() {
            match self.state {
                AnsiParseState::Ground => match ch {
                    '\x1b' => {
                        self.state = AnsiParseState::Esc;
                    }
                    '\r' => {
                        self.cursor = 0;
                    }
                    '\n' => {
                        let line: String = self.line_buf.iter().collect();
                        let cleaned = line.trim_end_matches(' ');
                        if let Some(ref pfx) = ts_prefix {
                            out.push_str(pfx);
                        }
                        out.push_str(cleaned);
                        out.push('\n');
                        self.line_buf.clear();
                        self.cursor = 0;
                    }
                    '\x08' | '\x7f' => {
                        self.cursor = self.cursor.saturating_sub(1);
                    }
                    '\t' => {
                        self.put_char('\t');
                    }
                    c if c >= ' ' => {
                        self.put_char(c);
                    }
                    _ => {}
                },
                AnsiParseState::Esc => match ch {
                    '[' => {
                        self.csi_params.clear();
                        self.state = AnsiParseState::Csi;
                    }
                    ']' => {
                        self.state = AnsiParseState::Osc;
                    }
                    'P' | 'X' | '^' | '_' => {
                        self.state = AnsiParseState::StringSeq;
                    }
                    '(' | ')' | '*' | '+' | '#' => {
                        self.state = AnsiParseState::SingleCharset;
                    }
                    _ => {
                        self.state = AnsiParseState::Ground;
                    }
                },
                AnsiParseState::SingleCharset => {
                    self.state = AnsiParseState::Ground;
                }
                AnsiParseState::Csi => {
                    if ('\x40'..='\x7e').contains(&ch) {
                        self.apply_csi(ch);
                        self.state = AnsiParseState::Ground;
                    } else if self.csi_params.len() < 48 {
                        self.csi_params.push(ch);
                    }
                }
                AnsiParseState::Osc => {
                    if ch == '\x07' {
                        self.state = AnsiParseState::Ground;
                    } else if ch == '\x1b' {
                        self.state = AnsiParseState::OscEsc;
                    }
                }
                AnsiParseState::OscEsc => {
                    self.state = if ch == '\\' {
                        AnsiParseState::Ground
                    } else {
                        AnsiParseState::Osc
                    };
                }
                AnsiParseState::StringSeq => {
                    if ch == '\x1b' {
                        self.state = AnsiParseState::StringEsc;
                    }
                }
                AnsiParseState::StringEsc => {
                    self.state = if ch == '\\' {
                        AnsiParseState::Ground
                    } else {
                        AnsiParseState::StringSeq
                    };
                }
            }
        }
        out.into_bytes()
    }

    /// Flush any uncommitted trailing prompt/partial line when closing the log.
    pub fn flush_remaining(&mut self) -> Vec<u8> {
        if !self.clean_ansi || self.line_buf.is_empty() {
            self.line_buf.clear();
            self.cursor = 0;
            return Vec::new();
        }
        let line: String = self.line_buf.iter().collect();
        let cleaned = line.trim_end_matches(' ');
        self.line_buf.clear();
        self.cursor = 0;
        if cleaned.is_empty() {
            return Vec::new();
        }
        let mut out = String::new();
        if self.timestamps {
            out.push_str(
                &chrono::Local::now()
                    .format("[%Y-%m-%d %H:%M:%S] ")
                    .to_string(),
            );
        }
        out.push_str(cleaned);
        out.push('\n');
        out.into_bytes()
    }

    fn put_char(&mut self, ch: char) {
        if self.cursor < self.line_buf.len() {
            self.line_buf[self.cursor] = ch;
        } else {
            while self.line_buf.len() < self.cursor {
                self.line_buf.push(' ');
            }
            self.line_buf.push(ch);
        }
        self.cursor += 1;
    }

    fn apply_csi(&mut self, final_byte: char) {
        match final_byte {
            'K' => {
                // Erase in Line: 0/empty = cursor to end, 1 = start to cursor, 2 = entire line.
                let mode = self.csi_params.trim();
                if mode == "2" {
                    self.line_buf.clear();
                    self.cursor = 0;
                } else if (mode.is_empty() || mode == "0") && self.cursor < self.line_buf.len() {
                    self.line_buf.truncate(self.cursor);
                }
            }
            'D' => {
                let n: usize = self.csi_params.trim().parse().unwrap_or(1).max(1);
                self.cursor = self.cursor.saturating_sub(n);
            }
            'C' => {
                let n: usize = self.csi_params.trim().parse().unwrap_or(1).max(1);
                self.cursor = (self.cursor + n).min(4096);
            }
            'G' => {
                let col: usize = self.csi_params.trim().parse().unwrap_or(1).max(1);
                self.cursor = col - 1;
            }
            _ => {}
        }
    }
}

impl LogManager {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Create the log file for `key` and register it. Returns the `(id, path)`.
    pub fn start(&self, key: &str, opts: LogOptions) -> AppResult<(String, PathBuf)> {
        std::fs::create_dir_all(&self.dir)?;
        let id = uuid::Uuid::new_v4().to_string();
        let ts = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
        let label = sanitize(opts.label.as_deref().unwrap_or("session"));
        let path = self.dir.join(format!("{label}_{ts}.log"));
        let file = open_private(&path)?;
        let mut active = self.active.lock();
        if active.contains_key(key) {
            return Err(AppError::Validation(
                "logging already active for session".into(),
            ));
        }
        active.insert(
            key.to_string(),
            ActiveLog {
                id: id.clone(),
                path: path.clone(),
                file,
                bytes: 0,
                rot_index: 0,
                timestamps: opts.timestamps,
                line_start: true,
                session_id: opts.session_id,
                label: opts.label,
            },
        );
        Ok((id, path))
    }

    /// Whether logging is active for a session key.
    pub fn is_active(&self, key: &str) -> bool {
        self.active.lock().contains_key(key)
    }

    /// Append received bytes to the session's log, if any.
    pub fn write(&self, key: &str, data: &[u8]) {
        let mut active = self.active.lock();
        let Some(log) = active.get_mut(key) else {
            return;
        };
        let payload = if log.timestamps {
            add_timestamps(log, data)
        } else {
            data.to_vec()
        };
        if log.file.write_all(&payload).is_err() {
            return;
        }
        log.bytes += payload.len() as u64;
        if log.bytes >= MAX_LOG_BYTES {
            let _ = roll_over(&self.dir, log);
        }
    }

    /// Close the session log and return the final size in bytes.
    pub fn stop(&self, key: &str) -> Option<(String, i64, Option<String>, Option<String>)> {
        let mut active = self.active.lock();
        if let Some(mut log) = active.remove(key) {
            let _ = log.file.flush();
            Some((log.id, log.bytes as i64, log.session_id, log.label))
        } else {
            None
        }
    }
}

fn add_timestamps(log: &mut ActiveLog, data: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(data);
    let prefix = chrono::Local::now()
        .format("[%Y-%m-%d %H:%M:%S] ")
        .to_string();
    let mut out = String::with_capacity(text.len() + 32);
    for ch in text.chars() {
        if log.line_start {
            out.push_str(&prefix);
            log.line_start = false;
        }
        out.push(ch);
        if ch == '\n' {
            log.line_start = true;
        }
    }
    out.into_bytes()
}

fn roll_over(dir: &Path, log: &mut ActiveLog) -> AppResult<()> {
    let _ = log.file.flush();
    log.rot_index += 1;
    let stem = log
        .path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".into());
    let path = dir.join(format!("{stem}.{}.log", log.rot_index));
    log.file = open_private(&path)?;
    log.path = path;
    log.bytes = 0;
    log.line_start = true;
    Ok(())
}

/// Open a log file with least privilege (`0600` on Unix).
fn open_private(path: &Path) -> AppResult<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(AppError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_labels() {
        assert_eq!(sanitize("CORE-JKT-01"), "CORE-JKT-01");
        assert_eq!(sanitize("../etc/passwd"), "etc_passwd");
        assert_eq!(sanitize("///"), "session");
    }

    #[test]
    fn writes_and_stops() {
        let dir = std::env::temp_dir().join(format!("opsterm-log-{}", uuid::Uuid::new_v4()));
        let mgr = LogManager::new(dir.clone());
        let (id, path) = mgr
            .start(
                "s1",
                LogOptions {
                    label: Some("test".into()),
                    session_id: Some("s1".into()),
                    mode: "raw".into(),
                    timestamps: false,
                },
            )
            .expect("start");
        assert!(mgr.is_active("s1"));
        mgr.write("s1", b"hello\nworld\n");
        let (stop_id, size, _, _) = mgr.stop("s1").expect("stop");
        assert_eq!(stop_id, id);
        assert_eq!(size, 12);
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "hello\nworld\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_filter_strips_ansi_backspaces_and_pager_prompts() {
        let mut filter = AuditLogFilter::new(true, true);
        let raw = b"\x1b[32maryo@PE-CYBER>\x1b[0m shoow\x08\x08w bgp summary\r\n--More--\r        \rPeer 10.21.10.1 Establ\r\n";
        let out = filter.process_chunk_with_prefix(raw, Some("[2026-12-17 14:30:00] "));
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "[2026-12-17 14:30:00] aryo@PE-CYBER> show bgp summary\n[2026-12-17 14:30:00] Peer 10.21.10.1 Establ\n"
        );
        assert_eq!(
            build_audit_log_filename("PE-CYBER", Some("10.21.10.254"), "2026-12-17_14-30-00"),
            "PE-CYBER_10.21.10.254_2026-12-17_14-30-00.log"
        );
    }
}
