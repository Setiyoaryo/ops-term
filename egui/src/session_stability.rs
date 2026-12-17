//! Enterprise session resilience: exponential-backoff auto-reconnect with
//! scrollback continuity, flow-controlled multi-line paste for routers & serial
//! consoles, anti-idle keepalive tracking, and crash-safe session snapshots.

use opsterm_core::host_trust;
use opsterm_core::security;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const AUTO_RECONNECT_BACKOFF_SECS: &[u64] = &[2, 4, 8, 15, 30];
pub const CRASH_RECOVERY_SETTING_KEY: &str = "session.crash_recovery.v1";

/// Per-session auto-reconnect state machine.
#[derive(Debug, Clone)]
pub struct ReconnectTracker {
    /// True once the session stayed alive >= 4s or produced real session output.
    pub was_established: bool,
    /// Number of consecutive auto-reconnect attempts since the last stable link.
    pub attempt: usize,
    /// Scheduled wall-clock instant for the next automatic reconnect attempt.
    pub next_retry_at: Option<Instant>,
    /// Set when the user explicitly cancels auto-reconnect on this tab.
    pub suppressed_by_user: bool,
    /// Last user/remote activity timestamp for optional anti-idle keepalive.
    pub last_io_at: Instant,
}

impl Default for ReconnectTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectTracker {
    pub fn new() -> Self {
        Self {
            was_established: false,
            attempt: 0,
            next_retry_at: None,
            suppressed_by_user: false,
            last_io_at: Instant::now(),
        }
    }

    /// Update link establishment & reset backoff counter once a reconnected
    /// session has stayed healthy.
    pub fn record_live_health(&mut self, alive_for: Duration, output_bytes: u64) {
        if output_bytes >= 24 || alive_for >= Duration::from_secs(4) {
            self.was_established = true;
        }
        if alive_for >= Duration::from_secs(8) && output_bytes >= 24 {
            self.attempt = 0;
            self.next_retry_at = None;
        }
    }

    pub fn touch_io(&mut self) {
        self.last_io_at = Instant::now();
    }

    /// Whether an anti-idle NUL keepalive byte should be sent on a Telnet/Serial link.
    pub fn take_anti_idle_due(&mut self, now: Instant, interval_secs: u16) -> bool {
        if interval_secs == 0 {
            return false;
        }
        let interval = Duration::from_secs(u64::from(interval_secs).max(15));
        if now.saturating_duration_since(self.last_io_at) >= interval {
            self.last_io_at = now;
            true
        } else {
            false
        }
    }

    pub fn cancel(&mut self) {
        self.next_retry_at = None;
        self.suppressed_by_user = true;
    }

    /// Schedule the next exponential-backoff retry if eligible.
    pub fn schedule_if_eligible(
        &mut self,
        now: Instant,
        is_local: bool,
        error_or_tail: &str,
    ) -> bool {
        if self.next_retry_at.is_some() {
            return true;
        }
        if is_local
            || self.suppressed_by_user
            || !self.was_established
            || self.attempt >= AUTO_RECONNECT_BACKOFF_SECS.len()
            || is_non_retryable_failure(error_or_tail)
        {
            return false;
        }
        let secs = AUTO_RECONNECT_BACKOFF_SECS[self.attempt];
        self.next_retry_at = Some(now + Duration::from_secs(secs));
        true
    }

    /// Pop a due reconnect attempt and advance the backoff counter.
    pub fn pop_due(&mut self, now: Instant) -> bool {
        if let Some(due) = self.next_retry_at {
            if now >= due {
                self.next_retry_at = None;
                self.attempt = self.attempt.saturating_add(1);
                return true;
            }
        }
        false
    }

    pub fn remaining_secs(&self, now: Instant) -> Option<u64> {
        self.next_retry_at
            .map(|due| due.saturating_duration_since(now).as_secs().max(1))
    }
}

/// Never spin in an auto-reconnect loop on host-key mismatches, legacy algorithm
/// negotiation rejections, or bad credentials (which could lock TACACS+/RADIUS accounts!).
pub fn is_non_retryable_failure(text: &str) -> bool {
    if host_trust::looks_like_host_key_failure(text)
        || security::looks_like_legacy_crypto_mismatch(text)
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("login incorrect")
        || lower.contains("access denied")
        || lower.contains("too many authentication failures")
}

/// Format an inline ANSI divider injected between preserved scrollback and the
/// newly reconnected PTY stream.
pub fn format_reconnect_divider(hms: &str, attempt: usize) -> Vec<u8> {
    if attempt > 0 {
        format!(
            "\r\n\x1b[90m--- [{hms}] Session reconnected (auto-retry #{attempt}) ---\x1b[0m\r\n"
        )
        .into_bytes()
    } else {
        format!("\r\n\x1b[90m--- [{hms}] Session reconnected ---\x1b[0m\r\n").into_bytes()
    }
}

/// Line-pacing mode for multi-line router / OLT / serial config paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PastePace {
    Instant,
    #[default]
    RouterSafe,
    SerialSafe,
}

impl PastePace {
    pub fn label(self) -> &'static str {
        match self {
            Self::Instant => "Instant",
            Self::RouterSafe => "Router Safe (18ms/ln)",
            Self::SerialSafe => "Serial / OLT (45ms/ln)",
        }
    }

    pub fn delay(self) -> Duration {
        match self {
            Self::Instant => Duration::ZERO,
            Self::RouterSafe => Duration::from_millis(18),
            Self::SerialSafe => Duration::from_millis(45),
        }
    }
}

/// Active line-by-line flow-controlled paste job.
#[derive(Debug, Clone)]
pub struct PacedPasteJob {
    pub target_session_id: u64,
    pub sync_broadcast: bool,
    pub pace: PastePace,
    lines: Vec<String>,
    cursor: usize,
    next_due: Instant,
}

impl PacedPasteJob {
    pub fn new(
        target_session_id: u64,
        sync_broadcast: bool,
        text: &str,
        pace: PastePace,
        now: Instant,
    ) -> Option<Self> {
        let lines: Vec<String> = text
            .split('\n')
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect();
        if lines.is_empty() {
            return None;
        }
        Some(Self {
            target_session_id,
            sync_broadcast,
            pace,
            lines,
            cursor: 0,
            next_due: now,
        })
    }

    pub fn progress(&self) -> (usize, usize) {
        (self.cursor, self.lines.len())
    }

    pub fn is_done(&self) -> bool {
        self.cursor >= self.lines.len()
    }

    pub fn delay(&self) -> Duration {
        self.pace.delay()
    }

    /// Pop the next CLI line (`line + "\r"`) if its pacing timer has elapsed.
    /// Deliberately omits xterm bracketed-paste escapes so Cisco/Juniper/Huawei/
    /// MikroTik/OLT VTYs never receive literal `^[[200~` syntax errors.
    pub fn poll_next_line(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.cursor >= self.lines.len() || now < self.next_due {
            return None;
        }
        let line = &self.lines[self.cursor];
        self.cursor += 1;
        let is_last = self.cursor >= self.lines.len();
        self.next_due = now + self.pace.delay();
        if is_last && line.is_empty() {
            // Trailing newline at end of multi-line block was already sent by previous line's `\r`.
            return Some(Vec::new());
        }
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\r');
        Some(bytes)
    }
}

/// Crash-safe open session snapshot (never contains passwords or secrets).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CrashRecoverySnapshot {
    pub tabs: Vec<SavedTabEntry>,
    pub active_index: usize,
    pub layout: String,
    pub split_ratio: f32,
    pub saved_at_hms: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedTabEntry {
    SavedDevice {
        device_id: String,
        title: String,
    },
    AdHocSsh {
        title: String,
        host: String,
        port: u16,
        username: Option<String>,
        legacy_crypto: bool,
    },
    AdHocTelnet {
        title: String,
        host: String,
        port: u16,
        username: Option<String>,
    },
}

impl CrashRecoverySnapshot {
    pub fn is_restorable(&self) -> bool {
        !self.tabs.is_empty()
    }

    pub fn summary_label(&self) -> String {
        let mode = match self.layout.as_str() {
            "grid" => "Grid",
            "split_h" | "split_v" => "Split",
            _ => "Single",
        };
        if self.saved_at_hms.is_empty() {
            format!("{} tab(s) · {mode}", self.tabs.len())
        } else {
            format!(
                "{} tab(s) · {mode} · {}",
                self.tabs.len(),
                self.saved_at_hms
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_tracker_uses_exponential_backoff_and_blocks_auth_loops() {
        let mut tracker = ReconnectTracker::new();
        let now = Instant::now();
        assert!(
            !tracker.schedule_if_eligible(now, false, "Connection reset by peer"),
            "must not loop if session never established"
        );

        tracker.record_live_health(Duration::from_secs(10), 128);
        assert!(tracker.was_established);
        assert!(
            !tracker.schedule_if_eligible(now, false, "Permission denied (publickey,password)."),
            "must never loop on auth errors (protects TACACS+/RADIUS lockout)"
        );
        assert!(tracker.schedule_if_eligible(now, false, "Connection reset by peer"));
        assert_eq!(tracker.remaining_secs(now), Some(2));
        assert!(!tracker.pop_due(now + Duration::from_secs(1)));
        assert!(tracker.pop_due(now + Duration::from_secs(2)));
        assert_eq!(tracker.attempt, 1);

        // Next failure backs off to 4s.
        let t2 = now + Duration::from_secs(3);
        assert!(tracker.schedule_if_eligible(t2, false, "Broken pipe"));
        assert_eq!(tracker.remaining_secs(t2), Some(4));
    }

    #[test]
    fn paced_paste_emits_lines_at_configured_interval_without_bracketed_escapes() {
        let start = Instant::now();
        let mut job = PacedPasteJob::new(
            7,
            false,
            "interface Gi0/1\r\n description UPLINK\r\n no shutdown\n",
            PastePace::RouterSafe,
            start,
        )
        .expect("job");

        assert_eq!(
            job.poll_next_line(start).unwrap(),
            b"interface Gi0/1\r".to_vec()
        );
        assert!(
            job.poll_next_line(start + Duration::from_millis(5))
                .is_none(),
            "must wait 18ms before line 2"
        );
        assert_eq!(
            job.poll_next_line(start + Duration::from_millis(20))
                .unwrap(),
            b" description UPLINK\r".to_vec()
        );
        assert_eq!(
            job.poll_next_line(start + Duration::from_millis(40))
                .unwrap(),
            b" no shutdown\r".to_vec()
        );
        // Trailing empty split after final '\n' produces empty Vec and finishes.
        assert_eq!(
            job.poll_next_line(start + Duration::from_millis(60))
                .unwrap(),
            Vec::<u8>::new()
        );
        assert!(job.is_done());
    }
}
