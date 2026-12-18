//! OpsTerm — custom-rendered UI (egui) with a real terminal (alacritty_terminal).
//!
//! Terax-inspired modern dark workspace, tuned for network engineers: a left
//! panel for saved devices, tabs on top, a block terminal in the centre, and an
//! editor-like command input panel at the bottom. No GTK, no webview.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor, Rgb};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, Stroke, Vec2,
};
use serde::{Deserialize, Serialize};

use opsterm_core::backup;
use opsterm_core::domain::{
    Command, CommandInput, Folder, FolderInput, LogEntry, RecentConnection, Runbook, RunbookInput,
    SavedSession, SavedSessionInput, SerialSpec, SshSpec, TelnetSpec, TerminalDimensions,
    Workspace, WorkspaceInput,
};
use opsterm_core::providers::ConnectionProvider;
use opsterm_core::sftp::SftpEntry;
use opsterm_core::storage::Database;
use opsterm_core::tunnel::{TunnelManager, TunnelSpec};
use opsterm_core::vault::{self, Vault};

mod appearance;
mod background;
mod batch_audit;
mod button_bar;
mod cli_intel;
mod close_confirmation;
mod command_input;
mod command_palette;
mod connections;
mod device_list;
mod display_backend;
mod distribution;
mod log_analyzer;
mod net_tools;
mod netbox_sync;
mod noc_diff;
mod noc_triage;
mod quick_connect;
mod remote_files;
mod repaint;
mod responsiveness;
mod session_io;
mod session_stability;
mod session_startup;
mod single_instance;
mod sp_intel;
mod ssh_trust;
mod startup;
mod terminal_render;
mod ui_kit;
mod update;
use connections::Origin;
use ui_kit::{
    accent, apply_style, bar_frame, bg, border, border_strong, card, card_frame, composer_frame,
    danger, danger_button, danger_ghost_button, density, dialog_footer, empty_state, form_grid,
    human_bytes, humanize_connection_error, info, keycap, metrics, modal_frame, muted, ok,
    paint_rail_icon, paint_tab_status_dot, panel, panel_frame, pill, primary_button,
    protocol_badge, risk_badge, section_header, segmented_tabs, set_density, set_theme, status_dot,
    status_pill, surface_hover, text_c, theme, theme_for, theme_index, theme_name, tint, warn,
    CompactButton, RailIcon, TabVisualState, UiDensity, THEME_NAMES,
};

fn ttl_label(secs: u64) -> &'static str {
    match secs {
        3_600 => "1 hour",
        28_800 => "8 hours",
        86_400 => "1 day",
        604_800 => "7 days",
        2_592_000 => "30 days",
        _ => "custom",
    }
}

const DEFAULT_TERM_FONT: f32 = 15.0;
const DEFAULT_SCROLL_SPEED: f32 = 72.0;
const DEFAULT_TERMINAL_SCROLL_SPEED: f32 = 96.0;

fn default_terminal_scroll_speed() -> f32 {
    DEFAULT_TERMINAL_SCROLL_SPEED
}
fn default_ssh_engine() -> String {
    "openssh".into()
}
fn default_keepalive_secs() -> u16 {
    60
}
fn default_connect_timeout_secs() -> u16 {
    20
}
const DEFAULT_VAULT_TTL_SECS: u64 = 7 * 24 * 60 * 60;

/// Terminal feedback that must be routed back to the PTY (device attributes,
/// cursor reports, color queries, window-size queries) or to the host UI
/// (title, clipboard, bell). Dropping these events is what makes TUIs such as
/// Codex/opencode fall back to the terminal palette.
#[derive(Clone)]
struct Listener {
    events: Arc<Mutex<Vec<Event>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if let Ok(mut queue) = self.events.lock() {
            // Bound the queue: unsupported requests must never grow memory.
            if queue.len() < 512 {
                queue.push(event);
            }
        }
    }
}

struct Size {
    cols: usize,
    rows: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
const OUTPUT_QUEUE_CHUNKS: usize = 16;
const SCROLLBACK_LINES: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelMode {
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TabColor {
    Red,
    Amber,
    Green,
    Blue,
    Purple,
    #[default]
    #[serde(other)]
    None,
}

impl TabColor {
    const ALL: [(Self, &'static str); 6] = [
        (Self::None, "Default"),
        (Self::Red, "Red (Prod)"),
        (Self::Amber, "Amber (Staging)"),
        (Self::Green, "Green (Lab)"),
        (Self::Blue, "Blue (Core)"),
        (Self::Purple, "Purple (Edge)"),
    ];

    fn color(self) -> Option<Color32> {
        match self {
            Self::None => None,
            Self::Red => Some(danger()),
            Self::Amber => Some(warn()),
            Self::Green => Some(ok()),
            Self::Blue => Some(info()),
            Self::Purple => Some(Color32::from_rgb(0xB4, 0x8E, 0xAD)),
        }
    }

    fn from_tags(tags: &[String]) -> Self {
        for tag in tags {
            let t = tag.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "prod" | "production" | "critical" | "p0" | "p1") {
                return Self::Red;
            }
            if matches!(t.as_str(), "staging" | "stage" | "uat" | "warn") {
                return Self::Amber;
            }
            if matches!(t.as_str(), "lab" | "dev" | "test" | "sandbox" | "gns3") {
                return Self::Green;
            }
            if matches!(t.as_str(), "core" | "bgp" | "backbone" | "pe") {
                return Self::Blue;
            }
            if matches!(t.as_str(), "edge" | "access" | "agg" | "metro") {
                return Self::Purple;
            }
        }
        Self::None
    }
}

#[derive(Clone, Debug)]
struct PasteConfirmState {
    target_session_idx: usize,
    text: String,
    line_count: usize,
}

fn is_multiline_paste(text: &str) -> bool {
    let non_empty_lines = text
        .split(['\n', '\r'])
        .filter(|line| !line.trim().is_empty())
        .count();
    non_empty_lines > 1
}

/// Extract a clean IPv4/IPv6/CIDR or hostname token from a selected/clicked snippet
/// so right-clicking terminal output can jump straight to Ping / Trace / TCP Probe / Subnet Calc.
fn extract_network_target(raw: &str) -> Option<(String, Option<u32>, bool)> {
    let token = raw.split_whitespace().next()?.trim_matches(|c: char| {
        matches!(
            c,
            ',' | ';' | ')' | '(' | '[' | ']' | '<' | '>' | '\'' | '"' | ':'
        )
    });
    if token.is_empty() || token.len() > 253 {
        return None;
    }
    if let Some((ip_part, prefix_part)) = token.split_once('/') {
        if let Ok(p) = prefix_part.parse::<u32>() {
            if ip_part.parse::<std::net::Ipv4Addr>().is_ok() && p <= 32 {
                return Some((ip_part.to_string(), Some(p), false));
            }
            if ip_part.parse::<std::net::Ipv6Addr>().is_ok() && p <= 128 {
                return Some((ip_part.to_string(), Some(p), true));
            }
        }
    }
    if token.parse::<std::net::Ipv4Addr>().is_ok() {
        return Some((token.to_string(), None, false));
    }
    if token.parse::<std::net::Ipv6Addr>().is_ok() {
        return Some((token.to_string(), None, true));
    }
    if token.contains('.')
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && !token.starts_with('-')
        && !token.ends_with('-')
    {
        return Some((token.to_string(), None, false));
    }
    None
}

struct Session {
    id: u64,
    title: String,
    tab_color: TabColor,
    unread_activity: bool,
    provider: Arc<dyn ConnectionProvider>,
    rx: Receiver<Vec<u8>>,
    processor: Processor,
    term: Term<Listener>,
    cols: usize,
    rows: usize,
    exited: bool,
    log: Arc<Mutex<Option<(std::fs::File, opsterm_core::logging::AuditLogFilter)>>>,
    log_path: Option<String>,
    log_id: Option<String>,
    bell: Arc<AtomicBool>,
    saved_id: Option<String>,
    origin: Origin,
    reconnect_tried: bool,
    connected_at: Instant,
    ended_at: Option<Instant>,
    broadcast_selected: bool,
    backspace: u8,
    sel_anchor: Option<Point>,
    sel_head: Option<Point>,
    sel_mode: SelMode,
    selecting: bool,
    sel_scroll_at: Option<Instant>,
    scroll_pixels: f32,
    cell_width: f32,
    cell_height: f32,
    reported_focus: bool,
    mouse_cell: Option<(usize, i32)>,
    events: Arc<Mutex<Vec<Event>>>,
    opening: bool,
    connection_error: Option<String>,
    wake: repaint::Wake,
    io_status: Option<session_io::Status>,
    startup_pager: Option<session_startup::Pager>,
    output_bytes: u64,
    alert_hit: Option<String>,
    line_timestamps: HashMap<i64, [u8; 8]>,
    host_key_prompt_checked: bool,
    pending_interactive_fp: Option<String>,
    reconnect_tracker: session_stability::ReconnectTracker,
    was_alt_screen: bool,
    last_mouse_mode_probe: Option<Instant>,
    last_mouse_or_focus_sent: Option<Instant>,
}

impl Session {
    fn close_is_risky(&self) -> bool {
        !self.opening
            && !self.exited
            && self.provider.is_alive()
            && (!matches!(self.origin, Origin::Local) || self.provider.has_running_command())
    }

    fn new(
        title: String,
        provider: Box<dyn ConnectionProvider>,
        cols: usize,
        rows: usize,
        saved_id: Option<String>,
        origin: Origin,
    ) -> Self {
        let mut reader: Box<dyn Read + Send> = provider.take_reader().expect("reader");
        let (tx, rx) = sync_channel(OUTPUT_QUEUE_CHUNKS);
        let log: Arc<Mutex<Option<(std::fs::File, opsterm_core::logging::AuditLogFilter)>>> =
            Arc::new(Mutex::new(None));
        let log_thread = log.clone();
        let bell: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let bell_thread = bell.clone();
        let wake = repaint::Wake::default();
        let notify = wake.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf[..n].contains(&0x07) {
                            bell_thread.store(true, Ordering::SeqCst);
                        }
                        if let Ok(mut g) = log_thread.lock() {
                            if let Some((f, filter)) = g.as_mut() {
                                let cleaned = filter.process_chunk(&buf[..n]);
                                if !cleaned.is_empty() {
                                    let _ = f.write_all(&cleaned);
                                }
                            }
                        }
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                        notify.output_ready();
                    }
                }
            }
            notify.request();
        });
        let provider: Arc<dyn ConnectionProvider> = Arc::from(provider);
        let events = Arc::new(Mutex::new(Vec::new()));
        let term = Term::new(
            TermConfig {
                scrolling_history: SCROLLBACK_LINES,
                ..Default::default()
            },
            &Size { cols, rows },
            Listener {
                events: events.clone(),
            },
        );
        Session {
            id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            title,
            tab_color: TabColor::None,
            unread_activity: false,
            provider,
            rx,
            processor: Processor::new(),
            term,
            cols,
            rows,
            exited: false,
            log,
            log_path: None,
            log_id: None,
            bell,
            saved_id,
            origin,
            reconnect_tried: false,
            connected_at: Instant::now(),
            ended_at: None,
            broadcast_selected: true,
            backspace: 0x7f,
            sel_anchor: None,
            sel_head: None,
            sel_mode: SelMode::Char,
            selecting: false,
            sel_scroll_at: None,
            scroll_pixels: 0.0,
            cell_width: 8.0,
            cell_height: 17.0,
            reported_focus: false,
            mouse_cell: None,
            events,
            opening: false,
            connection_error: None,
            wake,
            io_status: None,
            startup_pager: None,
            output_bytes: 0,
            alert_hit: None,
            line_timestamps: HashMap::new(),
            host_key_prompt_checked: false,
            pending_interactive_fp: None,
            reconnect_tracker: session_stability::ReconnectTracker::new(),
            was_alt_screen: false,
            last_mouse_mode_probe: None,
            last_mouse_or_focus_sent: None,
        }
    }

    /// Clear stuck xterm mouse (`1000`–`1006`) and focus (`1004`) reporting modes
    /// locally without writing anything to the PTY or killing the process.
    fn reset_pointer_and_focus_modes(&mut self) {
        self.processor.advance(
            &mut self.term,
            b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l",
        );
        self.mouse_cell = None;
        self.last_mouse_or_focus_sent = None;
    }

    /// Manual escape hatch (like SecureCRT/WezTerm Reset Terminal): resets stuck
    /// mouse, focus, alternate screen, bracketed paste, cursor-key, and SGR modes.
    fn reset_terminal_modes(&mut self) {
        self.processor.advance(
            &mut self.term,
            b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l\x1b[?1049l\x1b[?2004l\x1b[?25h\x1b[?1l\x1b[0m",
        );
        self.mouse_cell = None;
        self.last_mouse_or_focus_sent = None;
        self.was_alt_screen = false;
    }

    /// Reconcile stuck mouse/focus reporting modes when a TUI exits alternate
    /// screen, a local shell returns to its idle prompt, or the PTY switches to
    /// cooked/echo mode (e.g. `python3 server.py` after a crashed TUI).
    fn reconcile_pointer_modes(&mut self, force_probe: bool) {
        let mode = *self.term.mode();
        let is_alt = mode.contains(TermMode::ALT_SCREEN);
        if self.was_alt_screen && !is_alt {
            self.reset_pointer_and_focus_modes();
        }
        self.was_alt_screen = is_alt;

        let mode_after = *self.term.mode();
        if !mode_after.intersects(TermMode::MOUSE_MODE | TermMode::FOCUS_IN_OUT) {
            return;
        }
        if self.exited {
            self.reset_pointer_and_focus_modes();
            return;
        }
        let now = Instant::now();
        let should_probe = force_probe
            || self
                .last_mouse_mode_probe
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(120));
        if !should_probe {
            return;
        }
        self.last_mouse_mode_probe = Some(now);
        if !self.provider.accepts_terminal_mouse_reports()
            || (matches!(self.origin, Origin::Local) && !self.provider.has_running_command())
        {
            self.reset_pointer_and_focus_modes();
        }
    }

    fn write_pointer_or_focus(&mut self, bytes: &[u8]) {
        if self.exited {
            return;
        }
        if self.write(bytes).is_ok() {
            self.last_mouse_or_focus_sent = Some(Instant::now());
        }
    }

    fn has_interactive_host_key_prompt(&self) -> bool {
        if self.opening
            || self.exited
            || !matches!(self.origin, Origin::Ssh(_))
            || self.cols == 0
            || self.rows == 0
        {
            return false;
        }
        let cur_line = self.term.grid().cursor.point.line.0;
        let start = (cur_line - 2).max(0);
        let end = cur_line.min(self.rows as i32 - 1);
        if start > end {
            return false;
        }
        let mut window = String::new();
        for line in start..=end {
            let row = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            window.push_str(row.trim_end());
            window.push(' ');
        }
        let lower = window.to_ascii_lowercase();
        lower.contains("are you sure you want to continue connecting")
            || lower.contains("please type 'yes', 'no' or the fingerprint")
    }

    fn row_text(&self, line: i32) -> Vec<char> {
        let text = self.term.bounds_to_string(
            Point::new(Line(line), Column(0)),
            Point::new(Line(line), Column(self.cols.saturating_sub(1))),
        );
        text.chars().collect()
    }

    fn word_bounds(&self, line: i32, column: usize) -> (usize, usize) {
        let chars = self.row_text(line);
        if chars.is_empty() {
            return (0, 0);
        }
        let idx = column.min(chars.len() - 1);
        let is_separator = |ch: char| ch.is_whitespace() || "()[]{}\"'`,;".contains(ch);
        if is_separator(chars[idx]) {
            return (idx, idx);
        }
        let mut start = idx;
        while start > 0 && !is_separator(chars[start - 1]) {
            start -= 1;
        }
        let mut end = idx;
        while end + 1 < chars.len() && !is_separator(chars[end + 1]) {
            end += 1;
        }
        (start, end)
    }

    /// Word under the pointer for hover feedback, or `None` over blank space.
    fn hover_word(&self, line: i32, column: usize) -> Option<(usize, usize)> {
        let chars = self.row_text(line);
        let ch = *chars.get(column)?;
        if ch.is_whitespace() || ch == '\0' || "()[]{}\"'`,;".contains(ch) {
            return None;
        }
        Some(self.word_bounds(line, column))
    }

    fn expanded(&self, point: Point) -> (Point, Point) {
        match self.sel_mode {
            SelMode::Char => (point, point),
            SelMode::Word => {
                let (start, end) = self.word_bounds(point.line.0, point.column.0);
                (
                    Point::new(point.line, Column(start)),
                    Point::new(point.line, Column(end)),
                )
            }
            SelMode::Line => (
                Point::new(point.line, Column(0)),
                Point::new(point.line, Column(self.cols.saturating_sub(1))),
            ),
        }
    }

    fn selection(&self) -> Option<(Point, Point)> {
        let anchor = self.sel_anchor?;
        let head = self.sel_head?;
        let (a_start, a_end) = self.expanded(anchor);
        let (b_start, b_end) = self.expanded(head);
        let start = if (a_start.line.0, a_start.column.0) <= (b_start.line.0, b_start.column.0) {
            a_start
        } else {
            b_start
        };
        let end = if (a_end.line.0, a_end.column.0) >= (b_end.line.0, b_end.column.0) {
            a_end
        } else {
            b_end
        };
        Some((start, end))
    }

    fn selection_text(&self) -> String {
        self.selection()
            .map(|(start, end)| self.term.bounds_to_string(start, end))
            .unwrap_or_default()
    }

    fn clear_selection(&mut self) {
        self.sel_anchor = None;
        self.sel_head = None;
        self.sel_mode = SelMode::Char;
        self.selecting = false;
        self.sel_scroll_at = None;
    }

    fn toggle_log_with_options(&mut self, clean_ansi: bool, timestamps: bool) {
        if self.log_path.is_some() {
            if let Ok(mut g) = self.log.lock() {
                if let Some((f, filter)) = g.as_mut() {
                    let tail = filter.flush_remaining();
                    if !tail.is_empty() {
                        let _ = f.write_all(&tail);
                    }
                    let _ = f.flush();
                }
                *g = None;
            }
            self.log_path = None;
            return;
        }
        let dir = data_dir().join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let ts = chrono_like_timestamp();
        let remote_host = match &self.origin {
            Origin::Ssh(s) => Some(s.host.as_str()),
            Origin::Telnet(t) => Some(t.host.as_str()),
            _ => None,
        };
        let filename =
            opsterm_core::logging::build_audit_log_filename(&self.title, remote_host, &ts);
        let path = dir.join(filename);
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(file) = opts.open(&path) {
            let filter = opsterm_core::logging::AuditLogFilter::new(clean_ansi, timestamps);
            if let Ok(mut g) = self.log.lock() {
                *g = Some((file, filter));
            }
            self.log_path = Some(path.to_string_lossy().into_owned());
        }
    }

    fn current_prompt_line_hint(&self) -> String {
        if self.cols == 0 || self.rows == 0 {
            return String::new();
        }
        let cur = self
            .term
            .grid()
            .cursor
            .point
            .line
            .0
            .clamp(0, self.rows as i32 - 1);
        for line in (0..=cur).rev().take(4) {
            let row = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            let trimmed = row.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        String::new()
    }

    /// Return all grid line indices (from oldest history to bottom of screen)
    /// containing at least one match for `query`.
    fn search_match_lines(&self, query: &str, case_sensitive: bool, use_regex: bool) -> Vec<i32> {
        let matcher = terminal_render::SearchMatcher::new(query, case_sensitive, use_regex);
        if matcher.is_empty() || self.cols == 0 {
            return Vec::new();
        }
        let history = self.term.history_size() as i32;
        let mut lines = Vec::new();
        for line in (-history)..(self.rows as i32) {
            let text = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            if !matcher.spans(&text).is_empty() {
                lines.push(line);
            }
        }
        lines
    }

    /// Scroll the terminal display so `line` is visible near the vertical center.
    fn scroll_to_line(&mut self, line: i32) {
        let target_row = (self.rows as i32) / 3;
        let desired_offset = (target_row - line).clamp(0, self.term.history_size() as i32);
        let current_offset = self.term.renderable_content().display_offset as i32;
        let delta = desired_offset - current_offset;
        if delta != 0 {
            self.term
                .scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
        }
        self.scroll_pixels = 0.0;
    }

    fn term_text(&self) -> String {
        let content = self.term.renderable_content();
        let mut out = String::new();
        let mut cur = i32::MIN;
        for indexed in content.display_iter {
            let p = indexed.point;
            if p.line.0 != cur {
                if cur != i32::MIN {
                    out.push('\n');
                }
                cur = p.line.0;
            }
            out.push(indexed.cell.c);
        }
        out
    }

    /// Extract the full scrollback + visible screen as plain text for copy/export.
    fn full_scrollback_text(&self) -> String {
        self.scrollback_lines_vec().join("\n")
    }

    fn scrollback_lines_vec(&self) -> Vec<String> {
        let history = self.term.history_size() as i32;
        let mut lines = Vec::with_capacity((history + self.rows as i32).max(0) as usize);
        for line in (-history)..(self.rows as i32) {
            let row = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            lines.push(row.trim_end_matches(' ').to_string());
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines
    }

    fn timestamp_for_line(&self, line: i32) -> Option<&str> {
        let abs = self.term.history_size() as i64 + line as i64;
        self.line_timestamps
            .get(&abs)
            .and_then(|b| std::str::from_utf8(b).ok())
    }

    fn scrollback_with_timestamps(&self) -> String {
        let history = self.term.history_size() as i32;
        let mut lines = Vec::with_capacity((history + self.rows as i32).max(0) as usize);
        for line in (-history)..(self.rows as i32) {
            let row = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            let trimmed = row.trim_end_matches(' ');
            let ts = self.timestamp_for_line(line).unwrap_or("        ");
            lines.push((trimmed.is_empty(), format!("[{ts}] {trimmed}")));
        }
        while lines.last().is_some_and(|(empty, _)| *empty) {
            lines.pop();
        }
        lines
            .into_iter()
            .map(|(_, s)| s)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn prompt_lines(&self) -> Vec<i32> {
        if self.cols == 0 {
            return Vec::new();
        }
        let history = self.term.history_size() as i32;
        let mut out = Vec::new();
        for line in (-history)..(self.rows as i32) {
            let row = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            if cli_intel::is_prompt_line(&row) {
                out.push(line);
            }
        }
        out
    }

    fn last_command_output(&self) -> Option<String> {
        cli_intel::extract_last_command_block(&self.scrollback_lines_vec())
    }

    fn visible_rows_for_hints(&self) -> Vec<(usize, String)> {
        if self.cols == 0 || self.rows == 0 {
            return Vec::new();
        }
        let offset = self.term.renderable_content().display_offset as i32;
        let mut rows = Vec::with_capacity(self.rows);
        for screen_row in 0..self.rows {
            let line = screen_row as i32 - offset;
            let text = self.term.bounds_to_string(
                Point::new(Line(line), Column(0)),
                Point::new(Line(line), Column(self.cols.saturating_sub(1))),
            );
            rows.push((screen_row, text));
        }
        rows
    }

    fn provider(&self) -> Arc<dyn ConnectionProvider> {
        self.provider.clone()
    }

    #[cfg(test)]
    fn pump(&mut self) {
        let _ = self.pump_with_alerts(&[], false);
    }

    fn pump_with_alerts(&mut self, triggers: &[String], alerts_enabled: bool) -> Option<String> {
        if self.opening {
            return None;
        }
        if let Some(error) = self
            .io_status
            .as_ref()
            .and_then(|status| status.take_error())
        {
            self.connection_error = Some(error);
        }
        let started = Instant::now();
        let mut received = false;
        let mut matched_alert: Option<String> = None;
        let hms = opsterm_core::domain::now_local_hms();
        for _ in 0..8 {
            let Ok(chunk) = self.rx.try_recv() else {
                break;
            };
            received = true;
            if self
                .last_mouse_or_focus_sent
                .is_some_and(|t| t.elapsed() <= Duration::from_millis(300))
                && chunk
                    .windows(4)
                    .any(|w| w == b"^[[<" || w == b"^[[I" || w == b"^[[O")
            {
                self.reset_pointer_and_focus_modes();
            }
            let abs_before =
                self.term.history_size() as i64 + self.term.grid().cursor.point.line.0 as i64;
            self.processor.advance(&mut self.term, &chunk);
            let abs_after =
                self.term.history_size() as i64 + self.term.grid().cursor.point.line.0 as i64;
            let lo = abs_before.min(abs_after);
            let hi = abs_before.max(abs_after);
            for abs_line in lo..=hi {
                self.line_timestamps.entry(abs_line).or_insert(hms);
            }
            if alerts_enabled && matched_alert.is_none() {
                matched_alert = cli_intel::match_alert_trigger(&chunk, triggers);
            }
            self.output_bytes = self.output_bytes.saturating_add(chunk.len() as u64);
            if started.elapsed() >= Duration::from_millis(1) {
                break;
            }
        }
        if received {
            let min_keep = self.term.history_size() as i64 - SCROLLBACK_LINES as i64 - 64;
            if self.line_timestamps.len() > SCROLLBACK_LINES + 256 {
                self.line_timestamps.retain(|&k, _| k >= min_keep);
            }
            self.wake.output_ready();
        }
        if !self.provider.is_alive() {
            self.exited = true;
            self.ended_at.get_or_insert_with(Instant::now);
        }
        self.reconcile_pointer_modes(false);
        if let Some(ref kw) = matched_alert {
            self.alert_hit = Some(kw.clone());
        }
        matched_alert
    }

    fn elapsed_secs(&self) -> u64 {
        self.ended_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.connected_at)
            .as_secs()
    }

    fn scroll_by_pixels(&mut self, pixels: f32, cell_height: f32) {
        let old_offset = self.term.grid().display_offset() as f32;
        let target = (old_offset + (self.scroll_pixels + pixels) / cell_height)
            .clamp(0.0, self.term.history_size() as f32);
        let offset = target.floor();
        self.term
            .scroll_display(alacritty_terminal::grid::Scroll::Delta(
                offset as i32 - old_offset as i32,
            ));
        self.scroll_pixels = (target - offset) * cell_height;
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        if cols == 0 || rows == 0 || (cols == self.cols && rows == self.rows) {
            return;
        }
        if self
            .provider
            .resize(TerminalDimensions {
                cols: cols as u16,
                rows: rows as u16,
            })
            .is_err()
        {
            // Keep the cached size unchanged so the next frame retries.
            return;
        }
        self.scroll_pixels = 0.0;
        self.cols = cols;
        self.rows = rows;
        self.term.resize(Size { cols, rows });
    }

    fn write(&self, data: &[u8]) -> opsterm_core::error::AppResult<()> {
        self.provider.write(data)
    }

    fn key_bytes(&self, key: egui::Key, modifiers: egui::Modifiers) -> Option<Vec<u8>> {
        if key == egui::Key::Backspace {
            if cfg!(target_os = "macos") && modifiers.command && !modifiers.ctrl {
                return Some(vec![0x15]);
            }
            if modifiers.ctrl {
                return Some(vec![0x08]);
            }
            let mut out = Vec::with_capacity(2);
            if modifiers.alt {
                out.push(0x1b);
            }
            out.push(self.backspace);
            return Some(out);
        }
        key_to_bytes(key, modifiers, *self.term.mode())
    }

    fn drain_events(&self) -> Vec<Event> {
        self.events
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.provider.kill();
    }
}

#[derive(Clone)]
struct EditorState {
    id: Option<String>,
    folder_id: Option<String>,
    name: String,
    host: String,
    port: u16,
    protocol: String,
    username: String,
    credential: String,
    password: String,
    reveal_password: bool,
    identity_file: String,
    proxy_jump: String,
    tags: String,
    notes: String,
    is_favorite: bool,
    pager: String,
    backspace: String,
    login_script: String,
    legacy_crypto: bool,
    error: Option<String>,
}

impl EditorState {
    fn new() -> Self {
        EditorState {
            id: None,
            folder_id: None,
            name: String::new(),
            host: String::new(),
            port: 22,
            protocol: "ssh".into(),
            username: String::new(),
            credential: String::new(),
            password: String::new(),
            reveal_password: false,
            identity_file: String::new(),
            proxy_jump: String::new(),
            tags: String::new(),
            notes: String::new(),
            is_favorite: false,
            pager: "none".into(),
            backspace: "del".into(),
            login_script: String::new(),
            legacy_crypto: false,
            error: None,
        }
    }
    fn from_saved(sv: &SavedSession) -> Self {
        let ov = sv
            .settings_override
            .clone()
            .unwrap_or(serde_json::json!({}));
        EditorState {
            error: None,
            id: Some(sv.id.clone()),
            folder_id: sv.folder_id.clone(),
            name: sv.name.clone(),
            host: sv.host.clone(),
            port: sv.port,
            protocol: sv.protocol.clone(),
            username: sv.username.clone().unwrap_or_default(),
            credential: sv.credential_ref.clone().unwrap_or_default(),
            password: String::new(),
            reveal_password: false,
            identity_file: sv.identity_file.clone().unwrap_or_default(),
            proxy_jump: sv.proxy_jump.clone().unwrap_or_default(),
            tags: sv.tags.join(", "),
            notes: sv.notes.clone().unwrap_or_default(),
            is_favorite: sv.is_favorite,
            pager: ov
                .get("pager")
                .and_then(|v| v.as_str())
                .unwrap_or("none")
                .to_string(),
            backspace: ov
                .get("backspace")
                .and_then(|v| v.as_str())
                .unwrap_or("del")
                .to_string(),
            login_script: ov
                .get("loginScript")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            legacy_crypto: ov
                .get("legacyCrypto")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        }
    }
}

struct Vendor {
    label: &'static str,
    pager: &'static str,
    backspace: &'static str,
    login: &'static str,
    commands: &'static [(&'static str, &'static str)],
    highlights: &'static [(&'static str, [u8; 3])],
}

const VENDORS: &[Vendor] = &[
    Vendor {
        label: "Huawei VRP",
        pager: "huawei",
        backspace: "bs",
        login: "waitfor [#>\\]]\\s*$\nsleep 200\n# sendline enable\n# waitfor [Pp]assword:\n# sendline <secret>",
        commands: &[
            ("Huawei: display version", "display version"),
            ("Huawei: display interface brief", "display interface brief"),
            ("Huawei: display current-configuration", "display current-configuration"),
        ],
        highlights: &[("down", [224, 108, 117]), ("error", [224, 108, 117])],
    },
    Vendor {
        label: "Cisco IOS",
        pager: "cisco",
        backspace: "bs",
        login: "# waitfor [#>]\\s*$\n# sendline enable\n# waitfor [Pp]assword:\n# sendline <secret>",
        commands: &[
            ("Cisco: show version", "show version"),
            ("Cisco: show ip interface brief", "show ip interface brief"),
            ("Cisco: show running-config", "show running-config"),
        ],
        highlights: &[("down", [224, 108, 117]), ("error", [224, 108, 117])],
    },
    Vendor {
        label: "Juniper Junos",
        pager: "juniper",
        backspace: "del",
        login: "# waitfor [>#]\\s*$",
        commands: &[
            ("Junos: show version", "show version"),
            ("Junos: show interfaces terse", "show interfaces terse"),
            ("Junos: show bgp summary", "show bgp summary"),
        ],
        highlights: &[("bgp", [110, 139, 255]), ("error", [224, 108, 117])],
    },
    Vendor {
        label: "MikroTik RouterOS",
        pager: "mikrotik",
        backspace: "del",
        login: "# waitfor [>]\\s*$",
        commands: &[
            ("RouterOS: export", "/export"),
            ("RouterOS: interface print", "/interface print"),
        ],
        highlights: &[("failure", [224, 108, 117])],
    },
    Vendor {
        label: "IP Infusion OcNOS",
        pager: "ocnos",
        backspace: "del",
        login: "# waitfor [>#]\\s*$",
        commands: &[
            ("OcNOS: show version", "show version"),
            ("OcNOS: show bgp summary", "show bgp summary"),
            ("OcNOS: show ip interface brief", "show ip interface brief"),
        ],
        highlights: &[("down", [224, 108, 117]), ("error", [224, 108, 117])],
    },
    Vendor {
        label: "Arista EOS",
        pager: "arista",
        backspace: "del",
        login: "# waitfor [>#]\\s*$",
        commands: &[
            ("Arista: show version", "show version"),
            ("Arista: show bgp summary", "show bgp summary"),
            ("Arista: show ip interface brief", "show ip interface brief"),
        ],
        highlights: &[("down", [224, 108, 117]), ("error", [224, 108, 117])],
    },
    Vendor {
        label: "ZTE OLT",
        pager: "none",
        backspace: "bs",
        login: "waitfor [>#]\\s*$\nsendline terminal length 0",
        commands: &[("ZTE: show version", "show version")],
        highlights: &[("down", [224, 108, 117])],
    },
    Vendor {
        label: "Linux / shell",
        pager: "none",
        backspace: "del",
        login: "# waitfor [$#]\\s*$",
        commands: &[
            ("Shell: uptime", "uptime"),
            ("Shell: disk usage", "df -h"),
        ],
        highlights: &[("error", [224, 108, 117]), ("failed", [224, 108, 117])],
    },
];

fn serial_spec_from_saved(saved: &SavedSession) -> SerialSpec {
    let mut spec = SerialSpec {
        device: saved.host.clone(),
        baud: 9600,
        data_bits: 8,
        parity: "none".into(),
        stop_bits: 1,
        flow_control: "none".into(),
        newline: "crlf".into(),
    };
    if let Some(ser) = saved
        .settings_override
        .as_ref()
        .and_then(|o| o.get("serial"))
    {
        if let Some(v) = ser.get("baud").and_then(|v| v.as_u64()) {
            spec.baud = v as u32;
        }
        if let Some(v) = ser.get("dataBits").and_then(|v| v.as_u64()) {
            spec.data_bits = v as u8;
        }
        if let Some(v) = ser.get("parity").and_then(|v| v.as_str()) {
            spec.parity = v.to_string();
        }
        if let Some(v) = ser.get("stopBits").and_then(|v| v.as_u64()) {
            spec.stop_bits = v as u8;
        }
        if let Some(v) = ser.get("flowControl").and_then(|v| v.as_str()) {
            spec.flow_control = v.to_string();
        }
        if let Some(v) = ser.get("newline").and_then(|v| v.as_str()) {
            spec.newline = v.to_string();
        }
    }
    spec
}

fn normalize_path(p: &str) -> String {
    let mut out = String::from("/");
    let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    for (i, seg) in segs.iter().enumerate() {
        out.push_str(seg);
        if i + 1 < segs.len() {
            out.push('/');
        }
    }
    out
}

#[cfg(test)]
fn subnet_calc(ip: &str, prefix: u32) -> Option<String> {
    let addr: std::net::Ipv4Addr = ip.trim().parse().ok()?;
    if prefix > 32 {
        return None;
    }
    let ip_u = u32::from(addr);
    let mask: u32 = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let network = ip_u & mask;
    let broadcast = network | !mask;
    let count = 1u64 << (32 - prefix);
    let first = if prefix >= 31 { network } else { network + 1 };
    let last = if prefix >= 31 {
        broadcast
    } else {
        broadcast - 1
    };
    Some(format!(
        "Network:   {}/{}\nMask:      {}\nBroadcast: {}\nRange:     {} - {}\nHosts:     {} usable ({} total)",
        std::net::Ipv4Addr::from(network),
        prefix,
        std::net::Ipv4Addr::from(mask),
        std::net::Ipv4Addr::from(broadcast),
        std::net::Ipv4Addr::from(first),
        std::net::Ipv4Addr::from(last),
        count.saturating_sub(2),
        count,
    ))
}

#[derive(Clone)]
enum Step {
    Send(String, bool),
    WaitFor(String, u64),
    Sleep(u64),
}

struct Runner {
    target: u64,
    steps: Vec<Step>,
    index: usize,
    deadline: Option<Instant>,
}

fn parse_expect(script: &str) -> Vec<Step> {
    let mut steps = Vec::new();
    for raw in script.split('\n') {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (cmd, arg) = match line.find(char::is_whitespace) {
            Some(i) => (line[..i].to_lowercase(), line[i..].trim().to_string()),
            None => (line.to_lowercase(), String::new()),
        };
        match cmd.as_str() {
            "send" => steps.push(Step::Send(arg, false)),
            "sendline" => steps.push(Step::Send(arg, true)),
            "waitfor" => {
                let parts: Vec<&str> = arg.split_whitespace().collect();
                let has_to = parts
                    .last()
                    .map(|p| p.chars().all(|c| c.is_ascii_digit()))
                    .unwrap_or(false)
                    && parts.len() > 1;
                let (pat, to) = if has_to {
                    (
                        parts[..parts.len() - 1].join(" "),
                        parts[parts.len() - 1].parse().unwrap_or(10000),
                    )
                } else {
                    (arg.clone(), 10000)
                };
                steps.push(Step::WaitFor(pat, to));
            }
            "sleep" => steps.push(Step::Sleep(arg.parse().unwrap_or(0))),
            _ => {}
        }
    }
    steps
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SidebarTab {
    #[default]
    All,
    Favorites,
    Recent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ProtocolFilter {
    #[default]
    All,
    Ssh,
    Telnet,
    Serial,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SettingsTab {
    #[default]
    Appearance,
    Terminal,
    Network,
    Vault,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchKey {
    session: u64,
    query: String,
    case_sensitive: bool,
    regex: bool,
    output_bytes: u64,
    cols: usize,
}

/// Match lines for the find bar, recomputed only when the query, the target
/// session, or its output changes instead of rescanning scrollback each frame.
#[derive(Clone, Debug)]
struct SearchCache {
    key: SearchKey,
    lines: Vec<i32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SplitDirection {
    #[default]
    Vertical,
    Horizontal,
}

/// Which slot a terminal pane occupies in a multi-pane layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneKind {
    SplitPrimary,
    SplitSecondary,
    Grid,
}

/// Deferred pane-header actions, applied after all panes are drawn so a click
/// can never re-layout panes in the middle of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneAction {
    Focus(usize),
    Assign(PaneKind, usize),
    Swap,
    FlipDirection,
    CloseSplit,
    Maximize(usize),
    ToggleBroadcast(usize),
}

const PANE_GAP: f32 = 4.0;
const MAX_GRID_PANES: usize = 6;

/// Rectangles for up to six grid panes. Rows are filled left to right and a
/// short last row stretches its panes so no empty cell is left behind.
fn grid_rects(area: Rect, count: usize, gap: f32) -> Vec<Rect> {
    let count = count.min(MAX_GRID_PANES);
    if count == 0 {
        return Vec::new();
    }
    let cols = match count {
        1 => 1,
        2..=4 => 2,
        _ => 3,
    };
    let rows = count.div_ceil(cols);
    let height = ((area.height() - gap * (rows - 1) as f32) / rows as f32).max(40.0);
    let mut out = Vec::with_capacity(count);
    for row in 0..rows {
        let in_row = (count - row * cols).min(cols);
        let width = ((area.width() - gap * (in_row - 1) as f32) / in_row as f32).max(60.0);
        for col in 0..in_row {
            let min = Pos2::new(
                area.left() + col as f32 * (width + gap),
                area.top() + row as f32 * (height + gap),
            );
            out.push(Rect::from_min_size(min, Vec2::new(width, height)));
        }
    }
    out
}

/// `(first pane, divider, second pane)` for a two-pane split.
fn split_rects(area: Rect, dir: SplitDirection, ratio: f32, gap: f32) -> (Rect, Rect, Rect) {
    match dir {
        SplitDirection::Vertical => {
            let usable = (area.width() - gap).max(2.0);
            let min = 120f32.min(usable / 2.0);
            let first = (usable * ratio).clamp(min, usable - min);
            let a = Rect::from_min_size(area.min, Vec2::new(first, area.height()));
            let d = Rect::from_min_size(
                Pos2::new(a.right(), area.top()),
                Vec2::new(gap, area.height()),
            );
            let b = Rect::from_min_max(Pos2::new(d.right(), area.top()), area.max);
            (a, d, b)
        }
        SplitDirection::Horizontal => {
            let usable = (area.height() - gap).max(2.0);
            let min = 80f32.min(usable / 2.0);
            let first = (usable * ratio).clamp(min, usable - min);
            let a = Rect::from_min_size(area.min, Vec2::new(area.width(), first));
            let d = Rect::from_min_size(
                Pos2::new(area.left(), a.bottom()),
                Vec2::new(area.width(), gap),
            );
            let b = Rect::from_min_max(Pos2::new(area.left(), d.bottom()), area.max);
            (a, d, b)
        }
    }
}

#[derive(Clone, Debug)]
struct TemplatePromptState {
    command_name: String,
    template: String,
    execute_mode: String,
    risk_level: String,
    variables: Vec<String>,
    values: BTreeMap<String, String>,
    focus_first: bool,
}

#[derive(Clone, Debug)]
struct RiskConfirmState {
    command_name: String,
    rendered: String,
    execute_mode: String,
}

#[derive(Clone, Debug, Default)]
struct RestoreBackupState {
    open: bool,
    path: String,
    password: String,
    import_secrets: bool,
    msg: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct LogsViewerState {
    open: bool,
    entries: Vec<LogEntry>,
    filter: String,
    selected_path: Option<String>,
    content: String,
    msg: Option<String>,
}

#[derive(Clone, Debug)]
struct SftpRenameState {
    from: String,
    new_name: String,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct UiSettings {
    terminal_appearance: appearance::Appearance,
    theme: String,
    density: UiDensity,
    font_size: f32,
    auto_reconnect: bool,
    copy_on_select: bool,
    #[serde(default)]
    auto_log_remote: bool,
    #[serde(default = "default_true")]
    confirm_multiline_paste: bool,
    scroll_speed: f32,
    #[serde(default = "default_terminal_scroll_speed")]
    terminal_scroll_speed: f32,
    vault_ttl_secs: u64,
    sidebar_visible: bool,
    #[serde(default = "default_ssh_engine")]
    ssh_engine: String,
    #[serde(default = "default_keepalive_secs")]
    ssh_keepalive_secs: u16,
    #[serde(default = "default_connect_timeout_secs")]
    ssh_connect_timeout_secs: u16,
    #[serde(default)]
    highlight_rules: Option<Vec<(String, [u8; 3], bool)>>,
    #[serde(default)]
    highlight: Option<bool>,
    #[serde(default = "default_true")]
    smart_cli_highlight: bool,
    #[serde(default)]
    show_timestamps: bool,
    #[serde(default = "default_true")]
    live_alerts_enabled: bool,
    #[serde(default = "cli_intel::default_alert_triggers")]
    alert_triggers: Vec<String>,
    #[serde(default)]
    netbox_url: String,
    #[serde(default)]
    netbox_allow_http: bool,
    #[serde(default)]
    netbox_default_user: String,
    #[serde(default)]
    netbox_default_cred: String,
    #[serde(default)]
    sftp_download_dir: String,
    #[serde(default = "default_true")]
    clean_audit_logs: bool,
    #[serde(default = "default_true")]
    audit_log_timestamps: bool,
    #[serde(default)]
    anti_idle_secs: u16,
    #[serde(default)]
    paste_pace: session_stability::PastePace,
    #[serde(default, rename = "show_macro_bar")]
    show_button_bar: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            terminal_appearance: appearance::Appearance::default(),
            theme: THEME_NAMES[0].into(),
            density: UiDensity::Compact,
            font_size: DEFAULT_TERM_FONT,
            auto_reconnect: false,
            copy_on_select: false,
            auto_log_remote: false,
            confirm_multiline_paste: true,
            scroll_speed: DEFAULT_SCROLL_SPEED,
            terminal_scroll_speed: DEFAULT_TERMINAL_SCROLL_SPEED,
            vault_ttl_secs: DEFAULT_VAULT_TTL_SECS,
            sidebar_visible: true,
            ssh_engine: default_ssh_engine(),
            ssh_keepalive_secs: default_keepalive_secs(),
            ssh_connect_timeout_secs: default_connect_timeout_secs(),
            highlight_rules: None,
            highlight: None,
            smart_cli_highlight: true,
            show_timestamps: false,
            live_alerts_enabled: true,
            alert_triggers: cli_intel::default_alert_triggers(),
            netbox_url: String::new(),
            netbox_allow_http: false,
            netbox_default_user: String::new(),
            netbox_default_cred: String::new(),
            sftp_download_dir: String::new(),
            clean_audit_logs: true,
            audit_log_timestamps: true,
            anti_idle_secs: 0,
            paste_pace: session_stability::PastePace::RouterSafe,
            show_button_bar: false,
        }
    }
}

#[derive(Clone)]
struct FolderPick {
    index: usize,
    name: String,
    filter: String,
}

struct CredEditorState {
    original: Option<String>,
    name: String,
    username: String,
    kind: String,
    tags: String,
    secret: String,
    reveal: bool,
    error: Option<String>,
}

impl CredEditorState {
    fn new() -> Self {
        Self {
            original: None,
            name: String::new(),
            username: String::new(),
            kind: "password".into(),
            tags: String::new(),
            secret: String::new(),
            reveal: false,
            error: None,
        }
    }

    fn from_record(record: &opsterm_core::domain::CredentialRecord) -> Self {
        Self {
            original: Some(record.name.clone()),
            name: record.name.clone(),
            username: record.username.clone().unwrap_or_default(),
            kind: record.kind.clone(),
            tags: record.tags.join(" "),
            secret: String::new(),
            reveal: false,
            error: None,
        }
    }
}

struct App {
    db: Database,
    context: Option<egui::Context>,
    styled_theme: Option<usize>,
    styled_density: Option<UiDensity>,
    devices: Vec<SavedSession>,
    device_indices: Vec<usize>,
    applied_filter: String,
    sidebar_tab: SidebarTab,
    protocol_filter: ProtocolFilter,
    recent_connections: Vec<RecentConnection>,
    composer_open: bool,
    command_history: Vec<String>,
    command_history_cursor: Option<usize>,
    runtime_rss_mib: usize,
    last_memory_check: Instant,
    heap_trim_at: Option<Instant>,
    last_bell: Option<Instant>,
    last_flash: String,
    flash_until: Instant,
    sessions: Vec<Session>,
    active: usize,
    terminal_focus: Option<u64>,
    close_confirmation: close_confirmation::Confirmation,
    allow_close: bool,
    close_input_blocked: bool,
    close_blocked_frame: Option<u64>,
    quick: String,
    command: String,
    font_size: f32,
    fonts_ready: bool,
    terminal_fonts: Vec<appearance::FontOption>,
    scratch: Vec<String>,
    scratch_input: String,
    show_scratch: bool,
    show_sidebar: bool,
    highlight: bool,
    broadcast: bool,
    sync_input: bool,
    paste_confirm: Option<PasteConfirmState>,
    sessions_filter: String,
    commands: Vec<Command>,
    editor: Option<EditorState>,
    import_open: bool,
    import_text: String,
    import_msg: String,
    export_open: bool,
    export_password: String,
    export_confirm: String,
    export_include_secrets: bool,
    export_msg: Option<String>,
    export_error: Option<String>,
    search: String,
    search_open: bool,
    search_focus: bool,
    search_case: bool,
    search_regex: bool,
    search_cursor: usize,
    search_active_line: Option<i32>,
    tunnels: TunnelManager,
    show_tunnels: bool,
    t_kind: String,
    t_bind: String,
    t_bind_port: u16,
    t_dest: String,
    t_dest_port: u16,
    t_session: usize,
    show_sftp: bool,
    sftp_session: usize,
    sftp_path: String,
    sftp_entries: Vec<SftpEntry>,
    sftp_location: Option<(String, String)>,
    sftp_msg: String,
    sftp_pending: Option<remote_files::Pending>,
    pending_connections: Vec<connections::Pending>,
    queued_connections: VecDeque<connections::Queued>,
    sftp_new: String,
    sftp_upload_path: String,
    sftp_rename: Option<SftpRenameState>,
    split: bool,
    split_dir: SplitDirection,
    /// Session ids shown in the (left/top, right/bottom) split panes. Stored by
    /// id so focusing a pane never reorders the layout.
    split_panes: Option<(u64, u64)>,
    /// Sessions drawn in a split/grid pane last frame; their output is on
    /// screen, so it must not raise an "unseen activity" dot on the tab.
    visible_session_ids: HashSet<u64>,
    search_cache: Option<SearchCache>,
    grid: bool,
    auto_reconnect: bool,
    hl_rules: Vec<(String, [u8; 3], bool)>,
    show_hl: bool,
    hl_new: String,
    hl_color: [u8; 3],
    theme_idx: usize,
    runners: Vec<Runner>,
    pump_cursor: usize,
    show_runbooks: bool,
    runbooks: Vec<Runbook>,
    show_command_library: bool,
    cl_id: Option<String>,
    cl_name: String,
    cl_content: String,
    cl_vendor: String,
    cl_tags: String,
    cl_execute_mode: String,
    cl_risk_level: String,
    cl_filter: String,
    cl_msg: String,
    command_bar_filter: String,
    template_prompt: Option<TemplatePromptState>,
    risk_confirm: Option<RiskConfirmState>,
    rb_id: Option<String>,
    rb_name: String,
    rb_script: String,
    rb_msg: String,
    show_toolbox: bool,
    toolbox_tab: net_tools::ToolTab,
    sub_ip: String,
    sub_prefix: u32,
    sub_split_prefix: u32,
    sub6_ip: String,
    sub6_prefix: u32,
    iso_area: String,
    iso_loopback: String,
    iso_nsel: String,
    iso_decode_input: String,
    tcp_host: String,
    tcp_ports: String,
    tcp_timeout_ms: u64,
    tcp_out: String,
    tcp_rx: Option<Receiver<String>>,
    ping_host: String,
    ping_count: u32,
    ping_out: String,
    ping_rx: Option<Receiver<String>>,
    trace_host: String,
    trace_out: String,
    trace_rx: Option<Receiver<String>>,
    dns_host: String,
    dns_out: String,
    dns_rx: Option<Receiver<String>>,
    logs_viewer: LogsViewerState,
    restore_backup: RestoreBackupState,
    command_palette: Option<command_palette::CommandPaletteState>,
    settings_tab: SettingsTab,
    flash: String,
    show_targets: bool,
    show_help: bool,
    dev_filter: String,
    split_ratio: f32,
    vendor_idx: usize,
    show_ws: bool,
    workspaces: Vec<Workspace>,
    ws_name: String,
    ws_msg: String,
    folders: Vec<Folder>,
    folder_editor: Option<FolderEditorState>,
    folder_delete: Option<Folder>,
    device_delete: Option<SavedSession>,
    updater: update::Updater,
    ui_settings: UiSettings,
    scroll_speed: f32,
    terminal_scroll_speed: f32,
    applied_scroll_speed: f32,
    ui_watchdog: Option<responsiveness::Monitor>,
    show_settings: bool,
    show_sessions: bool,
    remote_consoles: Option<std::sync::mpsc::Receiver<single_instance::ConsoleRequest>>,
    remote_wake: repaint::Wake,
    show_credentials: bool,
    vault: Option<opsterm_core::vault::Vault>,
    vault_prompt: bool,
    vault_password: String,
    vault_new_password: String,
    vault_new_confirm: String,
    vault_error: Option<String>,
    vault_msg: Option<String>,
    vault_ttl_secs: u64,
    vault_import_keyring: bool,
    pending_vault_connect: Option<SavedSession>,
    cred_editor: Option<CredEditorState>,
    cred_delete: Option<String>,
    folder_pick: Option<FolderPick>,
    connect_palette: Option<ConnectPalette>,
    tab_x: HashMap<u64, f32>,
    last_scrolled_tab: Option<u64>,
    tab_rename: Option<TabRenameState>,
    toast: Option<(String, Instant)>,
    smart_cli_highlight: bool,
    show_timestamps: bool,
    live_alerts_enabled: bool,
    alert_triggers: Vec<String>,
    alert_new_trigger: String,
    diff_window: noc_diff::DiffWindowState,
    hint_mode: Option<cli_intel::HintModeState>,
    host_key_prompt: Option<ssh_trust::HostKeyPromptState>,
    known_hosts_mgr: ssh_trust::KnownHostsManagerState,
    ssh_config_import: ssh_trust::SshConfigImportState,
    netbox_sync: netbox_sync::NetboxSyncState,
    batch_audit: batch_audit::BatchAuditState,
    noc_triage: noc_triage::NocTriageState,
    log_analyzer: log_analyzer::LogAnalyzerState,
    sp_calc: net_tools::SpCalcState,
    sftp_transfers: remote_files::TransferQueue,
    sftp_editor: Option<remote_files::RemoteFileEditor>,
    active_paced_paste: Option<session_stability::PacedPasteJob>,
    recoverable_snapshot: Option<session_stability::CrashRecoverySnapshot>,
    last_snapshot_hash: u64,
    show_button_bar: bool,
}

fn truncate_label(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        value.to_string()
    } else {
        format!("{}…", value.chars().take(max).collect::<String>())
    }
}

fn animate_tab_x(current: f32, target: f32, dt: f32) -> f32 {
    let delta = target - current;
    if delta.abs() <= 0.5 {
        return target;
    }
    current + delta * (1.0 - (-dt * 22.0).exp())
}

fn normalize_search(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect()
}

struct ConnectPalette {
    filter: String,
    selected: usize,
    focus: bool,
}

struct TabRenameState {
    id: u64,
    value: String,
    focus: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum ConnectAction {
    Local,
    Device(usize),
    Quick,
    QuickSerial(SerialSpec),
}

struct ConnectItem {
    label: String,
    detail: String,
    action: ConnectAction,
}

struct FolderEditorState {
    id: Option<String>,
    parent_id: Option<String>,
    name: String,
    error: Option<String>,
}

impl FolderEditorState {
    fn new(parent_id: Option<String>) -> Self {
        Self {
            id: None,
            parent_id,
            name: String::new(),
            error: None,
        }
    }

    fn rename(folder: &Folder) -> Self {
        Self {
            id: Some(folder.id.clone()),
            parent_id: folder.parent_id.clone(),
            name: folder.name.clone(),
            error: None,
        }
    }
}

impl App {
    fn new(db: Database) -> Self {
        let mut app = App {
            db,
            context: None,
            styled_theme: None,
            styled_density: None,
            devices: Vec::new(),
            device_indices: Vec::new(),
            applied_filter: String::new(),
            sidebar_tab: SidebarTab::All,
            protocol_filter: ProtocolFilter::All,
            recent_connections: Vec::new(),
            composer_open: false,
            command_history: Vec::new(),
            command_history_cursor: None,
            runtime_rss_mib: 0,
            last_memory_check: Instant::now(),
            heap_trim_at: Some(Instant::now() + Duration::from_secs(2)),
            last_bell: None,
            last_flash: String::new(),
            flash_until: Instant::now(),
            sessions: Vec::new(),
            active: 0,
            terminal_focus: None,
            close_confirmation: close_confirmation::Confirmation::default(),
            allow_close: false,
            close_input_blocked: false,
            close_blocked_frame: None,
            quick: String::new(),
            command: String::new(),
            font_size: DEFAULT_TERM_FONT,
            fonts_ready: false,
            terminal_fonts: appearance::font_options(),
            scratch: load_scratch(),
            scratch_input: String::new(),
            show_scratch: false,
            show_sidebar: true,
            highlight: true,
            broadcast: false,
            sync_input: false,
            paste_confirm: None,
            sessions_filter: String::new(),
            commands: Vec::new(),
            editor: None,
            import_open: false,
            import_text: String::new(),
            import_msg: String::new(),
            export_open: false,
            export_password: String::new(),
            export_confirm: String::new(),
            export_include_secrets: true,
            export_msg: None,
            export_error: None,
            search: String::new(),
            search_open: false,
            search_focus: false,
            search_case: false,
            search_regex: false,
            search_cursor: 0,
            search_active_line: None,
            tunnels: TunnelManager::new(),
            show_tunnels: false,
            t_kind: "local".into(),
            t_bind: "127.0.0.1".into(),
            t_bind_port: 8080,
            t_dest: String::new(),
            t_dest_port: 80,
            t_session: 0,
            show_sftp: false,
            sftp_session: 0,
            sftp_path: "/".into(),
            sftp_entries: Vec::new(),
            sftp_location: None,
            sftp_msg: String::new(),
            sftp_pending: None,
            pending_connections: Vec::new(),
            queued_connections: VecDeque::new(),
            sftp_new: String::new(),
            sftp_upload_path: String::new(),
            sftp_rename: None,
            split: false,
            split_dir: SplitDirection::Vertical,
            split_panes: None,
            visible_session_ids: HashSet::new(),
            search_cache: None,
            grid: false,
            auto_reconnect: false,
            hl_rules: vec![
                ("down".into(), [224, 108, 117], true),
                ("error".into(), [224, 108, 117], true),
                ("failed".into(), [224, 108, 117], true),
                ("denied".into(), [224, 108, 117], true),
                ("invalid".into(), [224, 108, 117], true),
                ("warning".into(), [229, 192, 123], true),
                ("up".into(), [152, 195, 121], true),
                ("bgp".into(), [110, 139, 255], true),
                ("ospf".into(), [110, 139, 255], true),
                ("isis".into(), [110, 139, 255], true),
                ("evpn".into(), [110, 139, 255], true),
            ],
            show_hl: false,
            hl_new: String::new(),
            hl_color: [229, 192, 123],
            theme_idx: 0,
            runners: Vec::new(),
            pump_cursor: 0,
            show_runbooks: false,
            runbooks: Vec::new(),
            show_command_library: false,
            cl_id: None,
            cl_name: String::new(),
            cl_content: String::new(),
            cl_vendor: String::new(),
            cl_tags: String::new(),
            cl_execute_mode: "send".into(),
            cl_risk_level: "low".into(),
            cl_filter: String::new(),
            cl_msg: String::new(),
            command_bar_filter: String::new(),
            template_prompt: None,
            risk_confirm: None,
            rb_id: None,
            rb_name: String::new(),
            rb_script: String::new(),
            rb_msg: String::new(),
            show_toolbox: false,
            toolbox_tab: net_tools::ToolTab::SubnetV4,
            sub_ip: "10.255.0.1".into(),
            sub_prefix: 24,
            sub_split_prefix: 26,
            sub6_ip: "2001:db8:abcd::1".into(),
            sub6_prefix: 48,
            iso_area: "49.0001".into(),
            iso_loopback: "10.255.0.1".into(),
            iso_nsel: "00".into(),
            iso_decode_input: "49.0001.0102.5500.0001.00".into(),
            tcp_host: String::new(),
            tcp_ports: "22, 23, 80, 179, 443, 830".into(),
            tcp_timeout_ms: 1500,
            tcp_out: String::new(),
            tcp_rx: None,
            ping_host: String::new(),
            ping_count: 4,
            ping_out: String::new(),
            ping_rx: None,
            trace_host: String::new(),
            trace_out: String::new(),
            trace_rx: None,
            dns_host: String::new(),
            dns_out: String::new(),
            dns_rx: None,
            logs_viewer: LogsViewerState::default(),
            restore_backup: RestoreBackupState::default(),
            command_palette: None,
            settings_tab: SettingsTab::Appearance,
            flash: String::new(),
            show_targets: false,
            show_help: false,
            dev_filter: String::new(),
            split_ratio: 0.5,
            vendor_idx: 0,
            show_ws: false,
            workspaces: Vec::new(),
            ws_name: String::new(),
            ws_msg: String::new(),
            folders: Vec::new(),
            folder_editor: None,
            folder_delete: None,
            device_delete: None,
            updater: update::Updater::new(),
            ui_settings: UiSettings::default(),
            scroll_speed: DEFAULT_SCROLL_SPEED,
            terminal_scroll_speed: DEFAULT_TERMINAL_SCROLL_SPEED,
            applied_scroll_speed: 0.0,
            ui_watchdog: None,
            show_settings: false,
            show_sessions: false,
            remote_consoles: None,
            remote_wake: repaint::Wake::default(),
            show_credentials: false,
            vault: None,
            vault_prompt: false,
            vault_password: String::new(),
            vault_new_password: String::new(),
            vault_new_confirm: String::new(),
            vault_error: None,
            vault_msg: None,
            vault_ttl_secs: DEFAULT_VAULT_TTL_SECS,
            vault_import_keyring: true,
            pending_vault_connect: None,
            cred_editor: None,
            cred_delete: None,
            folder_pick: None,
            connect_palette: None,
            tab_x: HashMap::new(),
            last_scrolled_tab: None,
            tab_rename: None,
            toast: None,
            smart_cli_highlight: true,
            show_timestamps: false,
            live_alerts_enabled: true,
            alert_triggers: cli_intel::default_alert_triggers(),
            alert_new_trigger: String::new(),
            diff_window: noc_diff::DiffWindowState::default(),
            hint_mode: None,
            host_key_prompt: None,
            known_hosts_mgr: ssh_trust::KnownHostsManagerState::default(),
            ssh_config_import: ssh_trust::SshConfigImportState::default(),
            netbox_sync: netbox_sync::NetboxSyncState::default(),
            batch_audit: batch_audit::BatchAuditState::default(),
            noc_triage: noc_triage::NocTriageState::default(),
            log_analyzer: log_analyzer::LogAnalyzerState::default(),
            sp_calc: net_tools::SpCalcState::default(),
            sftp_transfers: remote_files::TransferQueue::default(),
            sftp_editor: None,
            active_paced_paste: None,
            recoverable_snapshot: None,
            last_snapshot_hash: 0,
            show_button_bar: false,
        };
        app.commands = app.db.list_commands().unwrap_or_default();
        app.refresh_folders();
        app.refresh_devices();
        app.refresh_recent();
        app.load_ui_settings();
        app
    }

    fn load_ui_settings(&mut self) {
        let settings = self
            .db
            .load_named_setting::<UiSettings>("ui.egui")
            .ok()
            .flatten()
            .unwrap_or_default();
        self.font_size = settings.font_size.clamp(10.0, 30.0);
        self.auto_reconnect = settings.auto_reconnect;
        self.scroll_speed = settings.scroll_speed.clamp(40.0, 200.0);
        self.terminal_scroll_speed = settings.terminal_scroll_speed.clamp(40.0, 320.0);
        self.theme_idx = theme_index(&settings.theme);
        set_theme(theme_for(self.theme_idx));
        set_density(settings.density);
        self.vault_ttl_secs = settings.vault_ttl_secs.max(60);
        self.show_sidebar = settings.sidebar_visible;
        if let Some(rules) = &settings.highlight_rules {
            self.hl_rules.clone_from(rules);
        }
        if let Some(highlight) = settings.highlight {
            self.highlight = highlight;
        }
        self.smart_cli_highlight = settings.smart_cli_highlight;
        self.show_timestamps = settings.show_timestamps;
        self.live_alerts_enabled = settings.live_alerts_enabled;
        if !settings.alert_triggers.is_empty() {
            self.alert_triggers.clone_from(&settings.alert_triggers);
        }
        self.netbox_sync.base_url.clone_from(&settings.netbox_url);
        self.netbox_sync.allow_http_private = settings.netbox_allow_http;
        self.netbox_sync
            .default_username
            .clone_from(&settings.netbox_default_user);
        self.netbox_sync
            .default_credential_ref
            .clone_from(&settings.netbox_default_cred);
        if !settings.sftp_download_dir.trim().is_empty() {
            self.sftp_transfers
                .download_dir
                .clone_from(&settings.sftp_download_dir);
        }
        self.show_button_bar = settings.show_button_bar;
        self.recoverable_snapshot = self
            .db
            .load_named_setting::<session_stability::CrashRecoverySnapshot>(
                session_stability::CRASH_RECOVERY_SETTING_KEY,
            )
            .ok()
            .flatten()
            .filter(|snap| snap.is_restorable());
        self.ui_settings = settings;
        self.ui_settings
            .terminal_appearance
            .normalize(&self.terminal_fonts);
        self.ui_settings.theme = theme_name(self.theme_idx).into();
        let path = vault::default_path();
        if vault::is_initialized_at(&path) {
            match Vault::resume(&path) {
                Ok(Some(unlocked)) => {
                    self.vault_ttl_secs = unlocked.ttl_secs();
                    self.vault = Some(unlocked);
                }
                Ok(None) | Err(_) => {
                    self.vault_prompt = true;
                }
            }
        }
    }

    fn save_ui_settings(&mut self) {
        self.ui_settings.theme = theme_name(self.theme_idx).into();
        self.ui_settings.font_size = self.font_size;
        self.ui_settings.auto_reconnect = self.auto_reconnect;
        self.ui_settings.scroll_speed = self.scroll_speed;
        self.ui_settings.terminal_scroll_speed = self.terminal_scroll_speed;
        self.ui_settings.vault_ttl_secs = self.vault_ttl_secs;
        self.ui_settings.sidebar_visible = self.show_sidebar;
        self.ui_settings.highlight_rules = Some(self.hl_rules.clone());
        self.ui_settings.highlight = Some(self.highlight);
        self.ui_settings.smart_cli_highlight = self.smart_cli_highlight;
        self.ui_settings.show_timestamps = self.show_timestamps;
        self.ui_settings.live_alerts_enabled = self.live_alerts_enabled;
        self.ui_settings.alert_triggers = self.alert_triggers.clone();
        self.ui_settings.netbox_url = self.netbox_sync.base_url.clone();
        self.ui_settings.netbox_allow_http = self.netbox_sync.allow_http_private;
        self.ui_settings.netbox_default_user = self.netbox_sync.default_username.clone();
        self.ui_settings.netbox_default_cred = self.netbox_sync.default_credential_ref.clone();
        self.ui_settings.sftp_download_dir = self.sftp_transfers.download_dir.clone();
        self.ui_settings.show_button_bar = self.show_button_bar;
        let _ = self.db.save_named_setting("ui.egui", &self.ui_settings);
    }

    fn copy_to_clipboard(&mut self, ctx: &egui::Context, text: String) {
        if text.is_empty() {
            return;
        }
        ctx.copy_text(text);
        self.toast = Some(("Copied to clipboard".into(), Instant::now()));
    }

    fn check_vault_expiry(&mut self) {
        if self.vault.as_ref().is_some_and(|vault| vault.is_expired()) {
            self.lock_vault();
            self.vault_msg = Some("Vault locked (session expired)".into());
            self.toast = Some(("Vault locked (session expired)".into(), Instant::now()));
        }
    }

    fn lock_vault(&mut self) {
        if let Some(mut vault) = self.vault.take() {
            vault.lock();
        }
        self.cred_editor = None;
        self.vault_msg = Some("Vault locked".into());
    }

    fn try_unlock_vault(&mut self) {
        let path = vault::default_path();
        match Vault::unlock(&path, &self.vault_password) {
            Ok(unlocked) => {
                self.vault_ttl_secs = unlocked.ttl_secs();
                self.vault = Some(unlocked);
                self.vault_password.clear();
                self.vault_error = None;
                self.vault_msg = Some("Vault unlocked".into());
                self.vault_prompt = false;
                if let Some(saved) = self.pending_vault_connect.take() {
                    self.open_saved_new(&saved);
                }
            }
            Err(error) => self.vault_error = Some(error.to_string()),
        }
    }

    fn create_vault(&mut self) {
        if self.vault_new_password != self.vault_new_confirm {
            self.vault_error = Some("Master password confirmation does not match".into());
            return;
        }
        let path = vault::default_path();
        match Vault::create(&path, &self.vault_new_password, self.vault_ttl_secs) {
            Ok(mut unlocked) => {
                self.vault_ttl_secs = unlocked.ttl_secs();
                let imported = if self.vault_import_keyring {
                    let names: Vec<String> = self
                        .db
                        .list_credentials()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|record| record.name)
                        .collect();
                    let (imported, failed) =
                        opsterm_core::credential::import_keyring_into(&mut unlocked, &names);
                    Some((imported, failed))
                } else {
                    None
                };
                self.vault = Some(unlocked);
                self.vault_new_password.clear();
                self.vault_new_confirm.clear();
                self.vault_error = None;
                self.vault_msg = Some(match imported {
                    Some((imported, 0)) => {
                        format!("Vault created · imported {imported} credential(s)")
                    }
                    Some((imported, failed)) => format!(
                        "Vault created · imported {imported} credential(s), {failed} without an OS keyring secret"
                    ),
                    None => "Vault created · keyring credentials left untouched".into(),
                });
                self.toast = Some(("Vault created".into(), Instant::now()));
                self.save_ui_settings();
                if let Some(saved) = self.pending_vault_connect.take() {
                    self.open_saved_new(&saved);
                }
            }
            Err(error) => self.vault_error = Some(error.to_string()),
        }
    }

    fn import_credentials(&mut self) {
        let names: Vec<String> = self
            .db
            .list_credentials()
            .unwrap_or_default()
            .into_iter()
            .map(|record| record.name)
            .collect();
        if let Some(unlocked) = self.vault.as_mut() {
            let (imported, failed) =
                opsterm_core::credential::import_keyring_into(unlocked, &names);
            self.vault_msg = Some(if failed == 0 {
                format!("Imported {imported} credential(s) from the OS keyring")
            } else {
                format!("Imported {imported} credential(s); {failed} had no keyring secret")
            });
        }
    }

    fn change_master_password(&mut self) {
        if self.vault_new_password != self.vault_new_confirm {
            self.vault_error = Some("New password confirmation does not match".into());
            return;
        }
        let result = self
            .vault
            .as_mut()
            .map(|unlocked| unlocked.change_password(&self.vault_new_password));
        match result {
            Some(Ok(())) => {
                self.vault_new_password.clear();
                self.vault_new_confirm.clear();
                self.vault_error = None;
                self.vault_msg = Some("Master password updated".into());
                self.toast = Some(("Master password updated".into(), Instant::now()));
            }
            Some(Err(error)) => self.vault_error = Some(error.to_string()),
            None => self.vault_error = Some("Vault is locked".into()),
        }
    }

    fn vault_panel(&mut self, ui: &mut egui::Ui) {
        let initialized = vault::is_initialized();
        if self.vault.is_some() {
            let until = self.vault.as_ref().and_then(|vault| vault.unlock_until());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Vault unlocked").strong().color(ok()));
                if let Some(until) = until {
                    ui.label(
                        egui::RichText::new(format!(
                            "until {}",
                            until.format("%Y-%m-%d %H:%M UTC")
                        ))
                        .small()
                        .color(muted()),
                    );
                }
            });
            ui.horizontal(|ui| {
                ui.label("Stay unlocked for");
                let mut ttl = self.vault_ttl_secs;
                egui::ComboBox::from_id_salt("vault-ttl")
                    .selected_text(ttl_label(ttl))
                    .show_ui(ui, |ui| {
                        for choice in vault::TTL_CHOICES {
                            ui.selectable_value(&mut ttl, choice, ttl_label(choice));
                        }
                    });
                if ttl != self.vault_ttl_secs {
                    self.vault_ttl_secs = ttl;
                    if let Some(unlocked) = self.vault.as_mut() {
                        unlocked.set_ttl(ttl);
                    }
                    self.save_ui_settings();
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Lock now").clicked() {
                    self.lock_vault();
                }
                if ui.button("Import from OS keyring").clicked() {
                    self.import_credentials();
                }
            });
            ui.collapsing("Change master password", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.vault_new_password)
                        .password(true)
                        .hint_text("New master password")
                        .desired_width(260.0),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.vault_new_confirm)
                        .password(true)
                        .hint_text("Confirm new master password")
                        .desired_width(260.0),
                );
                if ui.button("Change password").clicked() {
                    self.change_master_password();
                }
            });
        } else if initialized {
            ui.label(egui::RichText::new("Vault locked").strong().color(accent()));
            ui.horizontal(|ui| {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.vault_password)
                        .password(true)
                        .hint_text("Master password")
                        .desired_width(240.0),
                );
                let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button("Unlock").clicked() || enter {
                    self.try_unlock_vault();
                }
            });
        } else {
            ui.label(
                "No credential vault yet. Create one to encrypt credentials with a master password. Existing keyring secrets are imported and removed from the OS keyring.",
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.vault_new_password)
                    .password(true)
                    .hint_text("Master password (min. 8 characters)")
                    .desired_width(280.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.vault_new_confirm)
                    .password(true)
                    .hint_text("Confirm master password")
                    .desired_width(280.0),
            );
            ui.horizontal(|ui| {
                ui.label("Auto-lock after");
                let mut ttl = self.vault_ttl_secs;
                egui::ComboBox::from_id_salt("vault-create-ttl")
                    .selected_text(ttl_label(ttl))
                    .show_ui(ui, |ui| {
                        for choice in vault::TTL_CHOICES {
                            ui.selectable_value(&mut ttl, choice, ttl_label(choice));
                        }
                    });
                self.vault_ttl_secs = ttl;
            });
            ui.checkbox(
                &mut self.vault_import_keyring,
                "Import existing credentials and remove their OS keyring copies",
            );
            ui.label(
                egui::RichText::new(
                    "No recovery: if you forget the master password, stored secrets cannot be recovered.",
                )
                .small()
                .color(Color32::from_rgb(229, 192, 123)),
            );
            if ui.button("Create vault").clicked() {
                self.create_vault();
            }
        }
        if let Some(error) = &self.vault_error {
            ui.colored_label(Color32::from_rgb(224, 108, 117), error);
        }
        if let Some(message) = &self.vault_msg {
            ui.colored_label(ok(), message);
        }
    }

    fn install_selected_fonts(&mut self, ctx: &egui::Context) {
        let path = self
            .terminal_fonts
            .iter()
            .find(|choice| choice.font == self.ui_settings.terminal_appearance.font)
            .and_then(|choice| choice.path.as_deref());
        install_fonts(ctx, path);
        self.fonts_ready = true;
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .vscroll(true)
            .constrain_to(ctx.content_rect())
            .max_height((ctx.content_rect().height() - 72.0).max(200.0))
            .default_width(540.0)
            .show(ctx, |ui| {
                let mut changed = false;
                segmented_tabs(
                    ui,
                    &mut self.settings_tab,
                    &[
                        (SettingsTab::Appearance, "Appearance"),
                        (SettingsTab::Terminal, "Terminal"),
                        (SettingsTab::Network, "SSH & Network"),
                        (SettingsTab::Vault, "Vault & Backup"),
                    ],
                );
                ui.add_space(6.0);
                match self.settings_tab {
                    SettingsTab::Appearance => {
                        section_header(ui, "Interface");
                        form_grid("settings-ui-grid", ui, |ui| {
                            ui.label("UI theme");
                            egui::ComboBox::from_id_salt("settings-theme")
                                .selected_text(theme_name(self.theme_idx))
                                .width(200.0)
                                .show_ui(ui, |ui| {
                                    for (index, name) in THEME_NAMES.iter().enumerate() {
                                        if ui
                                            .selectable_value(&mut self.theme_idx, index, *name)
                                            .changed()
                                        {
                                            set_theme(theme_for(index));
                                            changed = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label("UI density");
                            let mut cur_density = self.ui_settings.density;
                            if segmented_tabs(
                                ui,
                                &mut cur_density,
                                &[
                                    (UiDensity::Compact, "Compact (Pro)"),
                                    (UiDensity::Standard, "Standard"),
                                ],
                            ) {
                                self.ui_settings.density = cur_density;
                                set_density(cur_density);
                                changed = true;
                            }
                            ui.end_row();
                        });
                        ui.add_space(4.0);
                        ui.separator();
                        section_header(ui, "Terminal typography & palette");
                        let old_font_size = self.font_size;
                        let (appearance_changed, font_changed) =
                            self.ui_settings.terminal_appearance.controls(
                                ui,
                                &self.terminal_fonts,
                                &mut self.font_size,
                                bg(),
                                text_c(),
                            );
                        changed |= appearance_changed;
                        if font_changed {
                            self.install_selected_fonts(ctx);
                            ctx.request_repaint();
                        }
                        if font_changed || old_font_size != self.font_size {
                            for session in &mut self.sessions {
                                session.scroll_pixels = 0.0;
                            }
                        }
                    }
                    SettingsTab::Terminal => {
                        section_header(ui, "Interaction");
                        changed |= ui
                            .checkbox(
                                &mut self.ui_settings.copy_on_select,
                                "Copy selection to clipboard automatically",
                            )
                            .changed();
                        changed |= ui
                            .checkbox(&mut self.highlight, "Enable output keyword highlighting")
                            .changed();
                        changed |= ui
                            .checkbox(&mut self.auto_reconnect, "Auto-reconnect dropped sessions")
                            .changed();
                        changed |= ui
                            .checkbox(
                                &mut self.ui_settings.auto_log_remote,
                                "Auto-start session logging for new SSH / Telnet / Serial tabs",
                            )
                            .changed();
                        changed |= ui
                            .checkbox(
                                &mut self.ui_settings.confirm_multiline_paste,
                                "Confirm before pasting multi-line text into remote terminals",
                            )
                            .changed();
                        changed |= ui
                            .checkbox(
                                &mut self.ui_settings.clean_audit_logs,
                                "Clean plain-text audit logs (strip ANSI codes, backspaces & --More--)",
                            )
                            .changed();
                        changed |= ui
                            .checkbox(
                                &mut self.ui_settings.audit_log_timestamps,
                                "Prefix session audit log lines with [YYYY-MM-DD HH:MM:SS]",
                            )
                            .changed();
                        if ui
                            .checkbox(
                                &mut self.show_button_bar,
                                "Show context-aware Quick Macro Button Bar",
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        section_header(ui, "Scrolling");
                        form_grid("settings-scroll-grid", ui, |ui| {
                            ui.label("List / sidebar speed");
                            changed |= ui
                                .add(egui::Slider::new(&mut self.scroll_speed, 40.0..=200.0))
                                .changed();
                            ui.end_row();
                            ui.label("Terminal scroll speed");
                            changed |= ui
                                .add(egui::Slider::new(
                                    &mut self.terminal_scroll_speed,
                                    40.0..=320.0,
                                ))
                                .changed();
                            ui.end_row();
                        });
                        ui.label(
                            egui::RichText::new(
                                "Scroll speed applies immediately (higher is faster, smooth 60 fps).",
                            )
                            .small()
                            .color(muted()),
                        );
                    }
                    SettingsTab::Network => {
                        section_header(ui, "SSH defaults");
                        form_grid("settings-ssh-grid", ui, |ui| {
                            ui.label("SSH engine");
                            egui::ComboBox::from_id_salt("settings-ssh-engine")
                                .selected_text(if self.ui_settings.ssh_engine == "native" {
                                    "Native Rust (russh)"
                                } else {
                                    "OpenSSH subprocess (default)"
                                })
                                .width(220.0)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_value(
                                            &mut self.ui_settings.ssh_engine,
                                            "openssh".into(),
                                            "OpenSSH subprocess (default)",
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                    if ui
                                        .selectable_value(
                                            &mut self.ui_settings.ssh_engine,
                                            "native".into(),
                                            "Native Rust (russh)",
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                });
                            ui.end_row();

                            ui.label("ServerAliveInterval");
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.ui_settings.ssh_keepalive_secs)
                                        .range(0..=600)
                                        .suffix(" s"),
                                )
                                .changed();
                            ui.end_row();

                            ui.label("ConnectTimeout");
                            changed |= ui
                                .add(
                                    egui::DragValue::new(
                                        &mut self.ui_settings.ssh_connect_timeout_secs,
                                    )
                                    .range(3..=120)
                                    .suffix(" s"),
                                )
                                .changed();
                            ui.end_row();

                            ui.label("Telnet/Serial anti-idle");
                            changed |= ui
                                .add(
                                    egui::DragValue::new(&mut self.ui_settings.anti_idle_secs)
                                        .range(0..=600)
                                        .suffix(" s (0=off)"),
                                )
                                .on_hover_text("Send periodic NUL keepalive byte to prevent OLT/switch VTY idle disconnect")
                                .changed();
                            ui.end_row();
                        });
                        ui.label(
                            egui::RichText::new(
                                "Host key verification is always enforced (StrictHostKeyChecking never disabled).",
                            )
                            .small()
                            .color(muted()),
                        );
                    }
                    SettingsTab::Vault => {
                        section_header(ui, "Credential vault");
                        self.vault_panel(ui);
                        ui.add_space(6.0);
                        ui.separator();
                        section_header(ui, "Backup & inventory portability");
                        ui.horizontal(|ui| {
                            if ui.compact("Export encrypted backup…").clicked() {
                                self.export_open = true;
                                self.export_error = None;
                                self.export_msg = None;
                                self.export_password.clear();
                                self.export_confirm.clear();
                            }
                            if ui.compact("Restore backup…").clicked() {
                                self.restore_backup.open = true;
                                self.restore_backup.error = None;
                                self.restore_backup.msg = None;
                            }
                            if ui.compact("Export CSV").clicked() {
                                self.export_devices_csv();
                            }
                        });
                    }
                }
                if changed {
                    self.save_ui_settings();
                }
            });
        if !open {
            self.show_settings = false;
        }
    }

    fn command_palette_window(&mut self, ctx: &egui::Context) {
        let Some(mut palette) = self.command_palette.take() else {
            return;
        };
        let mut close = false;
        let mut chosen = None;
        let (down, up, enter, escape) = ctx.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        let mut moved = false;
        let modal = egui::Modal::new(egui::Id::new("opsterm-command-palette"))
            .frame(modal_frame(ctx))
            .backdrop_color(Color32::from_black_alpha(145))
            .show(ctx, |ui| {
                ui.set_width(540.0);
                let auto_vendor = self.active_sp_vendor(self.active);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Command Palette").strong());
                    let v_lbl = match palette.vendor_override {
                        Some(v) => v.short().to_string(),
                        None => format!("Auto ({})", auto_vendor.short()),
                    };
                    egui::ComboBox::from_id_salt("palette-vendor-override")
                        .selected_text(egui::RichText::new(v_lbl).small())
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut palette.vendor_override, None, "Auto");
                            for v in sp_intel::SpVendor::ALL_SELECTABLE {
                                ui.selectable_value(
                                    &mut palette.vendor_override,
                                    Some(v),
                                    v.label(),
                                );
                            }
                        });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("⏶⏷ move · Enter run · Esc close")
                                .small()
                                .color(muted()),
                        );
                    });
                });
                ui.add_space(4.0);
                let before = palette.query.clone();
                let search = ui.add(
                    egui::TextEdit::singleline(&mut palette.query)
                        .hint_text("Type an action, tool, theme, tab, device, or saved command…")
                        .desired_width(f32::INFINITY),
                );
                if palette.focus {
                    search.request_focus();
                    palette.focus = false;
                }
                if palette.query != before {
                    palette.selected = 0;
                }
                ui.add_space(4.0);
                let items = self
                    .command_palette_entries_with_vendor(&palette.query, palette.vendor_override);
                if items.is_empty() {
                    palette.selected = 0;
                } else {
                    palette.selected = palette.selected.min(items.len() - 1);
                    if down {
                        palette.selected = (palette.selected + 1) % items.len();
                        moved = true;
                    }
                    if up {
                        palette.selected = (palette.selected + items.len() - 1) % items.len();
                        moved = true;
                    }
                }
                egui::ScrollArea::vertical()
                    .id_salt("cmd-palette-scroll")
                    .max_height(340.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if items.is_empty() {
                            empty_state(
                                ui,
                                "No matching commands",
                                "Try another keyword or clear the filter.",
                            );
                            return;
                        }
                        for (index, item) in items.iter().enumerate() {
                            let selected = index == palette.selected;
                            let row_resp = egui::Frame::NONE
                                .fill(if selected {
                                    card()
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(if selected {
                                    Stroke::new(1.0, border_strong())
                                } else {
                                    Stroke::NONE
                                })
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(8, 4))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let cat_color = match item.category {
                                            "Device" => info(),
                                            "Tab" => ok(),
                                            "Command" => warn(),
                                            "Theme" => accent(),
                                            _ => muted(),
                                        };
                                        pill(ui, item.category, cat_color);
                                        ui.label(
                                            egui::RichText::new(&item.title)
                                                .strong()
                                                .color(if selected { accent() } else { text_c() }),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&item.detail)
                                                    .small()
                                                    .color(muted()),
                                            )
                                            .truncate(),
                                        );
                                        if !item.shortcut.is_empty() {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| keycap(ui, item.shortcut),
                                            );
                                        }
                                    });
                                })
                                .response
                                .interact(egui::Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            if selected && moved {
                                row_resp.scroll_to_me(Some(Align::Center));
                            }
                            if row_resp.clicked() {
                                chosen = Some(item.action.clone());
                            }
                        }
                    });
                if enter {
                    if let Some(item) = items.get(palette.selected) {
                        chosen = Some(item.action.clone());
                    }
                }
            });
        if escape || modal.should_close() {
            close = true;
        }
        if let Some(action) = chosen {
            close = true;
            self.execute_palette_action(action);
        }
        if !close {
            self.command_palette = Some(palette);
        }
    }

    fn template_prompt_window(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.template_prompt.take() else {
            return;
        };
        let mut cancel = false;
        let mut run = false;
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let modal = egui::Modal::new(egui::Id::new("opsterm-template-prompt"))
            .frame(modal_frame(ctx))
            .backdrop_color(Color32::from_black_alpha(145))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&state.command_name).strong());
                    risk_badge(ui, &state.risk_level);
                });
                ui.label(
                    egui::RichText::new("Fill template variables before dispatching:")
                        .small()
                        .color(muted()),
                );
                ui.add_space(4.0);
                form_grid("tpl-vars-grid", ui, |ui| {
                    for (i, var) in state.variables.iter().enumerate() {
                        ui.label(egui::RichText::new(var).monospace().color(accent()));
                        let val = state.values.entry(var.clone()).or_default();
                        let resp = ui.add(
                            egui::TextEdit::singleline(val)
                                .desired_width(290.0)
                                .hint_text(format!("value for {{{{{var}}}}}")),
                        );
                        if state.focus_first && i == 0 {
                            resp.request_focus();
                            state.focus_first = false;
                        }
                        if resp.lost_focus() && ui.input(|inp| inp.key_pressed(egui::Key::Enter)) {
                            run = true;
                        }
                        ui.end_row();
                    }
                });
                let preview = command_palette::render_template(&state.template, &state.values);
                ui.add_space(4.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new(&preview).monospace().color(text_c()));
                });
                let ready = state.variables.iter().all(|v| {
                    !state
                        .values
                        .get(v)
                        .map(String::as_str)
                        .unwrap_or("")
                        .trim()
                        .is_empty()
                });
                dialog_footer(
                    ui,
                    |_| {},
                    |ui| {
                        let cta = if state.execute_mode == "insert" {
                            "Insert"
                        } else {
                            "Send"
                        };
                        if ui.add_enabled(ready, primary_button(cta)).clicked() {
                            run = true;
                        }
                        if ui.compact("Cancel").clicked() {
                            cancel = true;
                        }
                    },
                );
            });
        if escape || modal.should_close() {
            cancel = true;
        }
        if run && !cancel {
            let rendered = command_palette::render_template(&state.template, &state.values);
            self.execute_command_text(
                &state.command_name,
                &rendered,
                &state.execute_mode,
                &state.risk_level,
            );
        } else if !cancel {
            self.template_prompt = Some(state);
        }
    }

    fn risk_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(state) = self.risk_confirm.take() else {
            return;
        };
        let mut cancel = false;
        let mut proceed = false;
        let mut insert_only = false;
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let modal = egui::Modal::new(egui::Id::new("opsterm-risk-confirm"))
            .frame(modal_frame(ctx))
            .backdrop_color(Color32::from_black_alpha(155))
            .show(ctx, |ui| {
                ui.set_width(430.0);
                ui.horizontal(|ui| {
                    risk_badge(ui, "high");
                    ui.label(egui::RichText::new("Confirm high-risk command").strong());
                });
                ui.label(
                    egui::RichText::new(format!(
                        "“{}” is marked high-risk. Verify the exact command before execution:",
                        state.command_name
                    ))
                    .small()
                    .color(muted()),
                );
                ui.add_space(4.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        egui::RichText::new(&state.rendered)
                            .monospace()
                            .color(danger()),
                    );
                });
                dialog_footer(
                    ui,
                    |ui| {
                        if ui.compact("Insert only").clicked() {
                            insert_only = true;
                        }
                    },
                    |ui| {
                        if ui.add(danger_button("Execute command")).clicked() {
                            proceed = true;
                        }
                        if ui.compact("Cancel").clicked() {
                            cancel = true;
                        }
                    },
                );
            });
        if escape || modal.should_close() {
            cancel = true;
        }
        if insert_only {
            self.dispatch_command_with_mode(&state.rendered, "insert");
        } else if proceed {
            self.dispatch_command_with_mode(&state.rendered, &state.execute_mode);
        } else if !cancel {
            self.risk_confirm = Some(state);
        }
    }

    fn network_toolbox_window(&mut self, ctx: &egui::Context) {
        if !self.show_toolbox {
            return;
        }
        let mut open = true;
        let mut copy_text: Option<String> = None;
        egui::Window::new("Network Toolbox")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(580.0)
            .default_height(400.0)
            .show(ctx, |ui| {
                segmented_tabs(ui, &mut self.toolbox_tab, &net_tools::ToolTab::ALL);
                ui.add_space(6.0);
                match self.toolbox_tab {
                    net_tools::ToolTab::SubnetV4 => {
                        ui.horizontal(|ui| {
                            ui.label("IPv4 / CIDR");
                            ui.add(egui::TextEdit::singleline(&mut self.sub_ip).desired_width(170.0));
                            ui.label("/");
                            ui.add(egui::DragValue::new(&mut self.sub_prefix).range(0..=32));
                            ui.add_space(8.0);
                            ui.label("Split into /");
                            ui.add(egui::DragValue::new(&mut self.sub_split_prefix).range(1..=32));
                        });
                        ui.add_space(4.0);
                        if let Some(s) = net_tools::ipv4_subnet(&self.sub_ip, self.sub_prefix) {
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                form_grid("ipv4-out", ui, |ui| {
                                    for (k, v) in [
                                        ("CIDR", s.cidr.as_str()),
                                        ("Network", s.network.as_str()),
                                        ("Broadcast", s.broadcast.as_str()),
                                        ("Netmask", s.netmask.as_str()),
                                        ("Wildcard", s.wildcard.as_str()),
                                        ("Usable range", &format!("{} – {}", s.first_usable, s.last_usable)),
                                        ("Usable / Total", &format!("{} / {}", s.usable_hosts, s.total_addresses)),
                                        ("Scope", s.scope),
                                    ] {
                                        ui.label(egui::RichText::new(k).small().color(muted()));
                                        ui.label(egui::RichText::new(v).monospace().color(text_c()));
                                        ui.end_row();
                                    }
                                });
                            });
                            if self.sub_split_prefix > self.sub_prefix {
                                ui.add_space(4.0);
                                section_header(ui, &format!("Subnet split (/{})", self.sub_split_prefix));
                                match net_tools::ipv4_split(&self.sub_ip, self.sub_prefix, self.sub_split_prefix, 64) {
                                    Ok(rows) => {
                                        egui::ScrollArea::vertical()
                                            .id_salt("ipv4-split-scroll")
                                            .max_height(150.0)
                                            .show(ui, |ui| {
                                                for row in &rows {
                                                    ui.label(egui::RichText::new(row).monospace().small().color(text_c()));
                                                }
                                            });
                                    }
                                    Err(err) => {
                                        ui.colored_label(danger(), err);
                                    }
                                }
                            }
                        } else {
                            ui.colored_label(danger(), "Invalid IPv4 address or prefix.");
                        }
                    }
                    net_tools::ToolTab::SubnetV6 => {
                        ui.horizontal(|ui| {
                            ui.label("IPv6 / Prefix");
                            ui.add(egui::TextEdit::singleline(&mut self.sub6_ip).desired_width(260.0));
                            ui.label("/");
                            ui.add(egui::DragValue::new(&mut self.sub6_prefix).range(0..=128));
                        });
                        ui.add_space(4.0);
                        if let Some(s) = net_tools::ipv6_subnet(&self.sub6_ip, self.sub6_prefix) {
                            card_frame().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                form_grid("ipv6-out", ui, |ui| {
                                    for (k, v) in [
                                        ("Compressed", s.compressed.as_str()),
                                        ("Expanded", s.expanded.as_str()),
                                        ("Network", s.network.as_str()),
                                        ("Last address", s.last.as_str()),
                                        ("/64 blocks", s.slash64_blocks.as_str()),
                                        ("Scope", s.scope),
                                    ] {
                                        ui.label(egui::RichText::new(k).small().color(muted()));
                                        ui.label(egui::RichText::new(v).monospace().color(text_c()));
                                        ui.end_row();
                                    }
                                });
                            });
                            if ui.compact("Copy expanded").clicked() {
                                copy_text = Some(s.expanded);
                            }
                        } else {
                            ui.colored_label(danger(), "Invalid IPv6 address or prefix.");
                        }
                    }
                    net_tools::ToolTab::IsoNet => {
                        section_header(ui, "Encode IS-IS ISO NET from Loopback");
                        form_grid("iso-encode-grid", ui, |ui| {
                            ui.label("Area ID");
                            ui.add(egui::TextEdit::singleline(&mut self.iso_area).desired_width(140.0));
                            ui.end_row();
                            ui.label("Loopback IPv4");
                            ui.add(egui::TextEdit::singleline(&mut self.iso_loopback).desired_width(160.0));
                            ui.end_row();
                            ui.label("NSEL");
                            ui.add(egui::TextEdit::singleline(&mut self.iso_nsel).desired_width(60.0));
                            ui.end_row();
                        });
                        ui.add_space(4.0);
                        match net_tools::encode_iso_net(&self.iso_area, &self.iso_loopback, &self.iso_nsel) {
                            Ok(net) => {
                                card_frame().show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(&net).monospace().strong().color(accent()));
                                        if ui.compact("Copy NET").clicked() {
                                            copy_text = Some(net.clone());
                                        }
                                    });
                                });
                            }
                            Err(err) => {
                                ui.colored_label(danger(), err);
                            }
                        }
                        ui.add_space(6.0);
                        ui.separator();
                        section_header(ui, "Decode ISO NET");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.iso_decode_input)
                                .desired_width(320.0)
                                .hint_text("49.0001.0102.5500.0001.00"),
                        );
                        match net_tools::decode_iso_net(&self.iso_decode_input) {
                            Ok((area, sys_id, ip, nsel)) => {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Area: {area}   ·   System ID: {sys_id}   ·   Loopback: {}   ·   NSEL: {nsel}",
                                        ip.as_deref().unwrap_or("(non-IPv4)")
                                    ))
                                    .monospace()
                                    .small()
                                    .color(ok()),
                                );
                            }
                            Err(err) => {
                                ui.label(egui::RichText::new(err).small().color(muted()));
                            }
                        }
                    }
                    net_tools::ToolTab::TcpProbe => {
                        form_grid("tcp-probe-grid", ui, |ui| {
                            ui.label("Host / IP");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.tcp_host)
                                    .desired_width(220.0)
                                    .hint_text("10.0.0.1 or router.local"),
                            );
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                self.run_tcp_probe();
                            }
                            ui.end_row();
                            ui.label("Ports");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.tcp_ports)
                                        .desired_width(220.0),
                                );
                                ui.add(
                                    egui::DragValue::new(&mut self.tcp_timeout_ms)
                                        .range(200..=5000)
                                        .suffix(" ms"),
                                );
                                if ui.add(primary_button("Probe")).clicked() {
                                    self.run_tcp_probe();
                                }
                            });
                            ui.end_row();
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("tcp-probe-out")
                            .max_height(220.0)
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(&self.tcp_out).monospace().color(text_c()));
                            });
                    }
                    net_tools::ToolTab::Ping => {
                        ui.horizontal(|ui| {
                            ui.label("Host");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.ping_host).desired_width(220.0),
                            );
                            ui.label("Count");
                            ui.add(egui::DragValue::new(&mut self.ping_count).range(1..=20));
                            if ui.add(primary_button("Ping")).clicked()
                                || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                self.run_ping();
                            }
                            if !self.ping_out.is_empty() && ui.compact("Copy").clicked() {
                                copy_text = Some(self.ping_out.clone());
                            }
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("ping-out-scroll")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(&self.ping_out).monospace().color(text_c()));
                            });
                    }
                    net_tools::ToolTab::Traceroute => {
                        ui.horizontal(|ui| {
                            ui.label("Host");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.trace_host).desired_width(260.0),
                            );
                            if ui.add(primary_button("Trace")).clicked()
                                || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                self.run_trace();
                            }
                            if !self.trace_out.is_empty() && ui.compact("Copy").clicked() {
                                copy_text = Some(self.trace_out.clone());
                            }
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("trace-out-scroll")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(&self.trace_out).monospace().color(text_c()));
                            });
                    }
                    net_tools::ToolTab::Dns => {
                        ui.horizontal(|ui| {
                            ui.label("Host");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.dns_host).desired_width(260.0),
                            );
                            if ui.add(primary_button("Lookup")).clicked()
                                || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                self.run_dns();
                            }
                            if !self.dns_out.is_empty() && ui.compact("Copy").clicked() {
                                copy_text = Some(self.dns_out.clone());
                            }
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("dns-out-scroll")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(&self.dns_out).monospace().color(text_c()));
                            });
                    }
                    net_tools::ToolTab::SrLabel
                    | net_tools::ToolTab::CodeDecoder
                    | net_tools::ToolTab::MtuCalc => {
                        self.sp_calc
                            .show_tab(ui, self.toolbox_tab, &mut copy_text);
                    }
                }
            });
        if let Some(text) = copy_text {
            self.copy_to_clipboard(ctx, text);
        }
        if !open {
            self.show_toolbox = false;
        }
    }

    fn logs_viewer_window(&mut self, ctx: &egui::Context) {
        if !self.logs_viewer.open {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.logs_viewer.open = false;
            return;
        }
        let mut open = true;
        let mut refresh = false;
        let mut refresh_active = false;
        let mut load_path: Option<String> = None;
        let mut copy_text: Option<String> = None;
        let mut save_note: Option<String> = None;
        let mut delete_path: Option<String> = None;
        egui::Window::new("Session Logs & Smart Analyzer")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(940.0)
            .default_height(580.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for (tab, lbl) in [
                        (log_analyzer::LogSourceTab::Files, "Saved Files"),
                        (log_analyzer::LogSourceTab::ActiveTab, "Active Tab"),
                        (log_analyzer::LogSourceTab::Paste, "Paste Syslog"),
                    ] {
                        if status_pill(
                            ui,
                            lbl,
                            self.log_analyzer.source_tab == tab,
                            accent(),
                            "Choose log source to analyze",
                        )
                        .clicked()
                        {
                            self.log_analyzer.source_tab = tab;
                            if tab == log_analyzer::LogSourceTab::ActiveTab {
                                refresh_active = true;
                            }
                        }
                    }
                    ui.separator();
                    if self.log_analyzer.source_tab == log_analyzer::LogSourceTab::Files {
                        if ui.compact("Refresh").clicked() {
                            refresh = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(path) = self.logs_viewer.selected_path.clone() {
                                if ui.add(danger_ghost_button("Delete file")).clicked() {
                                    delete_path = Some(path);
                                }
                                if ui.compact("Copy raw").clicked() {
                                    copy_text = Some(self.logs_viewer.content.clone());
                                }
                            }
                        });
                    } else if self.log_analyzer.source_tab == log_analyzer::LogSourceTab::ActiveTab
                    {
                        if ui.compact("Refresh from Active Tab").clicked() {
                            refresh_active = true;
                        }
                        ui.label(
                            egui::RichText::new(&self.log_analyzer.active_tab_label)
                                .small()
                                .color(muted()),
                        );
                    } else if ui.compact("Clear Paste").clicked() {
                        self.log_analyzer.paste_text.clear();
                    }
                });
                ui.separator();

                match self.log_analyzer.source_tab {
                    log_analyzer::LogSourceTab::Files => {
                        let needle = self.logs_viewer.filter.trim().to_lowercase();
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(220.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.logs_viewer.filter)
                                        .hint_text("Filter log files…")
                                        .desired_width(210.0),
                                );
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("logs-list-scroll")
                                    .max_height(ui.available_height().max(260.0))
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        if self.logs_viewer.entries.is_empty() {
                                            empty_state(
                                                ui,
                                                "No session logs",
                                                "Enable logging on any tab to capture output.",
                                            );
                                        }
                                        for entry in &self.logs_viewer.entries {
                                            let title = entry
                                                .label
                                                .as_deref()
                                                .unwrap_or(&entry.file_path);
                                            if !needle.is_empty()
                                                && !title.to_lowercase().contains(&needle)
                                                && !entry
                                                    .file_path
                                                    .to_lowercase()
                                                    .contains(&needle)
                                            {
                                                continue;
                                            }
                                            let selected = self
                                                .logs_viewer
                                                .selected_path
                                                .as_deref()
                                                == Some(entry.file_path.as_str());
                                            let label = format!(
                                                "{}  ({})",
                                                truncate_label(title, 22),
                                                human_bytes(entry.size_bytes.max(0) as u64)
                                            );
                                            if ui
                                                .selectable_label(selected, label)
                                                .on_hover_text(&entry.file_path)
                                                .clicked()
                                            {
                                                load_path = Some(entry.file_path.clone());
                                            }
                                        }
                                    });
                            });
                            ui.separator();
                            ui.vertical(|ui| {
                                if let Some(path) = self.logs_viewer.selected_path.clone() {
                                    let raw = self.logs_viewer.content.clone();
                                    if let Some(act) =
                                        self.log_analyzer.show_pane(ui, &raw, &path)
                                    {
                                        match act {
                                            log_analyzer::LogAnalyzerAction::CopyText(t) => {
                                                copy_text = Some(t);
                                            }
                                            log_analyzer::LogAnalyzerAction::SaveNote(n) => {
                                                save_note = Some(n);
                                            }
                                        }
                                    }
                                } else {
                                    empty_state(
                                        ui,
                                        "Select a log file",
                                        "Choose a captured session on the left, or switch to Active Tab / Paste Syslog above.",
                                    );
                                }
                            });
                        });
                    }
                    log_analyzer::LogSourceTab::ActiveTab => {
                        let raw = self.log_analyzer.active_tab_text.clone();
                        let lbl = self.log_analyzer.active_tab_label.clone();
                        if raw.trim().is_empty() {
                            empty_state(
                                ui,
                                "Active tab has no scrollback yet",
                                "Run a command (e.g. show log messages | last 200) and click Refresh from Active Tab.",
                            );
                        } else if let Some(act) = self.log_analyzer.show_pane(ui, &raw, &lbl) {
                            match act {
                                log_analyzer::LogAnalyzerAction::CopyText(t) => copy_text = Some(t),
                                log_analyzer::LogAnalyzerAction::SaveNote(n) => save_note = Some(n),
                            }
                        }
                    }
                    log_analyzer::LogSourceTab::Paste => {
                        egui::ScrollArea::vertical()
                            .id_salt("log-paste-input-scroll")
                            .max_height(110.0)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.log_analyzer.paste_text)
                                        .hint_text("Paste noisy router syslog / show log / dmesg output here…")
                                        .font(egui::FontId::monospace(11.0))
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(4),
                                );
                            });
                        ui.add_space(4.0);
                        let raw = self.log_analyzer.paste_text.clone();
                        if !raw.trim().is_empty() {
                            if let Some(act) =
                                self.log_analyzer.show_pane(ui, &raw, "pasted-syslog")
                            {
                                match act {
                                    log_analyzer::LogAnalyzerAction::CopyText(t) => {
                                        copy_text = Some(t);
                                    }
                                    log_analyzer::LogAnalyzerAction::SaveNote(n) => {
                                        save_note = Some(n);
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(msg) = &self.logs_viewer.msg {
                    ui.label(egui::RichText::new(msg).small().color(muted()));
                }
            });
        if refresh {
            self.refresh_logs();
        }
        if refresh_active {
            self.capture_active_tab_into_log_analyzer();
        }
        if let Some(path) = load_path {
            self.logs_viewer.selected_path = Some(path.clone());
            match std::fs::read(&path) {
                Ok(bytes) => {
                    let slice = if bytes.len() > 512 * 1024 {
                        &bytes[bytes.len() - 512 * 1024..]
                    } else {
                        &bytes[..]
                    };
                    self.logs_viewer.content = String::from_utf8_lossy(slice).into_owned();
                    self.logs_viewer.msg = Some(format!(
                        "Loaded {} ({})",
                        path,
                        human_bytes(bytes.len() as u64)
                    ));
                }
                Err(e) => {
                    self.logs_viewer.content.clear();
                    self.logs_viewer.msg = Some(format!("Could not read log: {e}"));
                }
            }
        }
        if let Some(path) = delete_path {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    self.logs_viewer.selected_path = None;
                    self.logs_viewer.content.clear();
                    self.logs_viewer.msg = Some("Log file removed.".into());
                    self.refresh_logs();
                }
                Err(e) => self.logs_viewer.msg = Some(format!("Delete failed: {e}")),
            }
        }
        if let Some(text) = copy_text {
            self.copy_to_clipboard(ctx, text);
        }
        if let Some(note) = save_note {
            self.scratch.push(note);
            save_scratch(&self.scratch);
            self.show_scratch = true;
            self.toast = Some(("Saved log summary to Scratchpad".into(), Instant::now()));
        }
        if !open {
            self.logs_viewer.open = false;
        }
    }

    fn restore_backup_window(&mut self, ctx: &egui::Context) {
        if !self.restore_backup.open {
            return;
        }
        let mut open = true;
        let mut run = false;
        let mut close_btn = false;
        egui::Window::new("Restore encrypted backup")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(500.0)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(
                        "Decrypt an .opsterm-backup file and merge its folders, devices, commands, and runbooks.",
                    )
                    .small()
                    .color(muted()),
                );
                ui.add_space(4.0);
                form_grid("restore-backup-grid", ui, |ui| {
                    ui.label("Backup file");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.restore_backup.path)
                            .desired_width(340.0)
                            .hint_text("/path/to/opsterm-backup-*.opsterm-backup"),
                    );
                    ui.end_row();
                    ui.label("Password");
                    let pw = ui.add(
                        egui::TextEdit::singleline(&mut self.restore_backup.password)
                            .password(true)
                            .desired_width(240.0),
                    );
                    if pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        run = true;
                    }
                    ui.end_row();
                });
                ui.checkbox(
                    &mut self.restore_backup.import_secrets,
                    "Also restore encrypted credential secrets (when present)",
                );
                if let Some(err) = &self.restore_backup.error {
                    ui.colored_label(danger(), err);
                }
                if let Some(msg) = &self.restore_backup.msg {
                    ui.colored_label(ok(), msg);
                }
                dialog_footer(
                    ui,
                    |_| {},
                    |ui| {
                        if ui
                            .add_enabled(
                                !self.restore_backup.path.trim().is_empty()
                                    && !self.restore_backup.password.is_empty(),
                                primary_button("Restore"),
                            )
                            .clicked()
                        {
                            run = true;
                        }
                        if ui.compact("Close").clicked() {
                            close_btn = true;
                        }
                    },
                );
            });
        if run {
            self.run_restore_backup();
        }
        if !open || close_btn {
            self.restore_backup.open = false;
            self.restore_backup.password.clear();
        }
    }

    fn credentials_window(&mut self, ctx: &egui::Context) {
        if !self.show_credentials {
            return;
        }
        let mut open = true;
        egui::Window::new("Credentials")
            .open(&mut open)
            .resizable(true)
            .default_width(840.0)
            .default_height(500.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Credential vault").strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.vault.is_some() && ui.button("Lock now").clicked() {
                            self.lock_vault();
                        }
                    });
                });
                ui.separator();
                if self.vault.is_none() {
                    self.vault_panel(ui);
                    ui.separator();
                    let records = self.db.list_credentials().unwrap_or_default();
                    ui.label(
                        egui::RichText::new(format!(
                            "{} existing credential record(s) will be imported when the vault is created",
                            records.len()
                        ))
                        .small()
                        .color(muted()),
                    );
                    egui::ScrollArea::vertical()
                        .id_salt("credential-preview")
                        .max_height(220.0)
                        .show(ui, |ui| {
                            for record in &records {
                                let user = record.username.as_deref().unwrap_or("-");
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{}  ·  {user}  ·  {}",
                                        record.name, record.kind
                                    ))
                                    .monospace()
                                    .color(text_c()),
                                );
                            }
                        });
                    return;
                }
                ui.horizontal(|ui| {
                    if ui.button("+ New credential").clicked() {
                        self.cred_editor = Some(CredEditorState::new());
                    }
                    if ui.button("Import from OS keyring").clicked() {
                        self.import_credentials();
                    }
                    if let Some(message) = &self.vault_msg {
                        ui.label(egui::RichText::new(message).small().color(ok()));
                    }
                });
                ui.separator();
                let records = self.db.list_credentials().unwrap_or_default();
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(260.0);
                        egui::ScrollArea::vertical()
                            .id_salt("credential-list")
                            .max_height(370.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if records.is_empty() {
                                    ui.label(
                                        egui::RichText::new("No credentials yet")
                                            .small()
                                            .color(muted()),
                                    );
                                }
                                for record in &records {
                                    let selected = self
                                        .cred_editor
                                        .as_ref()
                                        .and_then(|editor| editor.original.as_deref())
                                        == Some(record.name.as_str());
                                    let label = match record.username.as_deref() {
                                        Some(user) if !user.is_empty() => {
                                            format!("{}  ·  {user}", record.name)
                                        }
                                        _ => record.name.clone(),
                                    };
                                    let response = ui
                                        .selectable_label(selected, label)
                                        .on_hover_text(format!(
                                            "{} · tags: {}",
                                            record.kind,
                                            if record.tags.is_empty() {
                                                "-".into()
                                            } else {
                                                record.tags.join(" ")
                                            }
                                        ));
                                    if response.clicked() {
                                        self.cred_editor =
                                            Some(CredEditorState::from_record(record));
                                    }
                                }
                            });
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        self.credential_editor(ui);
                    });
                });
            });
        if !open {
            self.show_credentials = false;
        }
    }

    fn connect_palette(&mut self, ctx: &egui::Context) {
        let Some(mut palette) = self.connect_palette.take() else {
            return;
        };
        let mut close = false;
        let mut activate = None;
        let (down, up, enter, escape) = ctx.input_mut(|input| {
            (
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                input.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        let mut moved = false;
        let frame = egui::Frame::new()
            .fill(ctx.global_style().visuals.window_fill)
            .stroke(egui::Stroke::new(
                1.0,
                ctx.global_style().visuals.window_stroke.color,
            ))
            .corner_radius(12)
            .inner_margin(16)
            .shadow(egui::epaint::Shadow {
                offset: [0, 12],
                blur: 32,
                spread: 0,
                color: egui::Color32::from_black_alpha(100),
            });
        let modal = egui::Modal::new(egui::Id::new("opsterm-connect-palette"))
            .frame(frame)
            .backdrop_color(egui::Color32::from_black_alpha(140))
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Connect").size(18.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new("⏶⏷ select · Enter connect · Esc close")
                                .small()
                                .color(muted()),
                        );
                    });
                });
                ui.add_space(6.0);
                let before = palette.filter.clone();
                let search = ui.add(
                    egui::TextEdit::singleline(&mut palette.filter)
                        .hint_text("Search devices, user@host, or /dev/ttyUSB0 115200…")
                        .desired_width(f32::INFINITY),
                );
                if palette.focus {
                    search.request_focus();
                    palette.focus = false;
                }
                if palette.filter != before {
                    palette.selected = 0;
                }
                ui.add_space(6.0);
                let items = self.palette_items(&palette.filter);
                if items.is_empty() {
                    palette.selected = 0;
                } else {
                    palette.selected = palette.selected.min(items.len() - 1);
                    if down {
                        palette.selected = (palette.selected + 1) % items.len();
                        moved = true;
                    }
                    if up {
                        palette.selected = (palette.selected + items.len() - 1) % items.len();
                        moved = true;
                    }
                }
                egui::ScrollArea::vertical()
                    .id_salt("connect-palette")
                    .max_height(340.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if items.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                egui::RichText::new("No matching devices or address.")
                                    .color(muted()),
                            );
                            return;
                        }
                        for (index, item) in items.iter().enumerate() {
                            let selected = index == palette.selected;
                            let response = ui.add_sized(
                                [ui.available_width(), 32.0],
                                egui::Button::selectable(
                                    selected,
                                    egui::RichText::new(format!(
                                        "{}  ·  {}",
                                        item.label, item.detail
                                    ))
                                    .size(13.0),
                                )
                                .corner_radius(4),
                            );
                            if selected && moved {
                                response.scroll_to_me(Some(egui::Align::Center));
                            }
                            if response.clicked() {
                                activate = Some(item.action.clone());
                            }
                        }
                    });
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!("{} result(s)", items.len()))
                        .small()
                        .color(muted()),
                );
                if enter {
                    if let Some(item) = items.get(palette.selected) {
                        activate = Some(item.action.clone());
                    }
                }
            });
        if escape || modal.should_close() {
            close = true;
        }
        if let Some(action) = activate {
            close = true;
            match action {
                ConnectAction::Local => self.new_local(),
                ConnectAction::Device(index) => {
                    if let Some(device) = self.devices.get(index).cloned() {
                        self.open_saved(&device);
                    }
                }
                ConnectAction::Quick => {
                    self.quick = palette.filter.trim().to_string();
                    self.connect_quick();
                }
                ConnectAction::QuickSerial(spec) => {
                    let title = format!("Serial {}", spec.device);
                    self.spawn_serial(spec, title);
                }
            }
        }
        if !close {
            self.connect_palette = Some(palette);
        }
    }

    fn folder_picker_window(&mut self, ctx: &egui::Context) {
        let Some(pick) = self.folder_pick.clone() else {
            return;
        };
        let mut open = true;
        let mut cancel = false;
        let mut move_to = None;
        let mut filter = pick.filter.clone();
        let choices = self.folder_choices();
        egui::Window::new("Move to folder")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(format!("Move “{}” to:", pick.name)).strong());
                ui.add(
                    egui::TextEdit::singleline(&mut filter)
                        .hint_text("Search folders…")
                        .desired_width(320.0),
                );
                ui.add_space(4.0);
                let needle = filter.trim().to_lowercase();
                egui::ScrollArea::vertical()
                    .id_salt("folder-picker")
                    .max_height(300.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (label, id) in &choices {
                            if !needle.is_empty() && !label.to_lowercase().contains(&needle) {
                                continue;
                            }
                            if ui.selectable_label(false, label).clicked() {
                                move_to = Some(id.clone());
                                cancel = true;
                            }
                        }
                    });
                ui.add_space(4.0);
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        if let Some(id) = move_to {
            self.set_device_folder(pick.index, id);
            self.folder_pick = None;
        } else if !open || cancel {
            self.folder_pick = None;
        } else {
            self.folder_pick = Some(FolderPick { filter, ..pick });
        }
    }

    fn credential_editor(&mut self, ui: &mut egui::Ui) {
        let Some(mut editor) = self.cred_editor.take() else {
            ui.label(egui::RichText::new("Select a credential or create a new one").color(muted()));
            return;
        };
        ui.add_enabled_ui(self.vault.is_some(), |ui| {
            ui.horizontal(|ui| {
                ui.label("Name");
                ui.add_enabled(
                    editor.original.is_none(),
                    egui::TextEdit::singleline(&mut editor.name).desired_width(260.0),
                );
            });
            ui.horizontal(|ui| {
                ui.label("Username");
                ui.text_edit_singleline(&mut editor.username);
            });
            ui.horizontal(|ui| {
                ui.label("Kind");
                egui::ComboBox::from_id_salt("cred-kind")
                    .selected_text(&editor.kind)
                    .show_ui(ui, |ui| {
                        for kind in ["password", "passphrase", "enable"] {
                            ui.selectable_value(&mut editor.kind, kind.to_string(), kind);
                        }
                    });
            });
            ui.horizontal(|ui| {
                ui.label("Tags");
                ui.text_edit_singleline(&mut editor.tags);
            });
        });
        let mut reveal = false;
        ui.horizontal(|ui| {
            ui.label("Secret");
            ui.add(
                egui::TextEdit::singleline(&mut editor.secret)
                    .password(!editor.reveal)
                    .desired_width(260.0)
                    .hint_text(if editor.original.is_some() {
                        "leave blank to keep current"
                    } else {
                        "required"
                    }),
            );
            if editor.original.is_some() && ui.button("Reveal").clicked() {
                reveal = true;
            }
        });
        if reveal {
            if let (Some(unlocked), Some(name)) = (&self.vault, &editor.original) {
                editor.secret = unlocked.get_secret(name).unwrap_or_default();
                editor.reveal = true;
            }
        }
        if let Some(error) = &editor.error {
            ui.colored_label(Color32::from_rgb(224, 108, 117), error);
        }
        let mut save = false;
        let mut delete = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.vault.is_some(), egui::Button::new("Save"))
                .clicked()
            {
                save = true;
            }
            if editor.original.is_some() && ui.button("Delete").clicked() {
                delete = true;
            }
            if ui.button("Cancel").clicked() {
                cancel = true;
            }
        });
        if delete {
            self.cred_delete = editor.original.clone();
        }
        if save {
            let name = editor.name.trim().to_string();
            let tags: Vec<String> = editor
                .tags
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|tag| !tag.is_empty())
                .map(str::to_string)
                .collect();
            let username = {
                let user = editor.username.trim();
                if user.is_empty() {
                    None
                } else {
                    Some(user.to_string())
                }
            };
            if name.is_empty() {
                editor.error = Some("Name is required".into());
            } else if editor.original.is_none() && editor.secret.is_empty() {
                editor.error = Some("Secret is required".into());
            } else {
                editor.error = None;
                match self
                    .db
                    .upsert_credential(&name, username.as_deref(), &editor.kind, &tags)
                {
                    Ok(()) => {
                        if !editor.secret.is_empty() {
                            if let Some(unlocked) = self.vault.as_mut() {
                                if let Err(error) = unlocked.set_secret(&name, &editor.secret) {
                                    editor.error = Some(error.to_string());
                                }
                            }
                        }
                        if editor.error.is_none() {
                            self.toast = Some((format!("Credential {name} saved"), Instant::now()));
                            cancel = true;
                        }
                    }
                    Err(error) => editor.error = Some(error.to_string()),
                }
            }
        }
        if cancel {
            self.cred_editor = None;
        } else {
            self.cred_editor = Some(editor);
        }
    }

    fn delete_credential(&mut self, name: &str) {
        let _ = self.db.remove_credential_name(name);
        if let Some(unlocked) = self.vault.as_mut() {
            let _ = unlocked.delete_secret(name);
        }
        let _ = opsterm_core::credential::delete(name);
        if self
            .cred_editor
            .as_ref()
            .and_then(|editor| editor.original.as_deref())
            == Some(name)
        {
            self.cred_editor = None;
        }
        self.toast = Some((format!("Credential {name} deleted"), Instant::now()));
    }

    fn credential_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(name) = self.cred_delete.clone() else {
            return;
        };
        let mut open = true;
        let mut delete = false;
        let mut cancel = false;
        egui::Window::new("Delete credential")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .show(ctx, |ui| {
                ui.label(format!("Delete “{name}”?"));
                ui.label(
                    egui::RichText::new(
                        "The secret is removed from the vault and devices using it are set to prompt.",
                    )
                    .small()
                    .color(muted()),
                );
                ui.horizontal(|ui| {
                    if ui
                        .button(
                            egui::RichText::new("Delete")
                                .color(Color32::from_rgb(224, 108, 117)),
                        )
                        .clicked()
                    {
                        delete = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if delete {
            self.delete_credential(&name);
            self.cred_delete = None;
        } else if cancel || !open {
            self.cred_delete = None;
        }
    }

    fn vault_prompt_dialog(&mut self, ctx: &egui::Context) {
        if !self.vault_prompt {
            return;
        }
        let mut open = true;
        let mut dismiss = false;
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Window::new("Unlock vault")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .constrain_to(ctx.content_rect())
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(360.0)
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new("Enter the master password to unlock stored credentials.")
                        .small()
                        .color(muted()),
                );
                ui.add_space(4.0);
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.vault_password)
                        .password(true)
                        .hint_text("Master password")
                        .desired_width(f32::INFINITY),
                );
                let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if let Some(error) = &self.vault_error {
                    ui.add_space(4.0);
                    ui.colored_label(danger(), error);
                }
                let mut do_unlock = enter;
                dialog_footer(
                    ui,
                    |_ui| {},
                    |ui| {
                        if ui.add(primary_button("Unlock")).clicked() {
                            do_unlock = true;
                        }
                        if ui.compact("Later").clicked() {
                            dismiss = true;
                        }
                    },
                );
                if do_unlock {
                    self.try_unlock_vault();
                }
            });
        if dismiss || !open || escape {
            self.vault_prompt = false;
            self.pending_vault_connect = None;
        }
    }

    fn draw_toast(&mut self, ctx: &egui::Context) {
        let Some((message, shown_at)) = self.toast.clone() else {
            return;
        };
        let ttl = Duration::from_millis(3200);
        if shown_at.elapsed() >= ttl {
            self.toast = None;
            return;
        }
        let lower = message.to_ascii_lowercase();
        let bar_col = if lower.contains("alert")
            || lower.contains("error")
            || lower.contains("failed")
            || lower.contains("denied")
            || lower.contains("could not")
            || lower.contains("invalid")
        {
            danger()
        } else if lower.contains("lock")
            || lower.contains("skip")
            || lower.contains("needs ")
            || lower.contains("no ")
        {
            warn()
        } else if lower.contains("saved")
            || lower.contains("copied")
            || lower.contains("trusted")
            || lower.contains("restored")
        {
            ok()
        } else {
            accent()
        };
        let mut dismiss = false;
        let y_off = if self.composer_open { -134.0 } else { -36.0 };
        egui::Area::new(egui::Id::new("opsterm-toast"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_BOTTOM, Vec2::new(0.0, y_off))
            .show(ctx, |ui| {
                let resp = egui::Frame::NONE
                    .fill(card())
                    .stroke(Stroke::new(1.0, border_strong()))
                    .corner_radius(CornerRadius::same(7))
                    .shadow(egui::Shadow {
                        offset: [0, 3],
                        blur: 10,
                        spread: 0,
                        color: Color32::from_black_alpha(90),
                    })
                    .inner_margin(Margin {
                        left: 12,
                        right: 8,
                        top: 6,
                        bottom: 6,
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(460.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(
                                egui::RichText::new(&message)
                                    .font(FontId::proportional(12.5))
                                    .color(text_c()),
                            );
                            if ui.compact("×").on_hover_text("Dismiss").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                let r = resp.response.rect;
                let strip = Rect::from_min_size(
                    Pos2::new(r.left() + 1.0, r.top() + 4.0),
                    Vec2::new(3.0, (r.height() - 8.0).max(4.0)),
                );
                ui.painter().rect_filled(strip, 1.5, bar_col);
            });
        if dismiss {
            self.toast = None;
        } else {
            ctx.request_repaint_after(ttl.saturating_sub(shown_at.elapsed()));
        }
    }

    fn queue_connection(
        &mut self,
        mut request: connections::Request,
        previous: Option<Arc<dyn ConnectionProvider>>,
    ) {
        if request.target.is_none() {
            let mut tab = Session::new(
                request.title.clone(),
                Box::new(connections::OpeningProvider),
                request.dims.cols as usize,
                request.dims.rows as usize,
                request.saved.as_ref().map(|s| s.id.clone()),
                request.origin.clone(),
            );
            tab.opening = true;
            tab.broadcast_selected = !self.broadcast;
            request.target = Some(tab.id);
            self.terminal_focus = Some(tab.id);
            self.sessions.push(tab);
            self.active = self.sessions.len() - 1;
        } else if let Some(tab) = self
            .sessions
            .iter_mut()
            .find(|s| Some(s.id) == request.target)
        {
            tab.opening = true;
            tab.exited = false;
            tab.ended_at = None;
            tab.host_key_prompt_checked = false;
            tab.connection_error = None;
        }
        self.flash = format!("queued connection to {}…", request.title);
        self.queued_connections
            .push_back(connections::Queued { request, previous });
        self.start_queued_connections();
    }

    fn start_queued_connections(&mut self) {
        while self.pending_connections.len() < connections::MAX_WORKERS {
            let Some(queued) = self.queued_connections.pop_front() else {
                break;
            };
            if let Some(target) = queued.request.target {
                if !self.sessions.iter().any(|s| s.id == target) {
                    continue;
                }
            }
            let target = queued.request.target;
            match connections::Pending::start(queued.request, queued.previous) {
                Ok(pending) => {
                    if let Some(ctx) = &self.context {
                        pending.task.bind(ctx);
                    }
                    self.pending_connections.push(pending);
                }
                Err(e) => {
                    if let Some(tab) = self.sessions.iter_mut().find(|s| Some(s.id) == target) {
                        tab.opening = false;
                        tab.exited = true;
                        tab.reconnect_tried = true;
                        tab.connection_error = Some(e.clone());
                    }
                    self.flash = e;
                }
            }
        }
    }

    fn open_telnet_console(&mut self, spec: TelnetSpec, title: String) {
        // An external console has no inventory credentials to unlock. Protected
        // inventory actions still request the vault through their normal path.
        self.vault_prompt = false;
        self.queue_connection(
            connections::Request {
                title,
                origin: Origin::Telnet(spec),
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            None,
        );
    }

    fn drain_remote_consoles(&mut self) {
        let mut requests = Vec::new();
        if let Some(rx) = &self.remote_consoles {
            while let Ok(request) = rx.try_recv() {
                requests.push(request);
                if requests.len() >= 32 {
                    break;
                }
            }
        }
        for request in requests {
            if let Ok(startup::Launch::Telnet { spec, title }) = startup::parse(&request.to_args())
            {
                self.open_telnet_console(spec, title);
            }
        }
    }

    fn new_local(&mut self) {
        self.queue_connection(
            connections::Request {
                title: "Local Shell".into(),
                origin: Origin::Local,
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            None,
        );
    }

    fn spawn_ssh(&mut self, spec: SshSpec, title: String) {
        self.queue_connection(
            connections::Request {
                title,
                origin: Origin::Ssh(spec),
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            None,
        );
    }

    fn poll_connections(&mut self) {
        for pending in std::mem::take(&mut self.pending_connections) {
            let result = match pending.task.poll() {
                Ok(None) => {
                    self.pending_connections.push(pending);
                    continue;
                }
                Ok(Some(result)) => result,
                Err(e) => Err(e.into()),
            };
            let mut opened = match result {
                Ok(provider) => provider,
                Err(e) => {
                    let err_str = e.to_string();
                    self.flash = format!("{}: {err_str}", pending.request.title);
                    if let Origin::Ssh(ref spec) = pending.request.origin {
                        if opsterm_core::host_trust::looks_like_host_key_failure(&err_str) {
                            self.host_key_prompt =
                                Some(ssh_trust::HostKeyPromptState::start_for_spec(
                                    spec.clone(),
                                    pending.request.target,
                                ));
                        }
                    }
                    if let Some(tab) = self
                        .sessions
                        .iter_mut()
                        .find(|s| Some(s.id) == pending.request.target)
                    {
                        tab.opening = false;
                        tab.exited = true;
                        tab.ended_at = Some(Instant::now());
                        tab.reconnect_tried = true;
                        tab.connection_error = Some(err_str);
                    }
                    continue;
                }
            };
            let request = pending.request;
            let replace = if let Some(target) = request.target {
                let Some(index) = self.sessions.iter().position(|s| s.id == target) else {
                    continue; // OpenedProvider cleans up a result for a closed tab.
                };
                Some(index)
            } else {
                None
            };
            let mut session = Session::new(
                request.title,
                opened.0.take().expect("opened provider"),
                request.dims.cols as usize,
                request.dims.rows as usize,
                request.saved.as_ref().map(|s| s.id.clone()),
                request.origin,
            );
            session.pending_interactive_fp = request.approved_host_key_fp;
            session.io_status = opened.1.take();
            if let Some(ctx) = &self.context {
                session.wake.bind(ctx);
            }
            if let Some(saved) = request.saved.as_ref() {
                session.tab_color = TabColor::from_tags(&saved.tags);
                if saved
                    .settings_override
                    .as_ref()
                    .and_then(|v| v.get("backspace"))
                    .and_then(|v| v.as_str())
                    == Some("bs")
                {
                    session.backspace = 0x08;
                }
            }
            let auto_log =
                self.ui_settings.auto_log_remote && !matches!(session.origin, Origin::Local);
            if auto_log && session.log_path.is_none() && replace.is_none() {
                session.toggle_log_with_options(
                    self.ui_settings.clean_audit_logs,
                    self.ui_settings.audit_log_timestamps,
                );
                if let Some(path) = session.log_path.clone() {
                    let log_id = format!("log-{}-{}", session.id, chrono_like_timestamp());
                    if self
                        .db
                        .record_log_start(
                            &log_id,
                            session.saved_id.as_deref(),
                            Some(&session.title),
                            &path,
                        )
                        .is_ok()
                    {
                        session.log_id = Some(log_id);
                    }
                }
            }
            if let Some(index) = replace {
                session.id = self.sessions[index].id;
                session.broadcast_selected = self.sessions[index].broadcast_selected;
                if self.sessions[index].tab_color != TabColor::None {
                    session.tab_color = self.sessions[index].tab_color;
                }
                let prev_attempt = self.sessions[index].reconnect_tracker.attempt;
                let mut tracker = self.sessions[index].reconnect_tracker.clone();
                tracker.next_retry_at = None;
                tracker.suppressed_by_user = false;
                tracker.touch_io();
                session.reconnect_tracker = tracker;

                // Preserve active session audit log across reconnects seamlessly.
                if self.sessions[index].log_path.is_some() {
                    session.log = self.sessions[index].log.clone();
                    session.log_path = self.sessions[index].log_path.clone();
                    session.log_id = self.sessions[index].log_id.clone();
                }

                // Preserve prior scrollback output + inject timestamped reconnect divider!
                if self.sessions[index].output_bytes > 0 {
                    let prior = self.sessions[index].full_scrollback_text();
                    if !prior.trim().is_empty() {
                        let crlf = prior.replace('\n', "\r\n");
                        session
                            .processor
                            .advance(&mut session.term, crlf.as_bytes());
                        let hms = opsterm_core::domain::now_local_hms_string();
                        let divider =
                            session_stability::format_reconnect_divider(&hms, prev_attempt);
                        session.processor.advance(&mut session.term, &divider);
                        session.output_bytes = self.sessions[index].output_bytes;
                    }
                }
                self.sessions[index] = session;
            } else {
                // A connection finishing later must not silently join a live broadcast.
                session.broadcast_selected = !self.broadcast;
                self.sessions.push(session);
                self.active = self.sessions.len() - 1;
            }
            let target = request
                .target
                .unwrap_or_else(|| self.sessions.last().unwrap().id);
            self.flash = "connection opened".into();
            if let Some(saved) = request.saved {
                self.apply_pager(&saved, target);
                if let Some(script) = saved
                    .settings_override
                    .as_ref()
                    .and_then(|o| o.get("loginScript"))
                    .and_then(|v| v.as_str())
                {
                    self.start_runner_for(target, script);
                }
            }
        }
        self.start_queued_connections();
    }

    fn open_saved(&mut self, saved: &SavedSession) {
        if let Some(index) = self.sessions.iter().position(|s| {
            s.saved_id.as_deref() == Some(saved.id.as_str()) && (s.opening || !s.exited)
        }) {
            self.active = index;
            self.terminal_focus = Some(self.sessions[index].id);
            return;
        }
        self.open_saved_new(saved);
    }

    fn open_saved_new(&mut self, saved: &SavedSession) {
        let credential_ref = saved.credential_ref.clone().filter(|r| !r.is_empty());
        if let Some(reference) = &credential_ref {
            if self.vault.is_none() && vault::is_locked_for(reference) {
                self.pending_vault_connect = Some(saved.clone());
                self.vault_prompt = true;
                self.vault_error = None;
                return;
            }
        }
        let secret = credential_ref
            .as_ref()
            .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
        let username = saved
            .username
            .clone()
            .filter(|u| !u.trim().is_empty())
            .or_else(|| {
                saved
                    .credential_ref
                    .as_deref()
                    .and_then(|r| self.db.get_credential(r).ok().flatten())
                    .and_then(|c| c.username)
                    .filter(|u| !u.trim().is_empty())
            });
        let origin = match saved.protocol.as_str() {
            "ssh" | "" => Origin::Ssh(SshSpec {
                host: saved.host.clone(),
                port: saved.port,
                username,
                identity_file: saved.identity_file.clone(),
                proxy_jump: saved.proxy_jump.clone(),
                name: Some(saved.name.clone()),
                term: Some("xterm-256color".into()),
                connect_timeout: Some(self.ui_settings.ssh_connect_timeout_secs),
                server_alive_interval: Some(self.ui_settings.ssh_keepalive_secs),
                x11_forwarding: false,
                forward_agent: false,
                compression: false,
                certificate_file: None,
                pkcs11_provider: None,
                engine: Some(
                    saved
                        .settings_override
                        .as_ref()
                        .and_then(|o| o.get("engine"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(&self.ui_settings.ssh_engine)
                        .to_string(),
                ),
                legacy_crypto: saved
                    .settings_override
                    .as_ref()
                    .and_then(|o| o.get("legacyCrypto"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                password: None,
            }),
            "telnet" => Origin::Telnet(TelnetSpec {
                host: saved.host.clone(),
                port: if saved.port == 0 { 23 } else { saved.port },
                username,
                term: Some("xterm-256color".into()),
                password: None,
            }),
            "serial" => Origin::Serial(serial_spec_from_saved(saved)),
            "local" => Origin::Local,
            other => {
                self.flash = format!("{other} is not supported in egui");
                return;
            }
        };
        let _ = self.db.touch_recent(Some(&saved.id), &saved.name);
        self.refresh_recent();
        self.queue_connection(
            connections::Request {
                title: saved.name.clone(),
                origin,
                saved: Some(saved.clone()),
                secret,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            None,
        );
    }

    fn ssh_spec_for_saved(&self, saved: &SavedSession) -> SshSpec {
        let username = saved
            .username
            .clone()
            .filter(|u| !u.trim().is_empty())
            .or_else(|| {
                saved
                    .credential_ref
                    .as_deref()
                    .and_then(|r| self.db.get_credential(r).ok().flatten())
                    .and_then(|c| c.username)
                    .filter(|u| !u.trim().is_empty())
            });
        let password = saved
            .credential_ref
            .as_deref()
            .filter(|r| !r.is_empty())
            .and_then(|r| self.vault.as_ref()?.get_secret(r));
        SshSpec {
            host: saved.host.clone(),
            port: saved.port,
            username,
            identity_file: saved.identity_file.clone(),
            proxy_jump: saved.proxy_jump.clone(),
            name: Some(saved.name.clone()),
            term: Some("xterm-256color".into()),
            connect_timeout: Some(self.ui_settings.ssh_connect_timeout_secs),
            server_alive_interval: Some(self.ui_settings.ssh_keepalive_secs),
            x11_forwarding: false,
            forward_agent: false,
            compression: false,
            certificate_file: None,
            pkcs11_provider: None,
            engine: Some(
                saved
                    .settings_override
                    .as_ref()
                    .and_then(|o| o.get("engine"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.ui_settings.ssh_engine)
                    .to_string(),
            ),
            legacy_crypto: saved
                .settings_override
                .as_ref()
                .and_then(|o| o.get("legacyCrypto"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            password,
        }
    }

    /// Queue one pager command; credentials and a live CLI prompt release it.
    fn apply_pager(&mut self, saved: &SavedSession, target: u64) {
        if let Some(command) = pager_command(&saved.settings_override) {
            let vendor = saved
                .settings_override
                .as_ref()
                .and_then(|v| v.get("pager"))
                .and_then(|v| v.as_str())
                .unwrap_or("none");
            if let Some(session) = self.sessions.iter_mut().find(|s| s.id == target) {
                session.startup_pager = Some(session_startup::Pager::new(vendor, command));
            }
        }
    }

    fn tick_startup_pagers(&mut self) {
        for session in &mut self.sessions {
            let Some(pager) = session.startup_pager.as_ref() else {
                continue;
            };
            if session.exited || !session.provider.is_alive() {
                session.startup_pager = None;
                continue;
            }
            if pager.expired() {
                session.startup_pager = None;
                self.flash =
                    "Pager setup skipped: no ready CLI prompt; send it manually if needed.".into();
                continue;
            }
            if session.opening
                || session.provider.is_authenticating()
                || self.runners.iter().any(|r| r.target == session.id)
            {
                continue;
            }
            if session
                .provider
                .authentication_output_barrier()
                .is_some_and(|barrier| session.output_bytes < barrier)
            {
                continue;
            }
            // Always inspect the live cursor, independently of history scrolling.
            let cursor = session.term.grid().cursor.point;
            if cursor.column.0 == 0 {
                continue;
            }
            let prompt = session.term.bounds_to_string(
                Point::new(cursor.line, Column(0)),
                Point::new(cursor.line, Column(cursor.column.0 - 1)),
            );
            if pager.ready(&prompt, session.output_bytes) {
                let bytes = session
                    .startup_pager
                    .take()
                    .expect("pending pager")
                    .into_bytes();
                if session.provider.write(&bytes).is_err() {
                    self.flash =
                        "Pager command could not be sent; reconnect or send it manually.".into();
                }
            }
        }
    }

    fn spawn_serial(&mut self, spec: SerialSpec, title: String) {
        self.queue_connection(
            connections::Request {
                title,
                origin: Origin::Serial(spec),
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            None,
        );
    }

    fn connect_quick(&mut self) {
        let spec = match quick_connect::parse(&self.quick) {
            Ok(spec) => spec,
            Err(error) => {
                self.flash = error;
                return;
            }
        };
        let title = spec
            .username
            .as_ref()
            .map(|u| format!("{u}@{}", spec.host))
            .unwrap_or_else(|| spec.host.clone());
        let _ = self.db.touch_recent(None, &title);
        self.refresh_recent();
        self.spawn_ssh(spec, title);
        self.quick.clear();
    }

    fn send_command(&mut self, with_enter: bool) {
        if self.close_input_blocked
            || self.close_confirmation.active()
            || self.connect_palette.is_some()
            || self.command_palette.is_some()
        {
            return;
        }
        let raw_text = self.command.clone();
        let mut bytes = command_input::normalize(&raw_text).into_bytes();
        if with_enter && !bytes.ends_with(b"\r") {
            bytes.push(b'\r');
        }
        if bytes.is_empty() {
            return;
        }
        if self.dispatch_command(&bytes) && with_enter {
            self.push_command_history(raw_text.trim());
            self.command.clear();
            self.command_history_cursor = None;
        }
    }

    fn push_command_history(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.command_history.last().map(String::as_str) != Some(text) {
            self.command_history.push(text.to_string());
            if self.command_history.len() > 100 {
                self.command_history.remove(0);
            }
        }
    }

    fn navigate_command_history(&mut self, older: bool) {
        if self.command_history.is_empty() {
            return;
        }
        let next = match self.command_history_cursor {
            None => {
                if older {
                    Some(self.command_history.len() - 1)
                } else {
                    None
                }
            }
            Some(idx) => {
                if older {
                    Some(idx.saturating_sub(1))
                } else if idx + 1 < self.command_history.len() {
                    Some(idx + 1)
                } else {
                    None
                }
            }
        };
        self.command_history_cursor = next;
        match next {
            Some(i) => self.command = self.command_history[i].clone(),
            None => self.command.clear(),
        }
    }

    fn dispatch_command(&mut self, bytes: &[u8]) -> bool {
        let targets: Vec<_> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(i, s)| {
                !s.exited
                    && s.provider.is_alive()
                    && if self.broadcast {
                        s.broadcast_selected
                    } else {
                        *i == self.active
                    }
            })
            .map(|(_, s)| s)
            .collect();
        if targets.is_empty() {
            self.flash = "No connected target selected; command kept in editor".into();
            return false;
        }
        let mut sent = 0;
        let mut failures = Vec::new();
        for target in targets {
            match target.provider.write(bytes) {
                Ok(()) => sent += 1,
                Err(e) => failures.push(format!("{}: {e}", target.title)),
            }
        }
        self.flash = if failures.is_empty() {
            format!("Queued for {sent} session(s)")
        } else {
            format!("Queued for {sent}; failed: {}", failures.join("; "))
        };
        failures.is_empty()
    }

    fn send_raw(&mut self, text: &str) {
        let mut bytes = command_input::normalize(text).into_bytes();
        if !bytes.ends_with(b"\r") {
            bytes.push(b'\r');
        }
        self.dispatch_command(&bytes);
    }

    /// Resolve the two split panes to session indices. Panes are remembered by
    /// session id, so focusing either pane never swaps them. A tab activated
    /// elsewhere (tab bar, palette) that is not visible replaces the first pane.
    fn resolve_split_panes(&mut self) -> Option<(usize, usize)> {
        let n = self.sessions.len();
        if n < 2 {
            return None;
        }
        let active = self.active.min(n - 1);
        let find = |id: u64| self.sessions.iter().position(|s| s.id == id);
        let (mut a, mut b) = self
            .split_panes
            .and_then(|(a, b)| Some((find(a)?, find(b)?)))
            .filter(|(a, b)| a != b)
            // First entry into split: keep tab order (earlier tab on the left).
            .unwrap_or(if active + 1 < n {
                (active, active + 1)
            } else {
                (active - 1, active)
            });
        if active != a && active != b {
            a = active;
        }
        if a == b {
            b = (a + 1) % n;
        }
        self.split_panes = Some((self.sessions[a].id, self.sessions[b].id));
        Some((a, b))
    }

    fn apply_pane_actions(&mut self, actions: Vec<PaneAction>) {
        for action in actions {
            match action {
                PaneAction::Focus(i) => self.focus_tab(i),
                PaneAction::Assign(kind, i) => {
                    if let Some((a, b)) = self.resolve_split_panes() {
                        let (a, b) = match kind {
                            PaneKind::SplitPrimary if i == b => (b, a),
                            PaneKind::SplitPrimary => (i, b),
                            PaneKind::SplitSecondary if i == a => (b, a),
                            PaneKind::SplitSecondary => (a, i),
                            PaneKind::Grid => (a, b),
                        };
                        self.split_panes = Some((self.sessions[a].id, self.sessions[b].id));
                        self.focus_tab(i);
                    }
                }
                PaneAction::Swap => {
                    if let Some((a, b)) = self.split_panes {
                        self.split_panes = Some((b, a));
                    }
                }
                PaneAction::FlipDirection => {
                    self.split_dir = match self.split_dir {
                        SplitDirection::Vertical => SplitDirection::Horizontal,
                        SplitDirection::Horizontal => SplitDirection::Vertical,
                    };
                }
                PaneAction::CloseSplit => self.split = false,
                PaneAction::Maximize(i) => {
                    self.grid = false;
                    self.split = false;
                    self.focus_tab(i);
                }
                PaneAction::ToggleBroadcast(i) => {
                    if let Some(s) = self.sessions.get_mut(i) {
                        s.broadcast_selected = !s.broadcast_selected;
                    }
                }
            }
        }
    }

    /// One terminal pane in a split or grid: a fixed-height header strip and the
    /// terminal below it, both confined to `rect`.
    fn pane_view(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        idx: usize,
        kind: PaneKind,
    ) -> Vec<PaneAction> {
        let mut actions = Vec::new();
        if let Some(session) = self.sessions.get_mut(idx) {
            session.unread_activity = false;
        }
        let Some(session) = self.sessions.get(idx) else {
            return actions;
        };
        self.visible_session_ids.insert(session.id);
        let is_active = idx == self.active;
        let title = session.title.clone();
        let proto = session.origin.protocol().to_string();
        let alive = !session.exited && !session.opening;
        let in_sync = session.broadcast_selected;
        let dot = session
            .tab_color
            .color()
            .unwrap_or_else(|| if alive { ok() } else { muted() });
        let mirrored = self.sync_input && (in_sync || is_active);
        let show_b = self.sync_input || self.broadcast;
        let titles: Vec<String> = if kind == PaneKind::Grid {
            Vec::new()
        } else {
            self.sessions.iter().map(|s| s.title.clone()).collect()
        };
        let frame_color = if is_active {
            accent()
        } else if mirrored {
            tint(warn(), 150)
        } else {
            border()
        };
        let header_h = metrics().compact_btn_h;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                ui.set_clip_rect(rect.intersect(ui.clip_rect()));
                ui.painter().rect_filled(rect, 0.0, bg());
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.0, frame_color),
                    egui::StrokeKind::Inside,
                );
                let inner = rect.shrink2(Vec2::new(6.0, 3.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(Layout::top_down(Align::Min)),
                    |ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), header_h),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_min_size(Vec2::new(ui.available_width(), header_h));
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    match kind {
                                        PaneKind::Grid => {
                                            if ui
                                                .compact("⛶")
                                                .on_hover_text("Maximize this pane")
                                                .clicked()
                                            {
                                                actions.push(PaneAction::Maximize(idx));
                                            }
                                        }
                                        PaneKind::SplitSecondary => {
                                            if ui
                                                .compact("×")
                                                .on_hover_text("Close split")
                                                .clicked()
                                            {
                                                actions.push(PaneAction::CloseSplit);
                                            }
                                            if ui
                                                .compact(match self.split_dir {
                                                    SplitDirection::Vertical => "⬍",
                                                    SplitDirection::Horizontal => "⬌",
                                                })
                                                .on_hover_text("Switch side-by-side / stacked")
                                                .clicked()
                                            {
                                                actions.push(PaneAction::FlipDirection);
                                            }
                                            if ui
                                                .compact("Swap")
                                                .on_hover_text("Swap panes")
                                                .clicked()
                                            {
                                                actions.push(PaneAction::Swap);
                                            }
                                        }
                                        PaneKind::SplitPrimary => {}
                                    }
                                    if show_b
                                        && status_pill(
                                            ui,
                                            "B",
                                            in_sync,
                                            warn(),
                                            "Include this pane in Sync / Broadcast",
                                        )
                                        .clicked()
                                    {
                                        actions.push(PaneAction::ToggleBroadcast(idx));
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        status_dot(ui, dot, 2.5);
                                        protocol_badge(ui, &proto);
                                        if kind == PaneKind::Grid {
                                            let label = ui
                                                .add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&title)
                                                            .small()
                                                            .strong()
                                                            .color(if is_active {
                                                                text_c()
                                                            } else {
                                                                muted()
                                                            }),
                                                    )
                                                    .selectable(false)
                                                    .truncate()
                                                    .sense(egui::Sense::click()),
                                                )
                                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if label.clicked() {
                                                actions.push(PaneAction::Focus(idx));
                                            }
                                        } else {
                                            let width = ui.available_width().clamp(80.0, 220.0);
                                            egui::ComboBox::from_id_salt(("pane-pick", kind as u8))
                                                .selected_text(
                                                    egui::RichText::new(truncate_label(&title, 30))
                                                        .small()
                                                        .strong()
                                                        .color(if is_active {
                                                            text_c()
                                                        } else {
                                                            muted()
                                                        }),
                                                )
                                                .width(width)
                                                .show_ui(ui, |ui| {
                                                    for (i, t) in titles.iter().enumerate() {
                                                        if ui
                                                            .selectable_label(
                                                                i == idx,
                                                                truncate_label(t, 36),
                                                            )
                                                            .clicked()
                                                        {
                                                            actions
                                                                .push(PaneAction::Assign(kind, i));
                                                        }
                                                    }
                                                });
                                        }
                                    });
                                });
                            },
                        );
                        let y = ui.cursor().top() + 1.0;
                        ui.painter()
                            .hline(inner.x_range(), y, Stroke::new(1.0, border()));
                        ui.add_space(4.0);
                        self.terminal_pane(ui, idx);
                    },
                );
            },
        );
        actions
    }

    /// Terminal grid + keyboard input + mouse selection, drawn inside the card.
    fn terminal_pane(&mut self, ui: &mut egui::Ui, idx: usize) {
        if self.sessions.is_empty() {
            let mut open_local = false;
            let mut open_connect = false;
            let mut open_palette = false;
            let mut open_toolbox = false;
            let mut restore_prev = false;
            let mut dismiss_prev = false;
            let prev_summary = self
                .recoverable_snapshot
                .as_ref()
                .map(|s| s.summary_label());
            let mut connect_dev: Option<SavedSession> = None;
            let favs: Vec<SavedSession> = self
                .devices
                .iter()
                .filter(|d| d.is_favorite)
                .take(8)
                .cloned()
                .collect();
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    card_frame().show(ui, |ui| {
                        ui.set_max_width(480.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                egui::RichText::new("OpsTerm")
                                    .size(20.0)
                                    .strong()
                                    .color(text_c()),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Multi-session NOC & Systems Terminal · SSH · Telnet · Serial · Local",
                                )
                                .small()
                                .color(muted()),
                            );
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.add(primary_button("Connect… (Ctrl+T)")).clicked() {
                                    open_connect = true;
                                }
                                if ui.compact("Local shell").clicked() {
                                    open_local = true;
                                }
                                if ui.compact("Command Palette (⌘K)").clicked() {
                                    open_palette = true;
                                }
                                if ui.compact("Network Toolbox").clicked() {
                                    open_toolbox = true;
                                }
                            });
                            if let Some(ref summary) = prev_summary {
                                ui.add_space(8.0);
                                egui::Frame::NONE
                                    .fill(tint(accent(), 22))
                                    .stroke(Stroke::new(1.0, accent()))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(10, 6))
                                    .show(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            pill(ui, "RECOVERY", accent());
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "Last session: {summary}"
                                                ))
                                                .small()
                                                .color(text_c()),
                                            );
                                            if ui.add(primary_button("Restore Session")).clicked() {
                                                restore_prev = true;
                                            }
                                            if ui.compact("Dismiss").clicked() {
                                                dismiss_prev = true;
                                            }
                                        });
                                    });
                            }
                            if !favs.is_empty() {
                                ui.add_space(8.0);
                                ui.separator();
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new("PINNED FAVORITES")
                                        .font(FontId::proportional(10.5))
                                        .strong()
                                        .color(muted()),
                                );
                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    for dev in &favs {
                                        if ui
                                            .compact(format!("★ {}", truncate_label(&dev.name, 24)))
                                            .on_hover_text(format!(
                                                "{} · {}:{}",
                                                dev.protocol.to_uppercase(),
                                                dev.host,
                                                dev.port
                                            ))
                                            .clicked()
                                        {
                                            connect_dev = Some(dev.clone());
                                        }
                                    }
                                });
                            }
                        });
                    });
                });
            });
            if open_local {
                self.new_local();
            } else if open_connect {
                self.open_connect_palette();
            } else if open_palette {
                self.open_command_palette();
            } else if open_toolbox {
                self.show_toolbox = true;
            } else if restore_prev {
                self.restore_crash_recovery_snapshot();
            } else if dismiss_prev {
                self.dismiss_crash_recovery_snapshot();
            } else if let Some(dev) = connect_dev {
                self.open_saved(&dev);
            }
            return;
        }
        let idx = idx.min(self.sessions.len() - 1);
        if self.sessions[idx.min(self.sessions.len() - 1)].opening {
            let idx = idx.min(self.sessions.len() - 1);
            let title = self.sessions[idx].title.clone();
            let saved = self.sessions[idx]
                .saved_id
                .as_deref()
                .and_then(|id| self.devices.iter().find(|d| d.id == id));
            let subtitle = saved
                .map(|s| format!("{} · {}:{}", s.protocol.to_uppercase(), s.host, s.port))
                .unwrap_or_else(|| "Starting terminal…".into());
            let mut cancel = false;
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.32).max(12.0));
                ui.spinner();
                ui.add_space(12.0);
                ui.heading(title);
                ui.label(egui::RichText::new(subtitle).color(muted()));
                ui.label(egui::RichText::new("Connecting…").color(muted()));
                ui.add_space(8.0);
                cancel = ui.button("Cancel").clicked();
            });
            if cancel {
                self.close_tab(idx);
            }
            return;
        }
        if let Some(error) = self.sessions[idx.min(self.sessions.len() - 1)]
            .connection_error
            .clone()
        {
            let idx = idx.min(self.sessions.len() - 1);
            let title = self.sessions[idx].title.clone();
            let proto = self.sessions[idx].origin.protocol().to_lowercase();
            let target_str = self.sessions[idx].origin.target();
            let saved_idx = self.sessions[idx]
                .saved_id
                .as_deref()
                .and_then(|sid| self.devices.iter().position(|d| d.id == sid));
            let remote_host = match &self.sessions[idx].origin {
                Origin::Ssh(s) => Some(s.host.clone()),
                Origin::Telnet(t) => Some(t.host.clone()),
                _ => None,
            };
            let ssh_target = match &self.sessions[idx].origin {
                Origin::Ssh(spec) => Some((spec.clone(), self.sessions[idx].id)),
                _ => None,
            };
            let needs_legacy_crypto = ssh_target.as_ref().is_some_and(|(sp, _)| {
                !sp.legacy_crypto
                    && opsterm_core::security::looks_like_legacy_crypto_mismatch(&error)
            });
            let (headline, detail) = humanize_connection_error(&error);
            let mut retry = false;
            let mut enable_legacy = false;
            let mut close_failed = false;
            let mut edit_dev: Option<usize> = None;
            let mut ping_target: Option<String> = None;
            let mut trace_target: Option<String> = None;
            let mut probe_hk = None;
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.22).max(16.0));
                card_frame().show(ui, |ui| {
                    ui.set_max_width(510.0);
                    ui.horizontal(|ui| {
                        pill(ui, "OFFLINE", danger());
                        protocol_badge(ui, &proto);
                        ui.label(egui::RichText::new(&title).strong().color(text_c()));
                        ui.label(
                            egui::RichText::new(&target_str)
                                .small()
                                .monospace()
                                .color(muted()),
                        );
                    });
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Connection failed")
                            .size(15.5)
                            .strong()
                            .color(text_c()),
                    );
                    ui.label(egui::RichText::new(headline).color(warn()));
                    ui.add_space(4.0);
                    egui::Frame::NONE
                        .fill(bg())
                        .stroke(Stroke::new(1.0, border()))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                egui::RichText::new(detail)
                                    .small()
                                    .monospace()
                                    .color(muted()),
                            );
                        });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if needs_legacy_crypto
                            && ui
                                .add(primary_button("Enable Legacy Crypto & Retry"))
                                .on_hover_text(
                                    "Allow SHA-1 KEX, ssh-rsa, and CBC ciphers for this legacy router",
                                )
                                .clicked()
                        {
                            enable_legacy = true;
                        } else if ui.add(primary_button("Try again")).clicked() {
                            retry = true;
                        }
                        if let Some((ref spec, sid)) = ssh_target {
                            if ui.compact("Inspect Host Key…").clicked() {
                                probe_hk = Some((spec.clone(), sid));
                            }
                        }
                        if let Some(ref h) = remote_host {
                            if ui
                                .compact("Ping")
                                .on_hover_text(format!("Ping {h}"))
                                .clicked()
                            {
                                ping_target = Some(h.clone());
                            }
                            if ui
                                .compact("Traceroute")
                                .on_hover_text(format!("Traceroute {h}"))
                                .clicked()
                            {
                                trace_target = Some(h.clone());
                            }
                        }
                        if let Some(di) = saved_idx {
                            if ui.compact("Edit Device…").clicked() {
                                edit_dev = Some(di);
                            }
                        }
                        if ui.add(danger_ghost_button("Close Tab")).clicked() {
                            close_failed = true;
                        }
                    });
                });
            });
            if enable_legacy {
                self.enable_legacy_crypto_and_retry(idx);
            } else if retry {
                self.reconnect_at(idx);
            } else if close_failed {
                self.close_tab(idx);
            } else if let Some(di) = edit_dev {
                if let Some(dev) = self.devices.get(di) {
                    self.editor = Some(EditorState::from_saved(dev));
                }
            } else if let Some(h) = ping_target {
                self.ping_host = h;
                self.toolbox_tab = net_tools::ToolTab::Ping;
                self.show_toolbox = true;
                self.run_ping();
            } else if let Some(h) = trace_target {
                self.trace_host = h;
                self.toolbox_tab = net_tools::ToolTab::Traceroute;
                self.show_toolbox = true;
                self.run_trace();
            } else if let Some((spec, sid)) = probe_hk {
                self.host_key_prompt = Some(ssh_trust::HostKeyPromptState::start_for_spec(
                    spec,
                    Some(sid),
                ));
            }
            return;
        }
        let ctx = ui.ctx().clone();
        let active = idx.min(self.sessions.len() - 1);
        let font = FontId::monospace(self.font_size);
        let measured = ui
            .painter()
            .layout_no_wrap("M".to_owned(), font.clone(), text_c())
            .size();
        let cell_w = ui.fonts_mut(|f| f.glyph_width(&font, 'M')).max(2.0);
        let cell_h = if measured.y.is_finite() && measured.y >= 4.0 {
            measured.y
        } else {
            17.0
        };
        let avail = ui.available_size();
        let gutter_w = if self.show_timestamps && avail.x >= 220.0 {
            66.0
        } else {
            0.0
        };
        let cols =
            (((avail.x - gutter_w).max(cell_w * 2.0) / cell_w).floor() as usize).clamp(2, 400);
        let rows = ((avail.y / cell_h).floor() as usize).clamp(1, 200);

        self.sessions[active].resize(cols, rows);
        self.sessions[active].cell_width = cell_w;
        self.sessions[active].cell_height = cell_h;

        // Place the grid where the next widget goes (below any pane header or
        // find bar), never at the top of the parent, or it paints over them.
        let raw_origin = ui.available_rect_before_wrap().min;
        let origin = Pos2::new(raw_origin.x + gutter_w, raw_origin.y);
        let full_rect = Rect::from_min_size(
            raw_origin,
            Vec2::new(gutter_w + cols as f32 * cell_w, rows as f32 * cell_h),
        );
        let grid = Rect::from_min_size(
            origin,
            Vec2::new(cols as f32 * cell_w, rows as f32 * cell_h),
        );
        let resp = ui.allocate_rect(full_rect, egui::Sense::click_and_drag());
        if !self.close_input_blocked
            && self.connect_palette.is_none()
            && active == self.active
            && self.terminal_focus == Some(self.sessions[active].id)
        {
            resp.request_focus();
            self.terminal_focus = None;
        }
        if resp.has_focus() {
            ctx.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    resp.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                );
            });
        }

        self.sessions[active].reconcile_pointer_modes(false);

        // DECSET 1004 focus reporting, expected by vim/neovim, tmux and
        // shell-integration scripts.
        let focused = resp.has_focus();
        let wants_focus = self.sessions[active]
            .term
            .mode()
            .contains(TermMode::FOCUS_IN_OUT);
        let previous_focus = self.sessions[active].reported_focus;
        if wants_focus && focused != previous_focus && !self.sessions[active].exited {
            let sequence: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
            self.sessions[active].write_pointer_or_focus(sequence);
        }
        self.sessions[active].reported_focus = focused;

        let scroll_pixels = self.sessions[active].scroll_pixels;
        let mut display_offset = self.sessions[active]
            .term
            .renderable_content()
            .display_offset as i32;
        let cell_of = |pos: Pos2| -> (usize, i32) {
            let c =
                (((pos.x - origin.x) / cell_w).floor() as i64).clamp(0, cols as i64 - 1) as usize;
            let r = (((pos.y - origin.y - scroll_pixels) / cell_h).floor() as i32)
                .clamp(if scroll_pixels > 0.0 { -1 } else { 0 }, rows as i32 - 1);
            (c, r)
        };
        let cell_at = |pos: Pos2, offset: i32| -> Point {
            let (c, r) = cell_of(pos);
            Point::new(Line(r - offset), Column(c))
        };
        let pointer = ctx.input(|i| i.pointer.clone());
        let pointer_pos = pointer.interact_pos();
        let shift_held = ctx.input(|i| i.modifiers.shift);
        let mode = *self.sessions[active].term.mode();
        let mouse_mode = mode.intersects(TermMode::MOUSE_MODE);
        // Shift is the standard escape hatch: it selects locally even while a
        // full-screen application has mouse reporting enabled.
        let report_mouse = mouse_mode && !shift_held;
        let sgr_mouse = mode.contains(TermMode::SGR_MOUSE);

        if resp.hovered() {
            let ratio = self.terminal_scroll_speed / self.scroll_speed.max(1.0);
            let delta = ctx.input_mut(|i| {
                let value = i.smooth_scroll_delta.y;
                i.smooth_scroll_delta.y = 0.0;
                value
            });
            if report_mouse && delta != 0.0 {
                if let Some(pos) = pointer_pos.filter(|pos| grid.contains(*pos)) {
                    let (column, row) = cell_of(pos);
                    let button = if delta > 0.0 { 64 } else { 65 };
                    let steps = ((delta.abs() / 40.0).ceil() as usize).clamp(1, 3);
                    let sequence = mouse_sequence(button, column, row, false, sgr_mouse, &ctx);
                    for _ in 0..steps {
                        self.sessions[active].write_pointer_or_focus(&sequence);
                    }
                }
            } else if delta != 0.0
                && mode.contains(TermMode::ALT_SCREEN)
                && mode.contains(TermMode::ALTERNATE_SCROLL)
            {
                // Alternate-scroll: full-screen TUIs without mouse reporting
                // (ncdu, htop, less inside tmux) expect wheel as arrow keys.
                let key = if delta > 0.0 {
                    egui::Key::ArrowUp
                } else {
                    egui::Key::ArrowDown
                };
                let steps = ((delta.abs() / 40.0).ceil() as usize).clamp(1, 3);
                if let Some(sequence) = self.sessions[active].key_bytes(key, egui::Modifiers::NONE)
                {
                    for _ in 0..steps {
                        let _ = self.sessions[active].write(&sequence);
                    }
                }
            } else {
                self.sessions[active].scroll_by_pixels(delta * ratio, cell_h);
            }
        }
        if let Some(pos) = pointer_pos {
            if pointer.primary_pressed() && resp.hovered() && grid.contains(pos) {
                resp.request_focus();
                self.active = active;
                if report_mouse {
                    let (column, row) = cell_of(pos);
                    let sequence = mouse_sequence(0, column, row, false, sgr_mouse, &ctx);
                    self.sessions[active].write_pointer_or_focus(&sequence);
                } else {
                    let session = &mut self.sessions[active];
                    let cell = cell_at(pos, display_offset);
                    if shift_held && session.sel_anchor.is_some() {
                        session.sel_head = Some(cell);
                        session.sel_mode = SelMode::Char;
                        session.selecting = true;
                    } else {
                        session.sel_anchor = Some(cell);
                        session.sel_head = Some(cell);
                        session.sel_mode = SelMode::Char;
                        session.selecting = true;
                    }
                    session.sel_scroll_at = None;
                }
            }
            if report_mouse
                && resp.hovered()
                && grid.contains(pos)
                && (focused || pointer.primary_down())
                && (mode.contains(TermMode::MOUSE_MOTION)
                    || (mode.contains(TermMode::MOUSE_DRAG) && pointer.primary_down()))
            {
                let (column, row) = cell_of(pos);
                if self.sessions[active].mouse_cell != Some((column, row)) {
                    self.sessions[active].mouse_cell = Some((column, row));
                    let button = if pointer.primary_down() { 32 } else { 32 + 3 };
                    let sequence = mouse_sequence(button, column, row, false, sgr_mouse, &ctx);
                    self.sessions[active].write_pointer_or_focus(&sequence);
                }
            } else if !resp.hovered() || !grid.contains(pos) {
                self.sessions[active].mouse_cell = None;
            }
            if self.sessions[active].selecting {
                let top = origin.y;
                let bottom = origin.y + rows as f32 * cell_h;
                let session = &mut self.sessions[active];
                if pos.y < top || pos.y > bottom {
                    let now = Instant::now();
                    if session
                        .sel_scroll_at
                        .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(45))
                    {
                        // Positive display offsets reveal older scrollback; negative
                        // deltas return toward live output.
                        let delta = if pos.y < top { 1 } else { -1 };
                        session
                            .term
                            .scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
                        session.sel_scroll_at = Some(now);
                    }
                    ctx.request_repaint_after(Duration::from_millis(16));
                    display_offset = session.term.renderable_content().display_offset as i32;
                } else {
                    session.sel_scroll_at = None;
                }
                session.sel_head = Some(cell_at(pos, display_offset));
            }
            if pointer.primary_released() {
                if report_mouse && resp.hovered() && grid.contains(pos) {
                    let (column, row) = cell_of(pos);
                    let sequence = mouse_sequence(0, column, row, true, sgr_mouse, &ctx);
                    self.sessions[active].write_pointer_or_focus(&sequence);
                } else if self.sessions[active].selecting {
                    let session = &mut self.sessions[active];
                    session.selecting = false;
                    session.sel_scroll_at = None;
                    if session.sel_mode == SelMode::Char && session.sel_anchor == session.sel_head {
                        session.clear_selection();
                    }
                }
                if !report_mouse && self.ui_settings.copy_on_select {
                    let text = self.sessions[active].selection_text();
                    self.copy_to_clipboard(&ctx, text);
                }
            }
        }
        if let Some(pos) = pointer_pos {
            if resp.triple_clicked() {
                let (_, r) = cell_of(pos);
                let line = r - display_offset;
                let session = &mut self.sessions[active];
                session.sel_anchor = Some(Point::new(Line(line), Column(0)));
                session.sel_head = Some(Point::new(Line(line), Column(cols.saturating_sub(1))));
                session.sel_mode = SelMode::Line;
                session.selecting = false;
            } else if resp.double_clicked() {
                let (c, r) = cell_of(pos);
                let line = r - display_offset;
                let session = &mut self.sessions[active];
                let cell = Point::new(Line(line), Column(c));
                session.sel_anchor = Some(cell);
                session.sel_head = Some(cell);
                session.sel_mode = SelMode::Word;
                session.selecting = false;
                let word = session.selection_text();
                self.copy_to_clipboard(&ctx, word);
            }
        }
        if resp.clicked() {
            resp.request_focus();
            self.active = active;
        }
        let mut pointer_over_overlay = false;

        let sel = self.sessions[active].selection();
        let hover = if resp.hovered() && self.sessions[active].sel_anchor.is_none() {
            pointer_pos
                .filter(|pos| grid.contains(*pos))
                .and_then(|pos| {
                    let cell = cell_at(pos, display_offset);
                    // Blank cells and separators are not words; highlighting
                    // them looks like a second, stray cursor.
                    let (start, end) =
                        self.sessions[active].hover_word(cell.line.0, cell.column.0)?;
                    Some((
                        Point::new(cell.line, Column(start)),
                        Point::new(cell.line, Column(end)),
                    ))
                })
        } else {
            None
        };

        self.mark_ui_stage(responsiveness::Stage::TerminalPaint);
        if gutter_w > 0.0 {
            let gutter_rect =
                Rect::from_min_size(raw_origin, Vec2::new(gutter_w - 4.0, rows as f32 * cell_h));
            let gp = ui.painter_at(gutter_rect);
            gp.rect_filled(gutter_rect, 0.0, panel());
            gp.vline(
                gutter_rect.right() - 1.0,
                gutter_rect.y_range(),
                Stroke::new(1.0, border()),
            );
            let ts_font = FontId::monospace((self.font_size - 3.0).clamp(9.5, 12.0));
            for sr in 0..rows as i32 {
                let line = sr - display_offset;
                if let Some(ts) = self.sessions[active].timestamp_for_line(line) {
                    let y = raw_origin.y + sr as f32 * cell_h + scroll_pixels;
                    if y + cell_h > gutter_rect.top() && y < gutter_rect.bottom() {
                        gp.text(
                            Pos2::new(raw_origin.x + 4.0, y + 1.0),
                            Align2::LEFT_TOP,
                            ts,
                            ts_font.clone(),
                            muted(),
                        );
                    }
                }
            }
        }
        terminal_render::paint_ex(
            ui,
            &self.sessions[active],
            terminal_render::Paint {
                origin,
                colors: self.ui_settings.terminal_appearance.colors(bg(), text_c()),
                font: font.clone(),
                cell: Vec2::new(cell_w, cell_h),
                selection: sel,
                hover,
                rules: if self.highlight { &self.hl_rules } else { &[] },
                search: &self.search,
                search_case: self.search_case,
                search_regex: self.search_regex,
                search_active_line: if active == self.active {
                    self.search_active_line
                } else {
                    None
                },
            },
            self.smart_cli_highlight,
        );

        // Keyboard Hint Mode overlay (`Ctrl+Shift+O`) on the active pane.
        if active == self.active {
            if let Some(hint_state) = self.hint_mode.clone() {
                let overlay_painter = ui.painter_at(grid);
                let prefix = hint_state.typed.to_ascii_lowercase();
                for target in &hint_state.targets {
                    if !prefix.is_empty() && !target.code.starts_with(&prefix) {
                        continue;
                    }
                    let tx = origin.x + target.col_start as f32 * cell_w;
                    let ty = origin.y + target.screen_row as f32 * cell_h;
                    let tok_w = ((target.col_end.saturating_sub(target.col_start) + 1) as f32
                        * cell_w)
                        .max(cell_w);
                    let hl_rect = Rect::from_min_size(Pos2::new(tx, ty), Vec2::new(tok_w, cell_h));
                    overlay_painter.rect_filled(hl_rect, 2.0, tint(accent(), 52));
                    overlay_painter.rect_stroke(
                        hl_rect,
                        2.0,
                        Stroke::new(1.0, accent()),
                        egui::StrokeKind::Inside,
                    );
                    let badge_w = (target.code.len() as f32 * 8.5 + 10.0).max(18.0);
                    let badge_rect = Rect::from_min_size(
                        Pos2::new(tx, ty),
                        Vec2::new(badge_w, cell_h.min(18.0)),
                    );
                    overlay_painter.rect_filled(badge_rect, 3.0, warn());
                    overlay_painter.text(
                        badge_rect.center(),
                        Align2::CENTER_CENTER,
                        target.code.to_uppercase(),
                        FontId::monospace(11.0),
                        bg(),
                    );
                }
                let banner_text = if let Some(ref picked) = hint_state.picked {
                    format!(
                        "[{}] {}  ·  [Enter/C] Copy  [I] Insert  [P] Ping  [T] Trace  [S] SSH  [N] Subnet  [Esc] Close",
                        picked.kind.badge(),
                        picked.text
                    )
                } else {
                    format!(
                        "HINT MODE ({} token(s)) · Type badge code [{}] · Esc to cancel",
                        hint_state.targets.len(),
                        hint_state.typed.to_uppercase()
                    )
                };
                let bar_rect = Rect::from_min_size(
                    Pos2::new(grid.left() + 8.0, grid.top() + 6.0),
                    Vec2::new((grid.width() - 16.0).clamp(120.0, 660.0), 24.0),
                );
                overlay_painter.rect_filled(bar_rect, 5.0, card());
                overlay_painter.rect_stroke(
                    bar_rect,
                    5.0,
                    Stroke::new(1.0, accent()),
                    egui::StrokeKind::Inside,
                );
                overlay_painter.text(
                    Pos2::new(bar_rect.left() + 8.0, bar_rect.center().y),
                    Align2::LEFT_CENTER,
                    banner_text,
                    FontId::monospace(11.0),
                    text_c(),
                );
            }
        }

        // Floating interactive OpenSSH host-key verification bar (for passwordless / Quick Connect PTY prompts).
        let mut hk_accept_inline = false;
        let mut hk_reject_inline = false;
        let mut hk_inspect_inline: Option<(SshSpec, u64)> = None;
        if self.sessions[active].has_interactive_host_key_prompt()
            && grid.width() >= 280.0
            && grid.height() >= 80.0
        {
            let top_y = grid.top() + if self.hint_mode.is_some() { 36.0 } else { 8.0 };
            let bar_max = Rect::from_min_size(
                Pos2::new(grid.left() + 10.0, top_y),
                Vec2::new((grid.width() - 20.0).min(560.0), 34.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(bar_max)
                    .id_salt(("hk-inline-prompt", self.sessions[active].id)),
            );
            let hk_frame = egui::Frame::NONE
                .fill(card())
                .stroke(Stroke::new(1.0, warn()))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::symmetric(8, 5))
                .show(&mut child, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        pill(ui, "HOST KEY", warn());
                        ui.label(
                            egui::RichText::new("Verify SSH host key?")
                                .small()
                                .strong()
                                .color(text_c()),
                        );
                        if ui.add(primary_button("Trust & Continue")).clicked() {
                            hk_accept_inline = true;
                        }
                        if let Origin::Ssh(ref spec) = self.sessions[active].origin {
                            if ui.compact("Inspect…").clicked() {
                                hk_inspect_inline = Some((spec.clone(), self.sessions[active].id));
                            }
                        }
                        if ui.add(danger_ghost_button("Reject")).clicked() {
                            hk_reject_inline = true;
                        }
                    });
                });
            if pointer_pos.is_some_and(|pos| hk_frame.response.rect.contains(pos)) {
                pointer_over_overlay = true;
            }
        }

        // Floating Paced Multi-Line Paste progress bar (`Stop Paste (Esc)`).
        let mut stop_paced_paste = false;
        if let Some(ref job) = self.active_paced_paste {
            if (job.sync_broadcast || job.target_session_id == self.sessions[active].id)
                && grid.width() >= 240.0
            {
                let (sent, total) = job.progress();
                let bar_rect = Rect::from_min_size(
                    Pos2::new(
                        (grid.center().x - 135.0).max(grid.left() + 8.0),
                        grid.top() + 8.0,
                    ),
                    Vec2::new(270.0, 28.0),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bar_rect)
                        .id_salt(("paced-paste-bar", self.sessions[active].id)),
                );
                let paste_frame = egui::Frame::NONE
                    .fill(card())
                    .stroke(Stroke::new(1.0, accent()))
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(&mut child, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            pill(ui, "PACED PASTE", accent());
                            ui.label(
                                egui::RichText::new(format!("Line {sent}/{total}"))
                                    .small()
                                    .monospace()
                                    .color(text_c()),
                            );
                            if ui.add(danger_ghost_button("Stop (Esc)")).clicked() {
                                stop_paced_paste = true;
                            }
                        });
                    });
                if pointer_pos.is_some_and(|pos| paste_frame.response.rect.contains(pos)) {
                    pointer_over_overlay = true;
                }
            }
        }
        if stop_paced_paste {
            self.active_paced_paste = None;
            self.toast = Some(("Stopped multi-line paste".into(), Instant::now()));
        }

        // Floating bottom bar when a remote (SSH / Telnet / Serial) PTY process has exited.
        let mut exited_reconnect = false;
        let mut exited_enable_legacy = false;
        let mut exited_cancel_auto = false;
        let mut exited_close = false;
        let mut exited_inspect_hk: Option<(SshSpec, u64)> = None;
        let mut exited_ping: Option<String> = None;
        if self.sessions[active].exited
            && self.sessions[active].connection_error.is_none()
            && !matches!(self.sessions[active].origin, Origin::Local)
            && grid.width() >= 250.0
            && grid.height() >= 90.0
        {
            let retry_in = self.sessions[active]
                .reconnect_tracker
                .remaining_secs(Instant::now());
            let retry_num = self.sessions[active].reconnect_tracker.attempt + 1;
            let pty_legacy_mismatch = match &self.sessions[active].origin {
                Origin::Ssh(sp) if !sp.legacy_crypto => {
                    let tail = self.sessions[active].full_scrollback_text();
                    opsterm_core::security::looks_like_legacy_crypto_mismatch(&tail)
                }
                _ => false,
            };
            let bar_max = Rect::from_min_size(
                Pos2::new(grid.left() + 10.0, grid.bottom() - 36.0),
                Vec2::new((grid.width() - 130.0).clamp(230.0, 620.0), 30.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(bar_max)
                    .id_salt(("exited-remote-bar", self.sessions[active].id)),
            );
            let exited_frame = egui::Frame::NONE
                .fill(card())
                .stroke(Stroke::new(1.0, border_strong()))
                .corner_radius(CornerRadius::same(7))
                .inner_margin(Margin::symmetric(8, 4))
                .show(&mut child, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        pill(ui, "OFFLINE", danger());
                        if let Some(secs) = retry_in {
                            ui.label(
                                egui::RichText::new(format!("Retry #{retry_num} in {secs}s…"))
                                    .small()
                                    .color(warn()),
                            );
                        } else {
                            ui.label(egui::RichText::new("Session ended").small().color(muted()));
                        }
                        if pty_legacy_mismatch {
                            if ui
                                .add(primary_button("Enable Legacy Crypto & Retry"))
                                .clicked()
                            {
                                exited_enable_legacy = true;
                            }
                        } else if ui.add(primary_button("Reconnect")).clicked() {
                            exited_reconnect = true;
                        }
                        if retry_in.is_some() && ui.compact("Stop Auto").clicked() {
                            exited_cancel_auto = true;
                        }
                        if let Origin::Ssh(ref spec) = self.sessions[active].origin {
                            if ui.compact("Inspect Host Key…").clicked() {
                                exited_inspect_hk = Some((spec.clone(), self.sessions[active].id));
                            }
                            if ui.compact("Ping").clicked() {
                                exited_ping = Some(spec.host.clone());
                            }
                        } else if let Origin::Telnet(ref t) = self.sessions[active].origin {
                            if ui.compact("Ping").clicked() {
                                exited_ping = Some(t.host.clone());
                            }
                        }
                        if ui.add(danger_ghost_button("Close")).clicked() {
                            exited_close = true;
                        }
                    });
                });
            if pointer_pos.is_some_and(|pos| exited_frame.response.rect.contains(pos)) {
                pointer_over_overlay = true;
            }
        }
        if hk_accept_inline {
            let _ = self.sessions[active].write(b"yes\r");
            self.terminal_focus = Some(self.sessions[active].id);
        } else if hk_reject_inline {
            let _ = self.sessions[active].write(b"no\r");
        } else if let Some((spec, sid)) = hk_inspect_inline.or(exited_inspect_hk) {
            self.host_key_prompt = Some(ssh_trust::HostKeyPromptState::start_for_spec(
                spec,
                Some(sid),
            ));
        } else if exited_enable_legacy {
            self.enable_legacy_crypto_and_retry(active);
            return;
        } else if exited_cancel_auto {
            self.sessions[active].reconnect_tracker.cancel();
        } else if exited_reconnect {
            self.sessions[active].reconnect_tracker.suppressed_by_user = false;
            self.reconnect_at(active);
            return;
        } else if let Some(h) = exited_ping {
            self.ping_host = h;
            self.toolbox_tab = net_tools::ToolTab::Ping;
            self.show_toolbox = true;
            self.run_ping();
        } else if exited_close {
            self.close_tab(active);
            return;
        }

        // Floating scroll-to-bottom pill when viewing scrollback history.
        if display_offset > 0 && grid.width() >= 180.0 && grid.height() >= 80.0 {
            let pill_w = 112.0;
            let pill_h = 22.0;
            let pill_rect = Rect::from_min_size(
                Pos2::new(grid.right() - pill_w - 10.0, grid.bottom() - pill_h - 8.0),
                Vec2::new(pill_w, pill_h),
            );
            if pointer_pos.is_some_and(|pos| pill_rect.contains(pos)) {
                pointer_over_overlay = true;
            }
            let jump_resp = ui.interact(
                pill_rect,
                ui.make_persistent_id(("scroll-bottom", self.sessions[active].id)),
                egui::Sense::click(),
            );
            let fill = if jump_resp.hovered() {
                accent()
            } else {
                card()
            };
            let fg = if jump_resp.hovered() { bg() } else { accent() };
            ui.painter().rect_filled(pill_rect, 11.0, fill);
            ui.painter().rect_stroke(
                pill_rect,
                11.0,
                Stroke::new(1.0, accent()),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                pill_rect.center(),
                Align2::CENTER_CENTER,
                format!("⏷ Live +{display_offset}"),
                FontId::proportional(11.0),
                fg,
            );
            if jump_resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Jump back to live terminal output")
                .clicked()
            {
                self.sessions[active]
                    .term
                    .scroll_display(alacritty_terminal::grid::Scroll::Bottom);
                self.sessions[active].scroll_pixels = 0.0;
            }
        }
        if resp.hovered() && !pointer_over_overlay {
            ctx.set_cursor_icon(egui::CursorIcon::Text);
        }

        let has_selection = self.sessions[active].sel_anchor.is_some();
        let selected_text = if has_selection {
            self.sessions[active].selection_text()
        } else {
            String::new()
        };
        let smart_target = extract_network_target(&selected_text);
        let pivot_token = sp_intel::detect_pivot_token(&selected_text);
        let active_vendor = self.active_sp_vendor(active);
        let is_logging = self.sessions[active].log_path.is_some();
        let mut menu_copy = false;
        let mut menu_paste = false;
        let mut menu_select_all = false;
        let mut menu_copy_scrollback = false;
        let mut menu_copy_last_cmd = false;
        let mut menu_copy_with_ts = false;
        let mut menu_snapshot_diff = false;
        let mut menu_jump_prev_prompt = false;
        let mut menu_hint_mode = false;
        let mut menu_clear = false;
        let mut menu_send_clear = false;
        let mut menu_reset_modes = false;
        let mut menu_open_sftp = false;
        let mut menu_toggle_log = false;
        let is_ssh_tab = matches!(self.sessions[active].origin, Origin::Ssh(_));
        let mut menu_save_scratch = false;
        let mut menu_save_cmd = false;
        let mut menu_ping: Option<String> = None;
        let mut menu_trace: Option<String> = None;
        let mut menu_tcp: Option<String> = None;
        let mut menu_subnet: Option<(String, Option<u32>, bool)> = None;
        let mut menu_pivot_cmd: Option<(String, bool)> = None;
        let mut menu_analyze_logs = false;
        resp.context_menu(|ui| {
            if ui
                .add_enabled(has_selection, egui::Button::new("Copy"))
                .clicked()
            {
                menu_copy = true;
                ui.close();
            }
            if ui.button("Paste").clicked() {
                menu_paste = true;
                ui.close();
            }
            if ui
                .button("Copy last command output (Ctrl+Shift+Y)")
                .clicked()
            {
                menu_copy_last_cmd = true;
                ui.close();
            }
            if ui
                .button("Snapshot for Pre/Post Diff (Ctrl+Shift+D)")
                .clicked()
            {
                menu_snapshot_diff = true;
                ui.close();
            }
            if ui
                .button("Jump to previous prompt (Ctrl+Shift+Up)")
                .clicked()
            {
                menu_jump_prev_prompt = true;
                ui.close();
            }
            if ui.button("Keyboard hint picker (Ctrl+Shift+O)").clicked() {
                menu_hint_mode = true;
                ui.close();
            }
            ui.separator();
            if ui.button("Select all").clicked() {
                menu_select_all = true;
                ui.close();
            }
            if ui.button("Copy all scrollback").clicked() {
                menu_copy_scrollback = true;
                ui.close();
            }
            if ui.button("Copy scrollback with timestamps").clicked() {
                menu_copy_with_ts = true;
                ui.close();
            }
            if ui
                .add_enabled(has_selection, egui::Button::new("Clear selection"))
                .clicked()
            {
                menu_clear = true;
                ui.close();
            }
            if let Some((host, prefix, is_v6)) = &smart_target {
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("Target: {host}"))
                        .small()
                        .monospace()
                        .color(accent()),
                );
                if ui.button(format!("Ping {host}")).clicked() {
                    menu_ping = Some(host.clone());
                    ui.close();
                }
                if ui.button(format!("Traceroute {host}")).clicked() {
                    menu_trace = Some(host.clone());
                    ui.close();
                }
                if ui.button(format!("TCP Probe {host}")).clicked() {
                    menu_tcp = Some(host.clone());
                    ui.close();
                }
                if host.parse::<std::net::IpAddr>().is_ok()
                    && ui.button(format!("Subnet calculator ({host})")).clicked()
                {
                    menu_subnet = Some((host.clone(), *prefix, *is_v6));
                    ui.close();
                }
            }
            if has_selection {
                ui.separator();
                if ui.button("Save selection to Scratchpad").clicked() {
                    menu_save_scratch = true;
                    ui.close();
                }
                if ui.button("Save selection as Command…").clicked() {
                    menu_save_cmd = true;
                    ui.close();
                }
            }
            if let Some(ref tok) = pivot_token {
                let cmds = sp_intel::pivot_commands(tok, active_vendor);
                if !cmds.is_empty() {
                    ui.separator();
                    let menu_title = format!(
                        "SP Pivot [{}] ({}: {})",
                        active_vendor.short(),
                        tok.kind.label(),
                        truncate_label(&tok.value, 24)
                    );
                    ui.menu_button(menu_title, |ui| {
                        for (lbl, cli) in cmds {
                            if ui
                                .button(format!("{lbl}  —  {}", truncate_label(&cli, 42)))
                                .on_hover_text(format!(
                                    "{cli}\nClick: run · Shift+Click: insert in Composer"
                                ))
                                .clicked()
                            {
                                let shift = ui.input(|i| i.modifiers.shift);
                                menu_pivot_cmd = Some((cli, shift));
                                ui.close();
                            }
                        }
                    });
                }
            }
            if ui
                .button("Analyze active tab logs (Smart Log Analyzer)…")
                .clicked()
            {
                menu_analyze_logs = true;
                ui.close();
            }
            ui.separator();
            if ui
                .button(if is_logging {
                    "Stop session logging"
                } else {
                    "Start session logging"
                })
                .clicked()
            {
                menu_toggle_log = true;
                ui.close();
            }
            if is_ssh_tab && ui.button("Open SFTP for this SSH session…").clicked() {
                menu_open_sftp = true;
                ui.close();
            }
            if ui
                .button("Reset terminal modes (fix stuck mouse/cursor)")
                .clicked()
            {
                menu_reset_modes = true;
                ui.close();
            }
            if ui.button("Send Clear (Ctrl+L)").clicked() {
                menu_send_clear = true;
                ui.close();
            }
        });
        if menu_copy {
            self.copy_to_clipboard(&ctx, selected_text.clone());
        }
        if menu_paste {
            if let Some(text) = clipboard_text() {
                let is_remote = !matches!(self.sessions[active].origin, Origin::Local);
                if self.ui_settings.confirm_multiline_paste
                    && is_remote
                    && is_multiline_paste(&text)
                {
                    let line_count = text.lines().count().max(2);
                    self.paste_confirm = Some(PasteConfirmState {
                        target_session_idx: active,
                        text,
                        line_count,
                    });
                } else {
                    let bytes = paste_bytes(self.sessions[active].term.mode(), text);
                    self.write_terminal_input(active, &bytes);
                }
            }
        }
        if menu_select_all {
            let session = &mut self.sessions[active];
            session.sel_anchor = Some(Point::new(
                Line(-display_offset - i32::from(session.scroll_pixels > 0.0)),
                Column(0),
            ));
            session.sel_head = Some(Point::new(
                Line(rows as i32 - 1 - display_offset),
                Column(cols.saturating_sub(1)),
            ));
            session.sel_mode = SelMode::Char;
        }
        if menu_copy_scrollback {
            let all = self.sessions[active].full_scrollback_text();
            self.copy_to_clipboard(&ctx, all);
        }
        if menu_copy_with_ts {
            let all = self.sessions[active].scrollback_with_timestamps();
            self.copy_to_clipboard(&ctx, all);
        }
        if menu_copy_last_cmd {
            self.copy_last_command_from_active(&ctx);
        }
        if menu_snapshot_diff {
            self.capture_snapshot_from_active(true);
            self.diff_window.open = true;
        }
        if menu_jump_prev_prompt {
            self.jump_prompt_on_active(false);
        }
        if menu_hint_mode {
            self.open_hint_mode();
        }
        if menu_clear {
            self.sessions[active].clear_selection();
        }
        if let Some(host) = menu_ping {
            self.ping_host = host;
            self.toolbox_tab = net_tools::ToolTab::Ping;
            self.show_toolbox = true;
            self.run_ping();
        }
        if let Some(host) = menu_trace {
            self.trace_host = host;
            self.toolbox_tab = net_tools::ToolTab::Traceroute;
            self.show_toolbox = true;
            self.run_trace();
        }
        if let Some(host) = menu_tcp {
            self.tcp_host = host;
            self.toolbox_tab = net_tools::ToolTab::TcpProbe;
            self.show_toolbox = true;
            self.run_tcp_probe();
        }
        if let Some((ip, prefix, is_v6)) = menu_subnet {
            if is_v6 {
                self.sub6_ip = ip;
                if let Some(p) = prefix {
                    self.sub6_prefix = p;
                }
                self.toolbox_tab = net_tools::ToolTab::SubnetV6;
            } else {
                self.sub_ip = ip;
                if let Some(p) = prefix {
                    self.sub_prefix = p;
                }
                self.toolbox_tab = net_tools::ToolTab::SubnetV4;
            }
            self.show_toolbox = true;
        }
        if menu_save_scratch && !selected_text.trim().is_empty() {
            self.scratch.push(selected_text.trim_end().to_string());
            save_scratch(&self.scratch);
            self.show_scratch = true;
            self.flash = "Saved selection to Scratchpad".into();
        }
        if menu_save_cmd && !selected_text.trim().is_empty() {
            self.open_command_library(None);
            self.cl_content = selected_text.trim().to_string();
        }
        if menu_toggle_log {
            self.toggle_log_at(active);
        }
        if menu_open_sftp {
            self.open_sftp_for_tab(active);
        }
        if menu_reset_modes {
            self.sessions[active].reset_terminal_modes();
            self.toast = Some(("Reset terminal modes".into(), Instant::now()));
        }
        if let Some((cli, insert_only)) = menu_pivot_cmd {
            self.send_or_insert_cli(active, &cli, insert_only);
        }
        if menu_analyze_logs {
            self.open_log_analyzer_for_active_tab();
        }
        if menu_send_clear {
            self.write_terminal_input(active, &[0x0c]);
        }

        if resp.has_focus()
            && active == self.active
            && !self.close_input_blocked
            && !self.close_confirmation.active()
            && self.connect_palette.is_none()
            && self.command_palette.is_none()
            && self.template_prompt.is_none()
            && self.risk_confirm.is_none()
            && self.paste_confirm.is_none()
            && self.hint_mode.is_none()
        {
            let mut out: Vec<u8> = Vec::new();
            let mut deferred_paste: Option<String> = None;
            let mut copy = false;
            let mut interrupted = false;
            let mut select_all = false;
            let is_remote = !matches!(self.sessions[active].origin, Origin::Local);
            let confirm_paste = self.ui_settings.confirm_multiline_paste && is_remote;
            ctx.input(|i| {
                for (event_index, event) in i.events.iter().enumerate() {
                    match event {
                        egui::Event::Text(t) => {
                            if !(i.modifiers.ctrl || i.modifiers.command) {
                                // Alt+<printable> is the readline word-motion
                                // family (Alt+B/F/D...), i.e. ESC-prefixed.
                                // On macOS the composed text may be a special
                                // character, so Meta is handled from the key
                                // event below instead.
                                if i.modifiers.alt
                                    && !i.modifiers.ctrl
                                    && !cfg!(target_os = "macos")
                                {
                                    out.push(0x1b);
                                }
                                if !(cfg!(target_os = "macos") && i.modifiers.alt) {
                                    out.extend_from_slice(t.as_bytes());
                                }
                            }
                        }
                        egui::Event::Paste(t) => {
                            // On Linux, plain Ctrl+V must reach the application
                            // as 0x16 (vim visual-block, readline quoted-insert).
                            // Paste is Ctrl+Shift+V / Shift+Insert, as in Tabby.
                            // Recover the modifiers from nearby key events so a
                            // fast Ctrl press/release still sends 0x16 instead
                            // of pasting the clipboard.
                            let modifiers = modifiers_after(&i.events, event_index, i.modifiers);
                            if cfg!(target_os = "linux")
                                && modifiers.ctrl
                                && !modifiers.shift
                                && !modifiers.alt
                            {
                                out.push(0x16);
                            } else if confirm_paste && is_multiline_paste(t) {
                                deferred_paste = Some(t.clone());
                            } else {
                                out.extend_from_slice(&paste_bytes(
                                    self.sessions[active].term.mode(),
                                    t.clone(),
                                ));
                            }
                        }
                        egui::Event::Cut => {
                            // egui-winit turns Ctrl+X into Cut on Linux, but a
                            // terminal must deliver 0x18 (vim decrement, emacs
                            // prefix). Selection cutting is not a terminal verb.
                            // On macOS this is Cmd+X, which edits the selection.
                            if cfg!(target_os = "macos") {
                                if sel.is_some() {
                                    copy = true;
                                }
                            } else {
                                out.push(0x18);
                            }
                        }
                        egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                            if !(i.modifiers.ctrl || i.modifiers.command) {
                                out.extend_from_slice(text.as_bytes());
                            }
                        }
                        egui::Event::Copy => {
                            // winit emits Copy instead of a C press. A following
                            // key event (including Ctrl release) retains the event
                            // modifiers even when the frame's final state is empty.
                            let modifiers = modifiers_after(&i.events, event_index, i.modifiers);
                            if sel.is_some() {
                                copy = true;
                            } else if !cfg!(target_os = "macos")
                                && (modifiers.ctrl || modifiers.command)
                                && !modifiers.shift
                                && !interrupted
                            {
                                out.push(0x03);
                                interrupted = true;
                            }
                        }
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => {
                            let ctrl_for_terminal = if cfg!(target_os = "macos") {
                                modifiers.ctrl && !modifiers.command
                            } else {
                                modifiers.ctrl || modifiers.command
                            };
                            let select_all_key = if cfg!(target_os = "macos") {
                                modifiers.command && !modifiers.ctrl && *key == egui::Key::A
                            } else {
                                (modifiers.ctrl || modifiers.command)
                                    && modifiers.shift
                                    && *key == egui::Key::A
                            };
                            if ctrl_for_terminal && *key == egui::Key::C {
                                let copy_selection = if cfg!(target_os = "macos") {
                                    modifiers.shift && sel.is_some()
                                } else {
                                    sel.is_some() || modifiers.shift
                                };
                                if copy_selection {
                                    copy = true;
                                } else if !interrupted {
                                    out.push(0x03);
                                    interrupted = true;
                                }
                            } else if select_all_key {
                                // Tabby/xterm convention: Ctrl+Shift+A selects on
                                // Linux; macOS uses the native Cmd+A.
                                select_all = true;
                            } else if modifiers.shift
                                && matches!(key, egui::Key::PageUp | egui::Key::PageDown)
                            {
                                let scroll = if *key == egui::Key::PageUp {
                                    alacritty_terminal::grid::Scroll::PageUp
                                } else {
                                    alacritty_terminal::grid::Scroll::PageDown
                                };
                                self.sessions[active].term.scroll_display(scroll);
                                self.sessions[active].scroll_pixels = 0.0;
                            } else if modifiers.shift && *key == egui::Key::Insert {
                                if let Some(text) = clipboard_text() {
                                    out.extend_from_slice(&paste_bytes(
                                        self.sessions[active].term.mode(),
                                        text,
                                    ));
                                }
                            } else if (modifiers.ctrl || modifiers.command)
                                && *key == egui::Key::Insert
                            {
                                copy = true;
                            } else if let Some(bytes) = meta_shortcut_bytes(*key, *modifiers) {
                                out.extend_from_slice(&bytes);
                            } else if let Some(bytes) =
                                self.sessions[active].key_bytes(*key, *modifiers)
                            {
                                out.extend_from_slice(&bytes);
                            }
                        }
                        _ => {}
                    }
                }
            });
            if select_all {
                let session = &mut self.sessions[active];
                session.sel_anchor = Some(Point::new(
                    Line(-display_offset - i32::from(session.scroll_pixels > 0.0)),
                    Column(0),
                ));
                session.sel_head = Some(Point::new(
                    Line(rows as i32 - 1 - display_offset),
                    Column(cols.saturating_sub(1)),
                ));
                session.sel_mode = SelMode::Char;
            }
            if copy {
                let text = self.sessions[active].selection_text();
                self.copy_to_clipboard(&ctx, text);
            }
            if let Some(text) = deferred_paste {
                let line_count = text.lines().count().max(2);
                self.paste_confirm = Some(PasteConfirmState {
                    target_session_idx: active,
                    text,
                    line_count,
                });
            }
            if !out.is_empty() {
                self.write_terminal_input(active, &out);
            }
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}

impl App {
    fn refresh_devices(&mut self) {
        match self.db.list_sessions() {
            Ok(devices) => self.devices = devices,
            Err(error) => {
                self.flash = format!("Could not refresh devices: {error}");
                return;
            }
        }
        self.refilter_devices();
    }

    fn refresh_folders(&mut self) {
        match self.db.list_folders() {
            Ok(folders) => self.folders = folders,
            Err(error) => self.flash = format!("Could not refresh folders: {error}"),
        }
    }

    fn folder_choices(&self) -> Vec<device_list::FolderChoice> {
        fn walk(
            folders: &[Folder],
            parent: Option<&str>,
            depth: usize,
            out: &mut Vec<device_list::FolderChoice>,
        ) {
            for folder in folders
                .iter()
                .filter(|folder| folder.parent_id.as_deref() == parent)
            {
                out.push((
                    format!("{}{}", "  ".repeat(depth), folder.name),
                    Some(folder.id.clone()),
                ));
                walk(folders, Some(&folder.id), depth + 1, out);
            }
        }
        let mut choices = vec![("No folder".to_string(), None)];
        walk(&self.folders, None, 0, &mut choices);
        choices
    }

    fn commit_folder(&mut self) {
        let Some(editor) = self.folder_editor.as_ref() else {
            return;
        };
        let input = FolderInput {
            id: editor.id.clone(),
            parent_id: editor.parent_id.clone(),
            name: editor.name.trim().to_string(),
            sort_order: None,
        };
        match self.db.upsert_folder(&input) {
            Ok(folder) => {
                self.folder_editor = None;
                self.flash = format!("Saved folder {}", folder.name);
                self.refresh_folders();
                self.refresh_devices();
            }
            Err(error) => {
                if let Some(editor) = self.folder_editor.as_mut() {
                    editor.error = Some(error.to_string());
                }
            }
        }
    }

    fn set_device_folder(&mut self, index: usize, folder_id: Option<String>) {
        let Some(device) = self.devices.get(index).cloned() else {
            return;
        };
        let input = SavedSessionInput {
            id: Some(device.id.clone()),
            folder_id: folder_id.clone(),
            name: device.name.clone(),
            host: device.host.clone(),
            port: device.port,
            protocol: device.protocol.clone(),
            username: device.username.clone(),
            ssh_alias: device.ssh_alias.clone(),
            identity_file: device.identity_file.clone(),
            proxy_jump: device.proxy_jump.clone(),
            tags: device.tags.clone(),
            description: device.description.clone(),
            notes: device.notes.clone(),
            settings_override: device.settings_override.clone(),
            credential_ref: device.credential_ref.clone(),
            is_favorite: device.is_favorite,
            sort_order: Some(device.sort_order),
        };
        match self.db.upsert_session(&input) {
            Ok(_) => {
                self.flash = format!("Moved {}", device.name);
                self.refresh_devices();
            }
            Err(error) => self.flash = format!("Could not move device: {error}"),
        }
    }

    fn delete_confirmed_folder(&mut self) {
        let Some(folder) = self.folder_delete.take() else {
            return;
        };
        match self.db.delete_folder(&folder.id) {
            Ok(()) => {
                self.flash = format!("Deleted folder {}", folder.name);
                self.refresh_folders();
                self.refresh_devices();
            }
            Err(error) => self.flash = format!("Could not delete folder: {error}"),
        }
    }

    fn delete_confirmed_device(&mut self) {
        let Some(device) = self.device_delete.take() else {
            return;
        };
        match self.db.delete_session(&device.id) {
            Ok(()) => {
                self.refresh_devices();
                for session in &mut self.sessions {
                    if session.saved_id.as_deref() == Some(device.id.as_str()) {
                        session.saved_id = None;
                    }
                }
                self.toast = Some((format!("Device “{}” deleted", device.name), Instant::now()));
            }
            Err(error) => self.flash = format!("Could not delete device: {error}"),
        }
    }

    fn open_command_library(&mut self, command: Option<Command>) {
        self.show_command_library = true;
        if let Some(command) = command {
            self.load_command_editor(&command);
        } else {
            self.clear_command_editor();
        }
    }

    fn clear_command_editor(&mut self) {
        self.cl_id = None;
        self.cl_name.clear();
        self.cl_content.clear();
        self.cl_vendor.clear();
        self.cl_tags.clear();
        self.cl_execute_mode = "send".into();
        self.cl_risk_level = "low".into();
        self.cl_msg.clear();
    }

    fn load_command_editor(&mut self, command: &Command) {
        self.cl_id = Some(command.id.clone());
        self.cl_name = command.name.clone();
        self.cl_content = command.content.clone();
        self.cl_vendor = command.vendor_profile.clone().unwrap_or_default();
        self.cl_tags = command.tags.join(", ");
        self.cl_execute_mode = if command.execute_mode.is_empty() {
            "send".into()
        } else {
            command.execute_mode.clone()
        };
        self.cl_risk_level = if command.risk_level.is_empty() {
            "low".into()
        } else {
            command.risk_level.clone()
        };
        self.cl_msg.clear();
    }

    fn save_command_editor(&mut self) -> bool {
        let name = self.cl_name.trim().to_string();
        let content = self.cl_content.trim().to_string();
        if name.is_empty() {
            self.cl_msg = "Name is required.".into();
            return false;
        }
        if content.is_empty() {
            self.cl_msg = "Command is required.".into();
            return false;
        }
        let existing = self
            .cl_id
            .as_deref()
            .and_then(|id| self.commands.iter().find(|command| command.id == id))
            .cloned();
        let tags: Vec<String> = self
            .cl_tags
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect();
        let vendor = self.cl_vendor.trim();
        let input = CommandInput {
            id: self.cl_id.clone(),
            group_id: existing
                .as_ref()
                .and_then(|command| command.group_id.clone()),
            name,
            content,
            vendor_profile: (!vendor.is_empty()).then(|| vendor.to_string()),
            execute_mode: self.cl_execute_mode.clone(),
            risk_level: self.cl_risk_level.clone(),
            variables: existing
                .as_ref()
                .map(|command| command.variables.clone())
                .unwrap_or_else(|| serde_json::json!({})),
            tags,
        };
        match self.db.upsert_command(&input) {
            Ok(command) => {
                self.cl_id = Some(command.id.clone());
                self.cl_name = command.name.clone();
                self.cl_content = command.content.clone();
                self.cl_vendor = command.vendor_profile.clone().unwrap_or_default();
                self.cl_tags = command.tags.join(", ");
                self.cl_execute_mode = command.execute_mode.clone();
                self.cl_risk_level = command.risk_level.clone();
                self.cl_msg = format!("Saved {}.", command.name);
                self.commands = self.db.list_commands().unwrap_or_default();
                true
            }
            Err(error) => {
                self.cl_msg = format!("Could not save: {error}");
                false
            }
        }
    }

    /// Execute a saved command respecting `{{variables}}`, `risk_level`, and `execute_mode`.
    fn trigger_saved_command(&mut self, command: &Command) {
        let vars = command_palette::extract_variables(&command.content);
        if !vars.is_empty() {
            let mut values = BTreeMap::new();
            for v in &vars {
                values.insert(v.clone(), String::new());
            }
            self.template_prompt = Some(TemplatePromptState {
                command_name: command.name.clone(),
                template: command.content.clone(),
                execute_mode: command.execute_mode.clone(),
                risk_level: command.risk_level.clone(),
                variables: vars,
                values,
                focus_first: true,
            });
            return;
        }
        self.execute_command_text(
            &command.name,
            &command.content,
            &command.execute_mode,
            &command.risk_level,
        );
    }

    fn execute_command_text(&mut self, name: &str, text: &str, mode: &str, risk: &str) {
        if risk.eq_ignore_ascii_case("high") && mode != "insert" {
            self.risk_confirm = Some(RiskConfirmState {
                command_name: name.to_string(),
                rendered: text.to_string(),
                execute_mode: mode.to_string(),
            });
            return;
        }
        self.dispatch_command_with_mode(text, mode);
    }

    fn dispatch_command_with_mode(&mut self, text: &str, mode: &str) {
        if mode == "insert" {
            let bytes = command_input::normalize(text).into_bytes();
            if !bytes.is_empty() {
                self.dispatch_command(&bytes);
            }
        } else {
            self.push_command_history(text.trim());
            self.send_raw(text);
        }
    }

    fn delete_command_editor(&mut self) -> bool {
        let Some(id) = self.cl_id.clone() else {
            return false;
        };
        match self.db.delete_command(&id) {
            Ok(()) => {
                self.commands = self.db.list_commands().unwrap_or_default();
                self.clear_command_editor();
                self.cl_msg = "Deleted.".into();
                true
            }
            Err(error) => {
                self.cl_msg = format!("Could not delete: {error}");
                false
            }
        }
    }

    fn command_library_window(&mut self, ctx: &egui::Context) {
        if !self.show_command_library {
            return;
        }
        let mut open = true;
        let mut load = None;
        let mut new = false;
        let mut save = false;
        let mut delete = false;
        let mut send = false;
        let needle = self.cl_filter.trim().to_lowercase();
        let list: Vec<Command> = self
            .commands
            .iter()
            .filter(|command| {
                needle.is_empty()
                    || command.name.to_lowercase().contains(&needle)
                    || command.content.to_lowercase().contains(&needle)
                    || command
                        .vendor_profile
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&needle)
                    || command
                        .tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&needle))
            })
            .cloned()
            .collect();
        egui::Window::new("Command library")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Saved commands").strong());
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cl_filter)
                            .hint_text("Search name, command, vendor, or tag…")
                            .desired_width(280.0),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.compact("+ New").clicked() {
                            new = true;
                        }
                    });
                });
                ui.add_space(2.0);
                egui::ScrollArea::vertical()
                    .id_salt("command-library-list")
                    .max_height(155.0)
                    .show(ui, |ui| {
                        for command in &list {
                            let selected = self.cl_id.as_deref() == Some(command.id.as_str());
                            ui.horizontal(|ui| {
                                risk_badge(ui, &command.risk_level);
                                let vendor = command
                                    .vendor_profile
                                    .as_deref()
                                    .map(|vendor| format!("  ·  {vendor}"))
                                    .unwrap_or_default();
                                let mode_tag = if command.execute_mode == "insert" {
                                    " [ins]"
                                } else {
                                    ""
                                };
                                let label = format!(
                                    "{}{}  —  {}{}",
                                    command.name,
                                    mode_tag,
                                    truncate_label(&command.content, 44),
                                    vendor
                                );
                                if ui.selectable_label(selected, label).clicked() {
                                    load = Some(command.clone());
                                }
                            });
                        }
                        if list.is_empty() {
                            empty_state(
                                ui,
                                "No matching commands",
                                "Create reusable commands or templates with {{variable}}.",
                            );
                        }
                    });
                ui.separator();
                form_grid("cmd-lib-form", ui, |ui| {
                    ui.label("Name");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.cl_name).desired_width(240.0));
                        ui.label("Vendor");
                        egui::ComboBox::from_id_salt("cl-vendor")
                            .selected_text(if self.cl_vendor.is_empty() {
                                "No vendor"
                            } else {
                                &self.cl_vendor
                            })
                            .width(140.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.cl_vendor,
                                    String::new(),
                                    "No vendor",
                                );
                                for vendor in VENDORS {
                                    ui.selectable_value(
                                        &mut self.cl_vendor,
                                        vendor.label.to_string(),
                                        vendor.label,
                                    );
                                }
                            });
                    });
                    ui.end_row();

                    ui.label("Behavior");
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("cl-mode")
                            .selected_text(if self.cl_execute_mode == "insert" {
                                "Insert (no Enter)"
                            } else {
                                "Send (execute)"
                            })
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.cl_execute_mode,
                                    "send".into(),
                                    "Send (execute)",
                                );
                                ui.selectable_value(
                                    &mut self.cl_execute_mode,
                                    "insert".into(),
                                    "Insert (no Enter)",
                                );
                            });
                        ui.label("Risk");
                        egui::ComboBox::from_id_salt("cl-risk")
                            .selected_text(self.cl_risk_level.to_uppercase())
                            .width(96.0)
                            .show_ui(ui, |ui| {
                                for r in ["low", "medium", "high"] {
                                    ui.selectable_value(
                                        &mut self.cl_risk_level,
                                        r.into(),
                                        r.to_uppercase(),
                                    );
                                }
                            });
                        risk_badge(ui, &self.cl_risk_level);
                    });
                    ui.end_row();

                    ui.label("Tags");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.cl_tags)
                            .hint_text("comma-separated, e.g. bgp, diagnostic")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.label("Command");
                    ui.label(
                        egui::RichText::new(
                            "supports {{variable}} prompts; high-risk asks confirmation",
                        )
                        .small()
                        .color(muted()),
                    );
                });
                ui.add(
                    egui::TextEdit::multiline(&mut self.cl_content)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .font(FontId::monospace(12.5)),
                );
                if !self.cl_msg.is_empty() {
                    ui.label(egui::RichText::new(&self.cl_msg).small().color(muted()));
                }
                dialog_footer(
                    ui,
                    |ui| {
                        if ui
                            .add_enabled(self.cl_id.is_some(), danger_ghost_button("Delete"))
                            .clicked()
                        {
                            delete = true;
                        }
                        if ui.compact("Clear").clicked() {
                            new = true;
                        }
                    },
                    |ui| {
                        let cta = if self.cl_execute_mode == "insert" {
                            "Insert"
                        } else {
                            "Send"
                        };
                        if ui
                            .add_enabled(!self.cl_content.trim().is_empty(), primary_button(cta))
                            .on_hover_text("Dispatch to active session or broadcast targets")
                            .clicked()
                        {
                            send = true;
                        }
                        if ui
                            .add_enabled(
                                !self.cl_name.trim().is_empty()
                                    && !self.cl_content.trim().is_empty(),
                                egui::Button::new("Save"),
                            )
                            .clicked()
                        {
                            save = true;
                        }
                    },
                );
            });
        if new {
            self.clear_command_editor();
        }
        if let Some(command) = load {
            self.load_command_editor(&command);
        }
        if save {
            self.save_command_editor();
        }
        if send {
            let synthetic = Command {
                id: self.cl_id.clone().unwrap_or_default(),
                group_id: None,
                name: if self.cl_name.trim().is_empty() {
                    "Command".into()
                } else {
                    self.cl_name.clone()
                },
                content: self.cl_content.clone(),
                vendor_profile: None,
                execute_mode: self.cl_execute_mode.clone(),
                risk_level: self.cl_risk_level.clone(),
                variables: serde_json::json!({}),
                tags: vec![],
                created_at: String::new(),
                updated_at: String::new(),
            };
            self.trigger_saved_command(&synthetic);
            self.cl_msg = self.flash.clone();
        }
        if delete {
            self.delete_command_editor();
        }
        if !open {
            self.show_command_library = false;
        }
    }

    fn open_connect_palette(&mut self) {
        self.connect_palette = Some(ConnectPalette {
            filter: String::new(),
            selected: 0,
            focus: true,
        });
    }

    fn palette_items(&self, filter: &str) -> Vec<ConnectItem> {
        let needle = filter.trim().to_lowercase();
        let tokens: Vec<String> = needle
            .split_whitespace()
            .map(normalize_search)
            .filter(|token| !token.is_empty())
            .collect();
        let joined = tokens.concat();
        let mut items = Vec::new();
        let mut matches = Vec::new();
        if tokens.is_empty() {
            items.push(ConnectItem {
                label: "Local terminal".into(),
                detail: "this computer".into(),
                action: ConnectAction::Local,
            });
        }
        for (index, device) in self.devices.iter().enumerate() {
            let haystack = normalize_search(&format!(
                "{} {} {} {}",
                device.name,
                device.host,
                device.username.as_deref().unwrap_or_default(),
                device.tags.join(" ")
            ));
            if !tokens.iter().all(|token| haystack.contains(token)) {
                continue;
            }
            let name = normalize_search(&device.name);
            let rank = if joined.is_empty() {
                3
            } else if name == joined {
                0
            } else if name.starts_with(&joined) {
                1
            } else if name.contains(&joined) {
                2
            } else {
                3
            };
            let user = device
                .username
                .as_deref()
                .map(|user| format!("{user}@"))
                .unwrap_or_default();
            let port = if device.port != 22 {
                format!(":{}", device.port)
            } else {
                String::new()
            };
            matches.push((
                rank,
                ConnectItem {
                    label: device.name.clone(),
                    detail: format!("{} · {user}{}{port}", device.protocol, device.host),
                    action: ConnectAction::Device(index),
                },
            ));
        }
        matches.sort_by_key(|(rank, _)| *rank);
        items.extend(matches.into_iter().map(|(_, item)| item));
        if !tokens.is_empty() {
            let serial = if cfg!(unix) {
                quick_connect::parse_serial(filter).ok()
            } else {
                None
            };
            if let Some(spec) = serial {
                items.push(ConnectItem {
                    label: format!("Serial {}", spec.device),
                    detail: format!("{} baud · serial quick connect", spec.baud),
                    action: ConnectAction::QuickSerial(spec),
                });
            } else if quick_connect::parse(filter).is_ok() {
                items.push(ConnectItem {
                    label: format!("Connect to “{}”", filter.trim()),
                    detail: "SSH quick connect".into(),
                    action: ConnectAction::Quick,
                });
            }
        }
        items
    }

    fn sidebar_shows_tree(&self) -> bool {
        self.sidebar_tab == SidebarTab::All
            && self.protocol_filter == ProtocolFilter::All
            && self.dev_filter.trim().is_empty()
            && (!self.device_indices.is_empty() || !self.folders.is_empty())
    }

    fn refilter_devices(&mut self) {
        let needle = self.dev_filter.trim().to_lowercase();
        let proto = self.protocol_filter;
        let fav_only = self.sidebar_tab == SidebarTab::Favorites;
        self.device_indices = self
            .devices
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                if fav_only && !s.is_favorite {
                    return false;
                }
                let proto_ok = match proto {
                    ProtocolFilter::All => true,
                    ProtocolFilter::Ssh => s.protocol == "ssh" || s.protocol.is_empty(),
                    ProtocolFilter::Telnet => s.protocol == "telnet",
                    ProtocolFilter::Serial => s.protocol == "serial",
                };
                if !proto_ok {
                    return false;
                }
                needle.is_empty()
                    || s.name.to_lowercase().contains(&needle)
                    || s.host.to_lowercase().contains(&needle)
                    || s.username
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&needle)
                    || s.tags
                        .iter()
                        .any(|tag| tag.to_lowercase().contains(&needle))
            })
            .map(|(index, _)| index)
            .collect();
        self.applied_filter.clone_from(&self.dev_filter);
    }

    fn refresh_recent(&mut self) {
        self.recent_connections = self.db.list_recent().unwrap_or_default();
    }

    fn toggle_favorite(&mut self, index: usize) {
        let Some(dev) = self.devices.get(index).cloned() else {
            return;
        };
        let next_fav = !dev.is_favorite;
        let input = SavedSessionInput {
            id: Some(dev.id),
            folder_id: dev.folder_id,
            name: dev.name.clone(),
            host: dev.host,
            port: dev.port,
            protocol: dev.protocol,
            username: dev.username,
            ssh_alias: dev.ssh_alias,
            identity_file: dev.identity_file,
            proxy_jump: dev.proxy_jump,
            tags: dev.tags,
            description: dev.description,
            notes: dev.notes,
            settings_override: dev.settings_override,
            credential_ref: dev.credential_ref,
            is_favorite: next_fav,
            sort_order: Some(dev.sort_order),
        };
        if self.db.upsert_session(&input).is_ok() {
            self.refresh_devices();
            self.flash = if next_fav {
                format!("Pinned {} to favorites", dev.name)
            } else {
                format!("Removed {} from favorites", dev.name)
            };
        }
    }

    fn toggle_active_log(&mut self) {
        let Some(sess) = self.sessions.get_mut(self.active) else {
            return;
        };
        let was_logging = sess.log_path.is_some();
        let prev_id = sess.log_id.take();
        let prev_path = sess.log_path.clone();
        let title = sess.title.clone();
        let saved_id = sess.saved_id.clone();
        sess.toggle_log_with_options(
            self.ui_settings.clean_audit_logs,
            self.ui_settings.audit_log_timestamps,
        );
        if was_logging {
            if let Some(id) = prev_id {
                let bytes = prev_path
                    .as_deref()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.len() as i64)
                    .unwrap_or(0);
                let _ = self.db.record_log_end(&id, bytes);
            }
            self.flash = format!("Stopped logging {title}");
        } else if let Some(path) = sess.log_path.clone() {
            let log_id = format!("log-{}-{}", sess.id, chrono_like_timestamp());
            if self
                .db
                .record_log_start(&log_id, saved_id.as_deref(), Some(&title), &path)
                .is_ok()
            {
                sess.log_id = Some(log_id);
            }
            self.flash = format!("Logging to {path}");
        }
    }

    fn refresh_logs(&mut self) {
        self.logs_viewer.entries = self.db.list_logs().unwrap_or_default();
        // Also include any log files on disk in data_dir()/logs not yet indexed.
        let dir = data_dir().join("logs");
        if let Ok(read_dir) = std::fs::read_dir(&dir) {
            let known: HashSet<String> = self
                .logs_viewer
                .entries
                .iter()
                .map(|e| e.file_path.clone())
                .collect();
            for entry in read_dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("log") {
                    continue;
                }
                let path_str = path.to_string_lossy().into_owned();
                if !known.contains(&path_str) {
                    let size = entry.metadata().map(|m| m.len() as i64).unwrap_or(0);
                    let label = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string);
                    self.logs_viewer.entries.push(LogEntry {
                        id: path_str.clone(),
                        session_id: None,
                        label,
                        file_path: path_str,
                        started_at: String::new(),
                        ended_at: None,
                        size_bytes: size,
                    });
                }
            }
        }
    }

    fn export_devices_csv(&mut self) {
        let dir = data_dir().join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("opsterm-devices-{}.csv", chrono_like_timestamp()));
        let mut out = String::from(
            "name,host,port,protocol,username,credential,tags,proxy_jump,identity_file\n",
        );
        for d in &self.devices {
            let clean = |s: &str| s.replace([',', '\n', '\r'], " ");
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{}\n",
                clean(&d.name),
                clean(&d.host),
                d.port,
                clean(&d.protocol),
                clean(d.username.as_deref().unwrap_or("")),
                clean(d.credential_ref.as_deref().unwrap_or("")),
                clean(&d.tags.join(" ")),
                clean(d.proxy_jump.as_deref().unwrap_or("")),
                clean(d.identity_file.as_deref().unwrap_or("")),
            ));
        }
        match std::fs::write(&path, out) {
            Ok(()) => {
                self.flash = format!(
                    "Exported {} devices to {}",
                    self.devices.len(),
                    path.display()
                )
            }
            Err(e) => self.flash = format!("CSV export failed: {e}"),
        }
    }

    fn run_restore_backup(&mut self) {
        self.restore_backup.error = None;
        self.restore_backup.msg = None;
        let path = self.restore_backup.path.trim().to_string();
        if path.is_empty() {
            self.restore_backup.error = Some("Enter path to a .opsterm-backup file.".into());
            return;
        }
        let password = self.restore_backup.password.clone();
        let document = match std::fs::read_to_string(&path) {
            Ok(doc) => doc,
            Err(e) => {
                self.restore_backup.error = Some(format!("Could not read file: {e}"));
                return;
            }
        };
        let plaintext = match backup::decrypt(&document, &password) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.restore_backup.error = Some(e.to_string());
                return;
            }
        };
        let payload: serde_json::Value = match serde_json::from_slice(&plaintext) {
            Ok(val) => val,
            Err(e) => {
                self.restore_backup.error = Some(format!("Invalid backup payload: {e}"));
                return;
            }
        };
        let mut folders_n = 0usize;
        let mut devices_n = 0usize;
        let mut cmds_n = 0usize;
        let mut rbs_n = 0usize;
        let mut creds_n = 0usize;

        if let Some(arr) = payload.get("folders").and_then(|v| v.as_array()) {
            for item in arr {
                if let Ok(folder) = serde_json::from_value::<Folder>(item.clone()) {
                    let input = FolderInput {
                        id: Some(folder.id),
                        parent_id: folder.parent_id,
                        name: folder.name,
                        sort_order: Some(folder.sort_order),
                    };
                    if self.db.upsert_folder(&input).is_ok() {
                        folders_n += 1;
                    }
                }
            }
        }
        if let Some(arr) = payload.get("devices").and_then(|v| v.as_array()) {
            for item in arr {
                if let Ok(dev) = serde_json::from_value::<SavedSession>(item.clone()) {
                    let input = SavedSessionInput {
                        id: Some(dev.id),
                        folder_id: dev.folder_id,
                        name: dev.name,
                        host: dev.host,
                        port: dev.port,
                        protocol: dev.protocol,
                        username: dev.username,
                        ssh_alias: dev.ssh_alias,
                        identity_file: dev.identity_file,
                        proxy_jump: dev.proxy_jump,
                        tags: dev.tags,
                        description: dev.description,
                        notes: dev.notes,
                        settings_override: dev.settings_override,
                        credential_ref: dev.credential_ref,
                        is_favorite: dev.is_favorite,
                        sort_order: Some(dev.sort_order),
                    };
                    if self.db.upsert_session(&input).is_ok() {
                        devices_n += 1;
                    }
                }
            }
        }
        if let Some(arr) = payload.get("commands").and_then(|v| v.as_array()) {
            for item in arr {
                if let Ok(cmd) = serde_json::from_value::<Command>(item.clone()) {
                    let input = CommandInput {
                        id: Some(cmd.id),
                        group_id: cmd.group_id,
                        name: cmd.name,
                        content: cmd.content,
                        vendor_profile: cmd.vendor_profile,
                        execute_mode: cmd.execute_mode,
                        risk_level: cmd.risk_level,
                        variables: cmd.variables,
                        tags: cmd.tags,
                    };
                    if self.db.upsert_command(&input).is_ok() {
                        cmds_n += 1;
                    }
                }
            }
        }
        if let Some(arr) = payload.get("runbooks").and_then(|v| v.as_array()) {
            for item in arr {
                if let Ok(rb) = serde_json::from_value::<Runbook>(item.clone()) {
                    let input = RunbookInput {
                        id: Some(rb.id),
                        name: rb.name,
                        description: rb.description,
                        script: rb.script,
                    };
                    if self.db.upsert_runbook(&input).is_ok() {
                        rbs_n += 1;
                    }
                }
            }
        }
        if self.restore_backup.import_secrets {
            if let Some(arr) = payload.get("credentials").and_then(|v| v.as_array()) {
                for item in arr {
                    let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let username = item
                        .get("username")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let kind = item
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("password");
                    let tags: Vec<String> = item
                        .get("tags")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = self
                        .db
                        .upsert_credential(name, username.as_deref(), kind, &tags);
                    if let Some(secret) = item.get("secret").and_then(|v| v.as_str()) {
                        if let Some(vault) = self.vault.as_mut() {
                            if vault.set_secret(name, secret).is_ok() {
                                creds_n += 1;
                            }
                        } else if opsterm_core::credential::set(name, secret).is_ok() {
                            creds_n += 1;
                        }
                    }
                }
            }
        }

        self.refresh_folders();
        self.refresh_devices();
        self.commands = self.db.list_commands().unwrap_or_default();
        self.runbooks = self.db.list_runbooks().unwrap_or_default();
        self.restore_backup.password.clear();
        let msg = format!(
            "Restored {devices_n} device(s), {folders_n} folder(s), {cmds_n} command(s), {rbs_n} runbook(s), {creds_n} credential(s)."
        );
        self.restore_backup.msg = Some(msg.clone());
        self.flash = msg;
    }

    fn run_tcp_probe(&mut self) {
        let host = self.tcp_host.trim().to_string();
        if host.is_empty() {
            self.tcp_out = "Enter a host or IP address.".into();
            return;
        }
        let ports = match net_tools::parse_ports(&self.tcp_ports) {
            Ok(p) => p,
            Err(e) => {
                self.tcp_out = e;
                return;
            }
        };
        let timeout = self.tcp_timeout_ms;
        let (tx, rx): (Sender<String>, Receiver<String>) = channel();
        self.tcp_rx = Some(rx);
        self.tcp_out = format!("Probing {} port(s) on {host}…", ports.len());
        std::thread::spawn(move || {
            let text = net_tools::probe_tcp(&host, &ports, timeout);
            let _ = tx.send(text);
        });
    }

    fn sftp_rename(&mut self, from: &str, to: &str) {
        self.queue_sftp(remote_files::Action::Rename {
            from: from.to_owned(),
            to: to.to_owned(),
        });
    }

    fn sftp_upload(&mut self) {
        let local = self.sftp_upload_path.trim().to_string();
        if local.is_empty() {
            return;
        }
        self.enqueue_sftp_upload_file(&local);
        self.sftp_upload_path.clear();
    }

    fn search_match_lines_for_active(&mut self) -> Vec<i32> {
        let Some(sess) = self.sessions.get(self.active) else {
            return Vec::new();
        };
        let key = SearchKey {
            session: sess.id,
            query: self.search.clone(),
            case_sensitive: self.search_case,
            regex: self.search_regex,
            output_bytes: sess.output_bytes,
            cols: sess.cols,
        };
        if let Some(cache) = &self.search_cache {
            if cache.key == key {
                return cache.lines.clone();
            }
        }
        let lines = sess.search_match_lines(&self.search, self.search_case, self.search_regex);
        self.search_cache = Some(SearchCache {
            key,
            lines: lines.clone(),
        });
        lines
    }

    fn select_first_search_match(&mut self) {
        let lines = self.search_match_lines_for_active();
        if let Some(&first_line) = lines.first() {
            self.search_cursor = 0;
            self.search_active_line = Some(first_line);
            if let Some(sess) = self.sessions.get_mut(self.active) {
                sess.scroll_to_line(first_line);
            }
        } else {
            self.search_cursor = 0;
            self.search_active_line = None;
        }
    }

    fn toggle_find_bar(&mut self) {
        if self.search_open {
            self.search_open = false;
            self.search_focus = false;
            self.search_active_line = None;
            self.terminal_focus = self.sessions.get(self.active).map(|s| s.id);
        } else {
            self.search_open = true;
            self.search_focus = true;
            if let Some(sess) = self.sessions.get(self.active) {
                if sess.sel_anchor.is_some() {
                    let sel = sess.selection_text();
                    let trimmed = sel.trim();
                    if !trimmed.is_empty()
                        && !trimmed.contains('\n')
                        && trimmed.chars().count() <= 120
                    {
                        self.search = trimmed.to_string();
                    }
                }
            }
            if !self.search.is_empty() {
                self.select_first_search_match();
            }
        }
    }

    fn show_floating_find_bar(
        &mut self,
        ctx: &egui::Context,
        anchor_rect: Rect,
        has_pane_header: bool,
    ) {
        let bar_w = 348.0_f32.min((anchor_rect.width() - 12.0).max(210.0));
        let x = (anchor_rect.right() - bar_w - 12.0).max(anchor_rect.left() + 6.0);
        let y = anchor_rect.top() + if has_pane_header { 32.0 } else { 8.0 };

        let invalid_regex = self.search_regex
            && !self.search.is_empty()
            && regex::RegexBuilder::new(&self.search)
                .case_insensitive(!self.search_case)
                .build()
                .is_err();
        let matches = if invalid_regex || self.search.is_empty() {
            Vec::new()
        } else {
            self.search_match_lines_for_active()
        };
        let stroke_col = if !self.search.is_empty() && (invalid_regex || matches.is_empty()) {
            danger()
        } else {
            border_strong()
        };

        let mut go_next = false;
        let mut go_prev = false;
        let mut close_find = false;
        let mut refind = false;

        egui::Area::new(egui::Id::new("floating-find-bar"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(x, y))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(card())
                    .stroke(Stroke::new(1.0, stroke_col))
                    .corner_radius(CornerRadius::same(7))
                    .shadow(egui::Shadow {
                        offset: [0, 3],
                        blur: 10,
                        spread: 0,
                        color: Color32::from_black_alpha(90),
                    })
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let input_w = (bar_w - 178.0).clamp(88.0, 170.0);
                            let before = self.search.clone();
                            let response = ui.add(
                                egui::TextEdit::singleline(&mut self.search)
                                    .hint_text("Find…")
                                    .desired_width(input_w),
                            );
                            if self.search != before {
                                refind = true;
                            }
                            if self.search_focus {
                                response.request_focus();
                                self.search_focus = false;
                            }
                            if response.has_focus() {
                                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                                    close_find = true;
                                } else if ui.input(|input| {
                                    input.key_pressed(egui::Key::Enter) && input.modifiers.shift
                                }) {
                                    go_prev = true;
                                } else if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                                    go_next = true;
                                }
                            }
                            if !self.search.is_empty() {
                                let (count_label, count_col) = if invalid_regex {
                                    ("Regex!".to_string(), danger())
                                } else if matches.is_empty() {
                                    ("0/0".to_string(), danger())
                                } else {
                                    (
                                        format!(
                                            "{}/{}",
                                            (self.search_cursor + 1).min(matches.len()),
                                            matches.len()
                                        ),
                                        muted(),
                                    )
                                };
                                ui.label(
                                    egui::RichText::new(count_label)
                                        .small()
                                        .monospace()
                                        .color(count_col),
                                );
                            }
                            if status_pill(ui, "Aa", self.search_case, accent(), "Match case")
                                .clicked()
                            {
                                self.search_case = !self.search_case;
                                refind = true;
                            }
                            if status_pill(
                                ui,
                                ".*",
                                self.search_regex,
                                accent(),
                                "Regular expression",
                            )
                            .clicked()
                            {
                                self.search_regex = !self.search_regex;
                                refind = true;
                            }
                            if ui
                                .compact("⏶")
                                .on_hover_text("Previous match (Shift+Enter)")
                                .clicked()
                            {
                                go_prev = true;
                            }
                            if ui
                                .compact("⏷")
                                .on_hover_text("Next match (Enter)")
                                .clicked()
                            {
                                go_next = true;
                            }
                            if ui.compact("×").on_hover_text("Close Find (Esc)").clicked() {
                                close_find = true;
                            }
                        });
                    });
            });

        if close_find {
            self.search_open = false;
            self.search_focus = false;
            self.search_active_line = None;
            self.terminal_focus = self.sessions.get(self.active).map(|s| s.id);
        } else if refind {
            self.select_first_search_match();
        } else if go_prev {
            self.jump_search_match(false);
        } else if go_next {
            self.jump_search_match(true);
        }
    }

    fn jump_search_match(&mut self, forward: bool) {
        let lines = self.search_match_lines_for_active();
        if lines.is_empty() {
            self.search_active_line = None;
            self.search_cursor = 0;
            return;
        }
        if forward {
            self.search_cursor = (self.search_cursor + 1) % lines.len();
        } else {
            self.search_cursor = (self.search_cursor + lines.len() - 1) % lines.len();
        }
        let target_line = lines[self.search_cursor];
        self.search_active_line = Some(target_line);
        if let Some(sess) = self.sessions.get_mut(self.active) {
            sess.scroll_to_line(target_line);
        }
    }

    fn open_command_palette(&mut self) {
        self.command_palette = Some(command_palette::CommandPaletteState::open());
    }

    fn capture_snapshot_from_active(&mut self, last_block_only: bool) {
        let Some(sess) = self.sessions.get(self.active) else {
            self.flash = "No active terminal tab to snapshot.".into();
            return;
        };
        let content = if last_block_only {
            sess.last_command_output()
                .unwrap_or_else(|| sess.full_scrollback_text())
        } else if sess.sel_anchor.is_some() {
            sess.selection_text()
        } else {
            sess.full_scrollback_text()
        };
        if content.trim().is_empty() {
            self.flash = "Active terminal has no output to snapshot yet.".into();
            return;
        }
        let hms = opsterm_core::domain::now_local_hms_string();
        let custom = self.diff_window.note_label.clone();
        let title = sess.title.clone();
        self.diff_window
            .push_snapshot(&title, &hms, Some(&custom), content);
        self.diff_window.note_label.clear();
        self.toast = Some((format!("Captured snapshot from {title}"), Instant::now()));
    }

    fn copy_last_command_from_active(&mut self, ctx: &egui::Context) {
        let Some(sess) = self.sessions.get(self.active) else {
            return;
        };
        if let Some(block) = sess.last_command_output() {
            let line_cnt = block.lines().count();
            self.copy_to_clipboard(ctx, block);
            self.toast = Some((
                format!("Copied last command block ({line_cnt} lines)"),
                Instant::now(),
            ));
        } else {
            self.flash = "No command block detected yet.".into();
        }
    }

    fn jump_prompt_on_active(&mut self, forward: bool) {
        let Some(sess) = self.sessions.get_mut(self.active) else {
            return;
        };
        let prompts = sess.prompt_lines();
        if prompts.is_empty() {
            self.flash = "No prompt markers detected in scrollback.".into();
            return;
        }
        let offset = sess.term.renderable_content().display_offset as i32;
        let center_line = (sess.rows as i32) / 3 - offset;
        let target = if forward {
            prompts
                .iter()
                .copied()
                .find(|&l| l > center_line)
                .unwrap_or(*prompts.last().unwrap())
        } else {
            prompts
                .iter()
                .rev()
                .copied()
                .find(|&l| l < center_line)
                .unwrap_or(prompts[0])
        };
        sess.scroll_to_line(target);
    }

    fn open_hint_mode(&mut self) {
        let Some(sess) = self.sessions.get(self.active) else {
            return;
        };
        let visible = sess.visible_rows_for_hints();
        let targets = cli_intel::scan_visible_hints(&visible);
        if targets.is_empty() {
            self.toast = Some((
                "No IPs, interfaces, URLs, or paths visible on screen".into(),
                Instant::now(),
            ));
            return;
        }
        self.hint_mode = Some(cli_intel::HintModeState {
            typed: String::new(),
            picked: None,
            targets,
        });
    }

    fn poll_hint_mode_input(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.hint_mode.take() else {
            return;
        };
        let mut keep = true;
        let mut chosen_action: Option<(char, cli_intel::HintTarget)> = None;
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                keep = false;
                return;
            }
            if let Some(ref picked) = state.picked {
                for (key, act) in [
                    (egui::Key::Enter, 'c'),
                    (egui::Key::C, 'c'),
                    (egui::Key::I, 'i'),
                    (egui::Key::P, 'p'),
                    (egui::Key::T, 't'),
                    (egui::Key::S, 's'),
                    (egui::Key::N, 'n'),
                ] {
                    if i.consume_key(egui::Modifiers::NONE, key) {
                        chosen_action = Some((act, picked.clone()));
                        keep = false;
                        break;
                    }
                }
                i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
                return;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace) {
                state.typed.pop();
            }
            let mut appended = String::new();
            i.events.retain(|ev| match ev {
                egui::Event::Text(t) => {
                    for ch in t.chars() {
                        if ch.is_ascii_alphabetic() {
                            appended.push(ch.to_ascii_lowercase());
                        }
                    }
                    false
                }
                _ => true,
            });
            if !appended.is_empty() {
                state.typed.push_str(&appended);
                let matches: Vec<&cli_intel::HintTarget> = state
                    .targets
                    .iter()
                    .filter(|t| t.code.starts_with(&state.typed))
                    .collect();
                if matches.len() == 1 && matches[0].code == state.typed {
                    state.picked = Some(matches[0].clone());
                } else if matches.is_empty() {
                    state.typed.clear();
                }
            }
        });

        if let Some((act, target)) = chosen_action {
            let host_only = target
                .text
                .split('/')
                .next()
                .unwrap_or(&target.text)
                .to_string();
            match act {
                'c' => self.copy_to_clipboard(ctx, target.text),
                'i' => {
                    if let Some(sess) = self.sessions.get(self.active) {
                        let bytes = paste_bytes(sess.term.mode(), target.text);
                        self.write_terminal_input(self.active, &bytes);
                    }
                }
                'p' => {
                    self.ping_host = host_only;
                    self.toolbox_tab = net_tools::ToolTab::Ping;
                    self.show_toolbox = true;
                    self.run_ping();
                }
                't' => {
                    self.trace_host = host_only;
                    self.toolbox_tab = net_tools::ToolTab::Traceroute;
                    self.show_toolbox = true;
                    self.run_trace();
                }
                's' => {
                    self.quick = host_only;
                    self.connect_quick();
                }
                'n' => {
                    if let Some((ip, pref, v6)) = extract_network_target(&target.text) {
                        if v6 {
                            self.sub6_ip = ip;
                            if let Some(p) = pref {
                                self.sub6_prefix = p;
                            }
                            self.toolbox_tab = net_tools::ToolTab::SubnetV6;
                        } else {
                            self.sub_ip = ip;
                            if let Some(p) = pref {
                                self.sub_prefix = p;
                            }
                            self.toolbox_tab = net_tools::ToolTab::SubnetV4;
                        }
                        self.show_toolbox = true;
                    } else {
                        self.copy_to_clipboard(ctx, target.text);
                    }
                }
                _ => {}
            }
        }
        if keep {
            self.hint_mode = Some(state);
        }
    }

    fn ensure_folder_named(&mut self, folder_name: &str) -> Option<String> {
        if let Some(existing) = self
            .folders
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(folder_name))
        {
            return Some(existing.id.clone());
        }
        let created = self
            .db
            .upsert_folder(&FolderInput {
                id: None,
                parent_id: None,
                name: folder_name.to_string(),
                sort_order: None,
            })
            .ok()?;
        let id = created.id.clone();
        self.refresh_folders();
        Some(id)
    }

    fn import_ssh_config_entries(
        &mut self,
        entries: Vec<opsterm_core::host_trust::SshConfigEntry>,
    ) {
        let folder_id = self.ensure_folder_named("SSH CONFIG");
        let mut added = 0usize;
        let mut updated = 0usize;
        for entry in entries {
            let existing_id = self
                .devices
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(&entry.alias))
                .map(|d| d.id.clone());
            if existing_id.is_some() {
                updated += 1;
            } else {
                added += 1;
            }
            let _ = self.db.upsert_session(&SavedSessionInput {
                id: existing_id,
                folder_id: folder_id.clone(),
                name: entry.alias.clone(),
                host: entry.hostname,
                port: entry.port,
                protocol: "ssh".into(),
                username: entry.user,
                ssh_alias: Some(entry.alias),
                identity_file: entry.identity_file,
                proxy_jump: entry.proxy_jump,
                tags: vec!["ssh-config".into()],
                description: None,
                notes: Some("Imported from ~/.ssh/config".into()),
                settings_override: None,
                credential_ref: None,
                is_favorite: false,
                sort_order: None,
            });
        }
        self.refresh_devices();
        self.toast = Some((
            format!("SSH config imported: {added} new, {updated} updated"),
            Instant::now(),
        ));
    }

    fn sync_netbox_devices(
        &mut self,
        items: Vec<netbox_sync::NetboxDevicePreview>,
        default_username: Option<String>,
        credential_ref: Option<String>,
    ) {
        let mut added = 0usize;
        let mut updated = 0usize;
        for dev in items {
            let folder_id = self.ensure_folder_named(&dev.folder_name);
            let existing = self
                .devices
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(&dev.name) || d.host == dev.host)
                .cloned();
            if existing.is_some() {
                updated += 1;
            } else {
                added += 1;
            }
            let ov = serde_json::json!({
                "pager": dev.vendor_pager,
                "backspace": dev.vendor_backspace,
            });
            let _ = self.db.upsert_session(&SavedSessionInput {
                id: existing.as_ref().map(|e| e.id.clone()),
                folder_id,
                name: dev.name,
                host: dev.host,
                port: existing.as_ref().map(|e| e.port).unwrap_or(22),
                protocol: "ssh".into(),
                username: existing
                    .as_ref()
                    .and_then(|e| e.username.clone())
                    .or_else(|| default_username.clone()),
                ssh_alias: None,
                identity_file: existing.as_ref().and_then(|e| e.identity_file.clone()),
                proxy_jump: existing.as_ref().and_then(|e| e.proxy_jump.clone()),
                tags: dev.tags,
                description: None,
                notes: Some(dev.notes),
                settings_override: Some(ov),
                credential_ref: existing
                    .as_ref()
                    .and_then(|e| e.credential_ref.clone())
                    .or_else(|| credential_ref.clone()),
                is_favorite: existing.as_ref().is_some_and(|e| e.is_favorite),
                sort_order: existing.as_ref().map(|e| e.sort_order),
            });
        }
        self.save_ui_settings();
        self.refresh_folders();
        self.refresh_devices();
        self.netbox_sync.open = false;
        self.toast = Some((
            format!("NetBox synced: {added} new, {updated} updated"),
            Instant::now(),
        ));
    }

    fn active_sp_vendor(&self, index: usize) -> sp_intel::SpVendor {
        let Some(sess) = self.sessions.get(index) else {
            return sp_intel::SpVendor::Generic;
        };
        let is_local = matches!(sess.origin, Origin::Local);
        let prompt_hint = sess.current_prompt_line_hint();
        let saved_dev = sess
            .saved_id
            .as_deref()
            .and_then(|sid| self.devices.iter().find(|d| d.id == sid));
        sp_intel::SpVendor::from_detected(button_bar::detect_vendor(
            is_local,
            &sess.title,
            saved_dev,
            &prompt_hint,
        ))
    }

    fn send_or_insert_cli(&mut self, index: usize, cli: &str, insert_only: bool) {
        if insert_only {
            self.command = cli.to_string();
            self.composer_open = true;
        } else if index < self.sessions.len() {
            let mut payload = cli.as_bytes().to_vec();
            payload.push(b'\r');
            self.write_terminal_input(index, &payload);
        }
    }

    fn capture_active_tab_into_log_analyzer(&mut self) {
        if let Some(sess) = self.sessions.get(self.active) {
            self.log_analyzer.active_tab_text = sess.scrollback_lines_vec().join("\n");
            self.log_analyzer.active_tab_label = format!("tab: {}", sess.title);
        } else {
            self.log_analyzer.active_tab_text.clear();
            self.log_analyzer.active_tab_label.clear();
        }
    }

    fn open_log_analyzer_for_active_tab(&mut self) {
        self.capture_active_tab_into_log_analyzer();
        self.log_analyzer.source_tab = log_analyzer::LogSourceTab::ActiveTab;
        self.logs_viewer.open = true;
        self.refresh_logs();
    }

    fn start_batch_audit_run(&mut self, targets: Vec<SavedSession>, effective_command: String) {
        let mut inputs = Vec::with_capacity(targets.len());
        for saved in &targets {
            let credential_ref = saved.credential_ref.clone().filter(|r| !r.is_empty());
            let secret = credential_ref
                .as_ref()
                .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
            let vendor = sp_intel::SpVendor::from_detected(button_bar::detect_vendor(
                false,
                &saved.name,
                Some(saved),
                "",
            ));
            inputs.push(batch_audit::BatchTargetInput {
                device_name: saved.name.clone(),
                vendor_badge: vendor.short().to_string(),
                command_override: None,
                skip_reason: None,
                spec: self.spec_for(saved),
                credential_ref,
                secret,
            });
        }
        self.batch_audit.launch(inputs, effective_command);
    }

    fn start_batch_audit_intent_run(&mut self, targets: Vec<SavedSession>, intent_id: String) {
        let Some(intent) = sp_intel::find_intent(&intent_id) else {
            return;
        };
        let mut inputs = Vec::with_capacity(targets.len());
        for saved in &targets {
            let credential_ref = saved.credential_ref.clone().filter(|r| !r.is_empty());
            let secret = credential_ref
                .as_ref()
                .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
            let vendor = sp_intel::SpVendor::from_detected(button_bar::detect_vendor(
                false,
                &saved.name,
                Some(saved),
                "",
            ));
            let translated = intent.translate(vendor).map(str::to_string);
            let skip_reason = if translated.is_none() {
                Some(format!(
                    "Skipped: intent '{}' is not mapped for {}",
                    intent.title,
                    vendor.label()
                ))
            } else {
                None
            };
            inputs.push(batch_audit::BatchTargetInput {
                device_name: saved.name.clone(),
                vendor_badge: vendor.short().to_string(),
                command_override: translated,
                skip_reason,
                spec: self.spec_for(saved),
                credential_ref,
                secret,
            });
        }
        self.batch_audit
            .launch(inputs, format!("[intent] {}", intent.title));
    }

    fn start_noc_triage_run(
        &mut self,
        pe_a: SavedSession,
        vendor_a: sp_intel::SpVendor,
        pe_b: Option<(SavedSession, sp_intel::SpVendor)>,
    ) {
        let build_input = |saved: &SavedSession, vendor: sp_intel::SpVendor| {
            let credential_ref = saved.credential_ref.clone().filter(|r| !r.is_empty());
            let secret = credential_ref
                .as_ref()
                .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
            noc_triage::TriageTargetInput {
                device_name: saved.name.clone(),
                spec: self.spec_for(saved),
                credential_ref,
                secret,
                vendor,
            }
        };
        let ta = build_input(&pe_a, vendor_a);
        let tb = pe_b.map(|(d, v)| build_input(&d, v));
        self.noc_triage.launch(ta, tb);
    }

    fn sftp_transfer_auth(
        &mut self,
        saved: &SavedSession,
    ) -> Result<remote_files::QueuedTransferSpec, String> {
        let credential_ref = saved.credential_ref.clone().filter(|r| !r.is_empty());
        if let Some(reference) = &credential_ref {
            if self.vault.is_none() && vault::is_locked_for(reference) {
                return Err("Vault is locked — unlock it in Tools > Credentials first".into());
            }
        }
        let secret = credential_ref
            .as_ref()
            .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
        Ok(remote_files::QueuedTransferSpec {
            spec: self.spec_for(saved),
            credential_ref,
            secret,
        })
    }

    fn enqueue_sftp_upload_file(&mut self, local_path: &str) {
        let local = local_path.trim().to_string();
        if local.is_empty() {
            return;
        }
        let meta = match std::fs::metadata(&local) {
            Ok(m) if m.is_file() => m,
            _ => {
                self.sftp_msg = format!("Local file not found: {local}");
                return;
            }
        };
        let devs = self.ssh_devices();
        let Some(saved) = devs.get(self.sftp_session).cloned() else {
            self.sftp_msg = "No SSH device selected".into();
            return;
        };
        let auth = match self.sftp_transfer_auth(&saved) {
            Ok(a) => a,
            Err(e) => {
                self.sftp_msg = e;
                return;
            }
        };
        let name = std::path::Path::new(&local)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("upload");
        let remote = format!("{}/{}", self.sftp_path.trim_end_matches('/'), name);
        self.sftp_transfers.enqueue(
            saved.id.clone(),
            saved.name.clone(),
            remote_files::TransferDirection::Upload,
            local,
            remote.clone(),
            meta.len(),
            auth,
        );
        self.sftp_msg = format!("Queued upload -> {remote}");
    }

    fn open_sftp_remote_editor(&mut self, remote_path: &str) {
        let devs = self.ssh_devices();
        let Some(saved) = devs.get(self.sftp_session).cloned() else {
            return;
        };
        let auth = match self.sftp_transfer_auth(&saved) {
            Ok(a) => a,
            Err(e) => {
                self.sftp_msg = e;
                return;
            }
        };
        match remote_files::RemoteFileEditor::open_remote(
            saved.name,
            remote_path.to_string(),
            auth.spec,
            auth.credential_ref,
            auth.secret,
        ) {
            Ok(ed) => self.sftp_editor = Some(ed),
            Err(e) => self.sftp_msg = e,
        }
    }

    #[cfg(test)]
    fn command_palette_entries(&self, query: &str) -> Vec<command_palette::PaletteEntry> {
        self.command_palette_entries_with_vendor(query, None)
    }

    fn command_palette_entries_with_vendor(
        &self,
        query: &str,
        vendor_override: Option<sp_intel::SpVendor>,
    ) -> Vec<command_palette::PaletteEntry> {
        use command_palette::{match_score, PaletteAction, PaletteEntry};
        let mut all = vec![
            PaletteEntry {
                category: "NOC & CLI",
                title: "Pre/Post Maintenance Snapshot Diff…".into(),
                detail: "Compare router/server CLI output before and after changes".into(),
                shortcut: "Ctrl+Shift+D",
                action: PaletteAction::OpenSnapshotDiff,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Snapshot last command output".into(),
                detail: "Capture latest CLI command block into Pre/Post Diff".into(),
                shortcut: "",
                action: PaletteAction::SnapshotLastCommand,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Copy last command output".into(),
                detail: "Copy output between the previous prompt and current prompt".into(),
                shortcut: "Ctrl+Shift+Y",
                action: PaletteAction::CopyLastCommandOutput,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Jump to previous command prompt".into(),
                detail: "Scroll up to the previous detected CLI prompt".into(),
                shortcut: "Ctrl+Shift+Up",
                action: PaletteAction::JumpPrevPrompt,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Jump to next command prompt".into(),
                detail: "Scroll down to the next detected CLI prompt".into(),
                shortcut: "Ctrl+Shift+Down",
                action: PaletteAction::JumpNextPrompt,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Keyboard Hint Picker (IPs / Interfaces / URLs)".into(),
                detail: "Overlay home-row badges on visible IPs, interfaces, and URLs".into(),
                shortcut: "Ctrl+Shift+O",
                action: PaletteAction::TriggerHintMode,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "SP Triage Pack (Multi-Vendor & E2E PE-A vs PE-B)…".into(),
                detail: "Run BGP/BFD/IGP/MPLS/SR/L2VPN/L3VPN playbooks across 1 or 2 routers"
                    .into(),
                shortcut: "Ctrl+Shift+N",
                action: PaletteAction::OpenSpTriage,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Analyze Active Tab Logs (Smart Log Analyzer)…".into(),
                detail: "Filter errors, collapse repeated flaps, and get root-cause hints".into(),
                shortcut: "",
                action: PaletteAction::AnalyzeActiveTabLogs,
            },
            PaletteEntry {
                category: "NOC & CLI",
                title: "Parallel Multi-Router Batch Audit…".into(),
                detail: "Run a read-only check or multi-vendor SP intent across a folder or tag"
                    .into(),
                shortcut: "",
                action: PaletteAction::OpenBatchAudit,
            },
            PaletteEntry {
                category: "View",
                title: "Toggle Timestamp Gutter (HH:MM:SS)".into(),
                detail: "Show or hide per-line arrival timestamps on the left".into(),
                shortcut: "Ctrl+Shift+M",
                action: PaletteAction::ToggleTimestamps,
            },
            PaletteEntry {
                category: "View",
                title: "Toggle Smart Network CLI Coloring".into(),
                detail: "Zero-config colors for BGP/interface states, IPs, and ASNs".into(),
                shortcut: "",
                action: PaletteAction::ToggleSmartCli,
            },
            PaletteEntry {
                category: "View",
                title: "Toggle Live Alert Triggers".into(),
                detail: "Highlight tabs on critical syslog/CLI events (BGP_IO_ERROR, Down)".into(),
                shortcut: "",
                action: PaletteAction::ToggleLiveAlerts,
            },
            PaletteEntry {
                category: "SSH & Inventory",
                title: "SSH Known-Hosts & Host-Key Manager…".into(),
                detail: "Probe SHA-256 server fingerprints and manage ~/.ssh/known_hosts".into(),
                shortcut: "",
                action: PaletteAction::OpenKnownHosts,
            },
            PaletteEntry {
                category: "SSH & Inventory",
                title: "Import from ~/.ssh/config…".into(),
                detail: "Import SSH aliases, ProxyJump, and identity paths".into(),
                shortcut: "",
                action: PaletteAction::OpenSshConfigImport,
            },
            PaletteEntry {
                category: "SSH & Inventory",
                title: "NetBox Dynamic Inventory Sync…".into(),
                detail: "Read-only sync of active routers & servers from NetBox API".into(),
                shortcut: "",
                action: PaletteAction::OpenNetboxSync,
            },
            PaletteEntry {
                category: "Session",
                title: "New local shell".into(),
                detail: "Open a local terminal tab".into(),
                shortcut: "Ctrl+Shift+T",
                action: PaletteAction::NewLocal,
            },
            PaletteEntry {
                category: "Session",
                title: "Connect to device…".into(),
                detail: "Search devices, SSH, or serial".into(),
                shortcut: "Ctrl+T",
                action: PaletteAction::OpenConnectPalette,
            },
            PaletteEntry {
                category: "Session",
                title: "Manage sessions".into(),
                detail: "Inspect, duplicate, or close open tabs".into(),
                shortcut: "Ctrl+Shift+E",
                action: PaletteAction::OpenSessions,
            },
            PaletteEntry {
                category: "Session",
                title: "Toggle Live Sync Input (broadcast keystrokes)".into(),
                detail: "Mirror keystrokes directly to selected tabs".into(),
                shortcut: "Ctrl+Shift+S",
                action: PaletteAction::ToggleSyncInput,
            },
            PaletteEntry {
                category: "Session",
                title: "Reconnect all offline sessions".into(),
                detail: "Reconnect every disconnected tab".into(),
                shortcut: "",
                action: PaletteAction::ReconnectAllOffline,
            },
            PaletteEntry {
                category: "Session",
                title: "Close all idle / offline tabs".into(),
                detail: "Keep live remote sessions open".into(),
                shortcut: "",
                action: PaletteAction::CloseAllIdle,
            },
            PaletteEntry {
                category: "Session",
                title: "Toggle session logging".into(),
                detail: "Start/stop writing terminal output to disk".into(),
                shortcut: "",
                action: PaletteAction::ToggleLogging,
            },
            PaletteEntry {
                category: "Session",
                title: "Export terminal output".into(),
                detail: "Save active buffer to exports/".into(),
                shortcut: "",
                action: PaletteAction::ExportOutput,
            },
            PaletteEntry {
                category: "Inventory",
                title: "New device".into(),
                detail: "Add an SSH, Telnet, or Serial device".into(),
                shortcut: "",
                action: PaletteAction::NewDevice,
            },
            PaletteEntry {
                category: "Inventory",
                title: "Export devices CSV".into(),
                detail: "Write saved inventory to CSV".into(),
                shortcut: "",
                action: PaletteAction::ExportCsv,
            },
            PaletteEntry {
                category: "Inventory",
                title: "Export encrypted backup…".into(),
                detail: "AES-256-GCM Argon2id backup file".into(),
                shortcut: "",
                action: PaletteAction::ExportBackup,
            },
            PaletteEntry {
                category: "Inventory",
                title: "Restore encrypted backup…".into(),
                detail: "Decrypt and merge a backup file".into(),
                shortcut: "",
                action: PaletteAction::RestoreBackup,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle devices sidebar".into(),
                detail: "Show or hide left inventory panel".into(),
                shortcut: "Ctrl+Shift+B",
                action: PaletteAction::ToggleSidebar,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle vertical split (side-by-side)".into(),
                detail: "Two panes left / right".into(),
                shortcut: "",
                action: PaletteAction::ToggleSplitVertical,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle horizontal split (top / bottom)".into(),
                detail: "Two panes stacked".into(),
                shortcut: "",
                action: PaletteAction::ToggleSplitHorizontal,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle 2×2 grid monitor".into(),
                detail: "Show up to 4 terminals simultaneously".into(),
                shortcut: "",
                action: PaletteAction::ToggleGrid,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle command composer".into(),
                detail: "Multi-line composer & broadcast panel".into(),
                shortcut: "Ctrl+Shift+P",
                action: PaletteAction::ToggleComposer,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle scratchpad".into(),
                detail: "Right-side quick notes panel".into(),
                shortcut: "",
                action: PaletteAction::ToggleScratchpad,
            },
            PaletteEntry {
                category: "Layout",
                title: "Find in terminal".into(),
                detail: "Search scrollback with regex/case support".into(),
                shortcut: "Ctrl+F",
                action: PaletteAction::ToggleFind,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle keyword highlight".into(),
                detail: "Colorize errors, BGP, OSPF, status".into(),
                shortcut: "",
                action: PaletteAction::ToggleHighlight,
            },
            PaletteEntry {
                category: "Layout",
                title: "Switch UI density (Compact / Standard)".into(),
                detail: format!("Current: {}", density().label()),
                shortcut: "",
                action: PaletteAction::ToggleDensity,
            },
            PaletteEntry {
                category: "Tools",
                title: "Network Toolbox · IPv4 Subnet".into(),
                detail: "CIDR calculator + subnet splitter".into(),
                shortcut: "",
                action: PaletteAction::OpenToolbox(net_tools::ToolTab::SubnetV4),
            },
            PaletteEntry {
                category: "Tools",
                title: "Network Toolbox · IPv6 Subnet".into(),
                detail: "Expand/compress & /64 count".into(),
                shortcut: "",
                action: PaletteAction::OpenToolbox(net_tools::ToolTab::SubnetV6),
            },
            PaletteEntry {
                category: "Tools",
                title: "Network Toolbox · ISO / IS-IS NET".into(),
                detail: "Encode/decode IS-IS NET from loopback".into(),
                shortcut: "",
                action: PaletteAction::OpenToolbox(net_tools::ToolTab::IsoNet),
            },
            PaletteEntry {
                category: "Tools",
                title: "Network Toolbox · TCP Port Probe".into(),
                detail: "Check open TCP ports with latency".into(),
                shortcut: "",
                action: PaletteAction::OpenToolbox(net_tools::ToolTab::TcpProbe),
            },
            PaletteEntry {
                category: "Tools",
                title: "Network Toolbox · Ping / Trace / DNS".into(),
                detail: "Diagnostics suite".into(),
                shortcut: "",
                action: PaletteAction::OpenToolbox(net_tools::ToolTab::Ping),
            },
            PaletteEntry {
                category: "Tools",
                title: "Open SFTP for Active SSH Tab".into(),
                detail: "Jump directly to the active SSH device in SFTP Browser".into(),
                shortcut: "",
                action: PaletteAction::OpenActiveTabSftp,
            },
            PaletteEntry {
                category: "Tools",
                title: "SFTP File Browser".into(),
                detail: "Browse, upload, download, rename remote files".into(),
                shortcut: "",
                action: PaletteAction::OpenSftp,
            },
            PaletteEntry {
                category: "Layout",
                title: "Toggle Quick Macro Button Bar".into(),
                detail: "Context-aware Juniper / Cisco / Huawei / MikroTik / Linux button bar"
                    .into(),
                shortcut: "",
                action: PaletteAction::ToggleButtonBar,
            },
            PaletteEntry {
                category: "Session",
                title: "Restore previous session snapshot".into(),
                detail: "Reopen tabs and Split/Grid layout from last session".into(),
                shortcut: "",
                action: PaletteAction::RestoreLastSession,
            },
            PaletteEntry {
                category: "Session",
                title: "Reset terminal modes (fix stuck mouse/cursor)".into(),
                detail: "Clear stuck mouse reporting, focus, alt-screen, and bracketed paste"
                    .into(),
                shortcut: "",
                action: PaletteAction::ResetTerminalModes,
            },
            PaletteEntry {
                category: "Tools",
                title: "SSH Tunnels (L / R / D)".into(),
                detail: "Manage port forwarding tunnels".into(),
                shortcut: "",
                action: PaletteAction::OpenTunnels,
            },
            PaletteEntry {
                category: "Tools",
                title: "Runbooks (Expect automation)".into(),
                detail: "Saved multi-step scripts".into(),
                shortcut: "",
                action: PaletteAction::OpenRunbooks,
            },
            PaletteEntry {
                category: "Tools",
                title: "Command Library".into(),
                detail: "Saved commands, risk badges, {{variables}}".into(),
                shortcut: "",
                action: PaletteAction::OpenCommandLibrary,
            },
            PaletteEntry {
                category: "Tools",
                title: "Session Logs Viewer".into(),
                detail: "Browse and search captured session logs".into(),
                shortcut: "",
                action: PaletteAction::OpenLogsViewer,
            },
            PaletteEntry {
                category: "Tools",
                title: "Workspaces".into(),
                detail: "Save & restore multi-device layouts".into(),
                shortcut: "",
                action: PaletteAction::OpenWorkspaces,
            },
            PaletteEntry {
                category: "Tools",
                title: "Credential Vault".into(),
                detail: "Manage encrypted credentials".into(),
                shortcut: "",
                action: PaletteAction::OpenCredentials,
            },
            PaletteEntry {
                category: "Settings",
                title: "Highlight rules…".into(),
                detail: "Customize keyword highlight colors".into(),
                shortcut: "",
                action: PaletteAction::OpenHighlightRules,
            },
            PaletteEntry {
                category: "Settings",
                title: "Settings…".into(),
                detail: "Appearance, terminal, SSH, vault".into(),
                shortcut: "Ctrl+,",
                action: PaletteAction::OpenSettings,
            },
        ];
        for (i, name) in THEME_NAMES.iter().enumerate() {
            all.push(PaletteEntry {
                category: "Theme",
                title: format!("Theme: {name}"),
                detail: if i == self.theme_idx {
                    "Active theme".into()
                } else {
                    "Switch UI theme".into()
                },
                shortcut: "",
                action: PaletteAction::SwitchTheme(i),
            });
        }
        for (i, s) in self.sessions.iter().enumerate() {
            all.push(PaletteEntry {
                category: "Tab",
                title: s.title.clone(),
                detail: format!("{} · {}", s.origin.protocol(), s.origin.target()),
                shortcut: "",
                action: PaletteAction::FocusTab(i),
            });
        }
        for (i, d) in self.devices.iter().enumerate() {
            all.push(PaletteEntry {
                category: "Device",
                title: d.name.clone(),
                detail: format!("{} · {}", d.protocol.to_uppercase(), d.host),
                shortcut: "",
                action: PaletteAction::ConnectDevice(i),
            });
        }
        let eff_vendor = vendor_override.unwrap_or_else(|| self.active_sp_vendor(self.active));
        for intent in sp_intel::SP_INTENTS {
            if let Some(cli) = intent.translate(eff_vendor) {
                all.push(PaletteEntry {
                    category: intent.protocol,
                    title: format!("{} [{}]", intent.title, eff_vendor.short()),
                    detail: format!("{cli}  ·  {}", intent.keywords),
                    shortcut: "",
                    action: PaletteAction::RunSpIntent(cli.to_string()),
                });
            }
        }
        for (i, c) in self.commands.iter().enumerate() {
            all.push(PaletteEntry {
                category: "Command",
                title: c.name.clone(),
                detail: truncate_label(&c.content, 56),
                shortcut: "",
                action: PaletteAction::RunCommand(i),
            });
        }
        if query.trim().is_empty() {
            all.truncate(28);
            return all;
        }
        let mut scored: Vec<(i32, PaletteEntry)> = all
            .into_iter()
            .filter_map(|entry| {
                let hay = format!("{} {} {}", entry.category, entry.title, entry.detail);
                match_score(&hay, query).map(|score| (score, entry))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0));
        scored.into_iter().take(28).map(|(_, e)| e).collect()
    }

    fn execute_palette_action(&mut self, action: command_palette::PaletteAction) {
        use command_palette::PaletteAction;
        match action {
            PaletteAction::NewLocal => self.new_local(),
            PaletteAction::OpenConnectPalette => self.open_connect_palette(),
            PaletteAction::NewDevice => self.editor = Some(EditorState::new()),
            PaletteAction::ToggleSidebar => {
                self.show_sidebar = !self.show_sidebar;
                self.save_ui_settings();
            }
            PaletteAction::ToggleSplitVertical => {
                self.grid = false;
                if self.split && self.split_dir == SplitDirection::Vertical {
                    self.split = false;
                } else {
                    self.split = true;
                    self.split_dir = SplitDirection::Vertical;
                }
            }
            PaletteAction::ToggleSplitHorizontal => {
                self.grid = false;
                if self.split && self.split_dir == SplitDirection::Horizontal {
                    self.split = false;
                } else {
                    self.split = true;
                    self.split_dir = SplitDirection::Horizontal;
                }
            }
            PaletteAction::ToggleGrid => {
                self.split = false;
                self.grid = !self.grid;
            }
            PaletteAction::ToggleComposer => self.composer_open = !self.composer_open,
            PaletteAction::ToggleScratchpad => self.show_scratch = !self.show_scratch,
            PaletteAction::ToggleFind => {
                self.toggle_find_bar();
            }
            PaletteAction::ToggleHighlight => {
                self.highlight = !self.highlight;
                self.save_ui_settings();
            }
            PaletteAction::ToggleLogging => self.toggle_active_log(),
            PaletteAction::ToggleSyncInput => {
                self.sync_input = !self.sync_input;
                self.flash = if self.sync_input {
                    "Live Sync Input ENABLED — keystrokes mirror to selected sessions".into()
                } else {
                    "Live Sync Input disabled".into()
                };
            }
            PaletteAction::ReconnectAllOffline => self.reconnect_all_offline(),
            PaletteAction::CloseAllIdle => self.close_all_idle(),
            PaletteAction::OpenToolbox(tab) => {
                self.show_toolbox = true;
                self.toolbox_tab = tab;
            }
            PaletteAction::OpenSftp => self.show_sftp = true,
            PaletteAction::OpenTunnels => self.show_tunnels = true,
            PaletteAction::OpenRunbooks => {
                self.show_runbooks = true;
                self.runbooks = self.db.list_runbooks().unwrap_or_default();
            }
            PaletteAction::OpenCommandLibrary => self.open_command_library(None),
            PaletteAction::OpenLogsViewer => {
                self.logs_viewer.open = true;
                self.refresh_logs();
            }
            PaletteAction::OpenSessions => self.show_sessions = true,
            PaletteAction::OpenWorkspaces => {
                self.show_ws = true;
                self.workspaces = self.db.list_workspaces().unwrap_or_default();
            }
            PaletteAction::OpenCredentials => self.show_credentials = true,
            PaletteAction::OpenSettings => self.show_settings = true,
            PaletteAction::OpenHighlightRules => self.show_hl = true,
            PaletteAction::ExportOutput => self.export_output(),
            PaletteAction::ExportCsv => self.export_devices_csv(),
            PaletteAction::ExportBackup => {
                self.export_open = true;
                self.export_error = None;
                self.export_msg = None;
                self.export_password.clear();
                self.export_confirm.clear();
            }
            PaletteAction::RestoreBackup => {
                self.restore_backup.open = true;
                self.restore_backup.error = None;
                self.restore_backup.msg = None;
            }
            PaletteAction::SwitchTheme(idx) => {
                self.theme_idx = idx;
                set_theme(theme_for(idx));
                self.save_ui_settings();
            }
            PaletteAction::ToggleDensity => {
                let next = match self.ui_settings.density {
                    UiDensity::Compact => UiDensity::Standard,
                    UiDensity::Standard => UiDensity::Compact,
                };
                self.ui_settings.density = next;
                set_density(next);
                self.save_ui_settings();
            }
            PaletteAction::OpenSnapshotDiff => {
                self.diff_window.open = true;
            }
            PaletteAction::SnapshotLastCommand => {
                self.capture_snapshot_from_active(true);
                self.diff_window.open = true;
            }
            PaletteAction::CopyLastCommandOutput => {
                if let Some(ctx) = self.context.clone() {
                    self.copy_last_command_from_active(&ctx);
                }
            }
            PaletteAction::JumpPrevPrompt => self.jump_prompt_on_active(false),
            PaletteAction::JumpNextPrompt => self.jump_prompt_on_active(true),
            PaletteAction::TriggerHintMode => self.open_hint_mode(),
            PaletteAction::ToggleTimestamps => {
                self.show_timestamps = !self.show_timestamps;
                self.save_ui_settings();
            }
            PaletteAction::ToggleSmartCli => {
                self.smart_cli_highlight = !self.smart_cli_highlight;
                self.save_ui_settings();
            }
            PaletteAction::ToggleLiveAlerts => {
                self.live_alerts_enabled = !self.live_alerts_enabled;
                self.save_ui_settings();
            }
            PaletteAction::OpenBatchAudit => {
                self.batch_audit.open = true;
            }
            PaletteAction::OpenSpTriage => {
                self.noc_triage.open = true;
            }
            PaletteAction::AnalyzeActiveTabLogs => {
                self.open_log_analyzer_for_active_tab();
            }
            PaletteAction::RunSpIntent(cli) => {
                self.send_or_insert_cli(self.active, &cli, false);
            }
            PaletteAction::OpenKnownHosts => {
                self.known_hosts_mgr.reload();
                self.known_hosts_mgr.open = true;
            }
            PaletteAction::OpenSshConfigImport => {
                self.ssh_config_import.loaded = false;
                self.ssh_config_import.open = true;
            }
            PaletteAction::OpenNetboxSync => {
                self.refresh_netbox_token_status();
                self.netbox_sync.open = true;
            }
            PaletteAction::ToggleButtonBar => {
                self.show_button_bar = !self.show_button_bar;
                self.save_ui_settings();
            }
            PaletteAction::OpenActiveTabSftp => {
                self.open_sftp_for_tab(self.active);
            }
            PaletteAction::RestoreLastSession => {
                self.restore_crash_recovery_snapshot();
            }
            PaletteAction::ResetTerminalModes => {
                if let Some(sess) = self.sessions.get_mut(self.active) {
                    sess.reset_terminal_modes();
                    self.toast = Some(("Reset terminal modes".into(), Instant::now()));
                }
            }
            PaletteAction::FocusTab(idx) => self.focus_tab(idx),
            PaletteAction::ConnectDevice(idx) => {
                if let Some(device) = self.devices.get(idx).cloned() {
                    self.open_saved(&device);
                }
            }
            PaletteAction::RunCommand(idx) => {
                if let Some(command) = self.commands.get(idx).cloned() {
                    self.trigger_saved_command(&command);
                }
            }
        }
    }

    fn ssh_devices(&self) -> Vec<SavedSession> {
        self.devices
            .iter()
            .filter(|s| s.protocol == "ssh")
            .cloned()
            .collect()
    }

    fn spec_for(&self, saved: &SavedSession) -> SshSpec {
        let cred_user = saved
            .credential_ref
            .as_deref()
            .and_then(|r| self.db.get_credential(r).ok().flatten())
            .and_then(|c| c.username);
        SshSpec {
            host: saved.host.clone(),
            port: saved.port,
            username: saved.username.clone().or(cred_user),
            identity_file: saved.identity_file.clone(),
            proxy_jump: saved.proxy_jump.clone(),
            name: Some(saved.name.clone()),
            term: Some("xterm-256color".into()),
            connect_timeout: Some(20),
            server_alive_interval: Some(60),
            x11_forwarding: false,
            forward_agent: false,
            compression: false,
            certificate_file: None,
            pkcs11_provider: None,
            engine: Some("openssh".into()),
            legacy_crypto: saved
                .settings_override
                .as_ref()
                .and_then(|o| o.get("legacyCrypto"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            password: None,
        }
    }

    fn queue_sftp(&mut self, action: remote_files::Action) {
        if self.sftp_pending.is_some() {
            self.sftp_msg = "an SFTP operation is still running".into();
            return;
        }
        let devs = self.ssh_devices();
        let Some(saved) = devs.get(self.sftp_session) else {
            self.sftp_msg = "no SSH device".into();
            return;
        };
        let request = remote_files::Request {
            device_id: saved.id.clone(),
            path: self.sftp_path.clone(),
            action,
        };
        let credential_ref = saved.credential_ref.clone().filter(|r| !r.is_empty());
        if let Some(reference) = &credential_ref {
            if self.vault.is_none() && vault::is_locked_for(reference) {
                self.sftp_msg = "Vault is locked — unlock it in Tools › Credentials first".into();
                return;
            }
        }
        let secret = credential_ref
            .as_ref()
            .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
        match remote_files::Pending::start(self.spec_for(saved), request, credential_ref, secret) {
            Ok(pending) => {
                self.sftp_entries.clear();
                self.sftp_location = None;
                self.sftp_pending = Some(pending);
                self.sftp_msg = "SFTP operation running…".into();
            }
            Err(e) => self.sftp_msg = e,
        }
    }

    fn poll_sftp(&mut self) {
        let Some(pending) = self.sftp_pending.take() else {
            return;
        };
        let result = match pending.task.poll() {
            Ok(None) => {
                self.sftp_pending = Some(pending);
                return;
            }
            Ok(Some(result)) => result,
            Err(e) => Err(e),
        };
        let selected = self
            .ssh_devices()
            .get(self.sftp_session)
            .map(|s| s.id.clone());
        if selected.as_deref() != Some(&pending.device_id) || self.sftp_path != pending.path {
            self.sftp_msg =
                "previous SFTP operation finished; browse to refresh this directory".into();
            return;
        }
        match result {
            Ok(entries) => {
                self.sftp_msg = format!("{} entries", entries.len());
                self.sftp_entries = entries;
                self.sftp_location = Some((pending.device_id, pending.path));
            }
            Err(e) => {
                if opsterm_core::host_trust::looks_like_host_key_failure(&e)
                    && self.host_key_prompt.is_none()
                {
                    if let Some(saved) = self.devices.iter().find(|d| {
                        d.id == pending.device_id && d.protocol.eq_ignore_ascii_case("ssh")
                    }) {
                        let spec = self.ssh_spec_for_saved(saved);
                        self.host_key_prompt =
                            Some(ssh_trust::HostKeyPromptState::start_for_spec(spec, None));
                    }
                }
                self.sftp_msg = e;
            }
        }
    }

    fn sftp_browse(&mut self) {
        self.queue_sftp(remote_files::Action::List);
    }

    fn sftp_remove(&mut self, path: &str, is_dir: bool) {
        self.queue_sftp(remote_files::Action::Remove(path.to_owned(), is_dir));
    }

    fn sftp_mkdir(&mut self) {
        let name = self.sftp_new.trim().to_string();
        if name.is_empty() || self.sftp_pending.is_some() {
            return;
        }
        let target = format!("{}/{}", self.sftp_path.trim_end_matches('/'), name);
        self.queue_sftp(remote_files::Action::Mkdir(target));
        if self.sftp_pending.is_some() {
            self.sftp_new.clear();
        }
    }

    fn sftp_download(&mut self, remote: &str) {
        let devs = self.ssh_devices();
        let Some(saved) = devs.get(self.sftp_session).cloned() else {
            return;
        };
        let auth = match self.sftp_transfer_auth(&saved) {
            Ok(a) => a,
            Err(e) => {
                self.sftp_msg = e;
                return;
            }
        };
        let expected_bytes = self
            .sftp_entries
            .iter()
            .find(|e| e.path == remote)
            .map(|e| e.size)
            .unwrap_or(0);
        let name = remote.rsplit('/').next().unwrap_or("file");
        let base_dir = if self.sftp_transfers.download_dir.trim().is_empty() {
            std::env::temp_dir()
        } else {
            std::path::PathBuf::from(self.sftp_transfers.download_dir.trim())
        };
        let local = base_dir.join(name).to_string_lossy().into_owned();
        self.sftp_transfers.enqueue(
            saved.id,
            saved.name,
            remote_files::TransferDirection::Download,
            local.clone(),
            remote.to_string(),
            expected_bytes,
            auth,
        );
        self.sftp_msg = format!("Queued download -> {local}");
    }

    fn refresh_netbox_token_status(&mut self) {
        let in_vault = self
            .vault
            .as_ref()
            .and_then(|v| v.get_secret(netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME))
            .is_some_and(|s| !s.is_empty());
        let in_db = self
            .db
            .get_credential(netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME)
            .ok()
            .flatten()
            .is_some();
        self.netbox_sync.has_saved_token = in_vault || in_db;
    }

    fn tunnel_start(&mut self) {
        let devs = self.ssh_devices();
        let Some(saved) = devs.get(self.t_session) else {
            return;
        };
        let spec = TunnelSpec {
            kind: self.t_kind.clone(),
            bind_address: self.t_bind.clone(),
            bind_port: self.t_bind_port,
            dest_host: if self.t_kind == "dynamic" {
                None
            } else {
                Some(self.t_dest.clone())
            },
            dest_port: if self.t_kind == "dynamic" {
                None
            } else {
                Some(self.t_dest_port)
            },
            ssh_host: saved.host.clone(),
            ssh_port: saved.port,
            ssh_user: saved.username.clone(),
            identity_file: saved.identity_file.clone(),
            label: Some(saved.name.clone()),
            proxy_jump: saved.proxy_jump.clone(),
            legacy_crypto: saved
                .settings_override
                .as_ref()
                .and_then(|o| o.get("legacyCrypto"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            auto_reconnect: true,
        };
        let _ = self.tunnels.start(spec);
    }

    fn apply_vendor(&mut self, id: &str) -> Option<(String, String, String)> {
        let v = VENDORS.iter().find(|v| v.label == id)?;
        // seed commands if not already present
        let existing = self.db.list_commands().unwrap_or_default();
        for (name, content) in v.commands {
            if !existing.iter().any(|c| c.name == *name) {
                let _ = self.db.upsert_command(&opsterm_core::domain::CommandInput {
                    id: None,
                    group_id: None,
                    name: (*name).to_string(),
                    content: (*content).to_string(),
                    vendor_profile: Some(v.label.to_string()),
                    execute_mode: "insert".into(),
                    risk_level: "low".into(),
                    variables: serde_json::json!({}),
                    tags: vec![],
                });
            }
        }
        self.commands = self.db.list_commands().unwrap_or_default();
        // seed highlight rules
        for (kw, col) in v.highlights {
            if !self
                .hl_rules
                .iter()
                .any(|(k, _, _)| k.eq_ignore_ascii_case(kw))
            {
                self.hl_rules.push(((*kw).to_string(), *col, true));
            }
        }
        Some((
            v.pager.to_string(),
            v.backspace.to_string(),
            v.login.to_string(),
        ))
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || from >= self.sessions.len() || to >= self.sessions.len() {
            return;
        }
        let sess = self.sessions.remove(from);
        self.sessions.insert(to, sess);
        self.active = if self.active == from {
            to
        } else if from < self.active && self.active <= to {
            self.active - 1
        } else if to <= self.active && self.active < from {
            self.active + 1
        } else {
            self.active
        };
    }

    fn focus_tab(&mut self, index: usize) {
        if let Some(session) = self.sessions.get_mut(index) {
            session.unread_activity = false;
            let id = session.id;
            self.active = index;
            self.terminal_focus = Some(id);
        }
    }

    /// Recursively collect all devices inside `folder_id` and its descendants,
    /// then open each one in a tab (optionally switching straight into Grid view).
    fn connect_folder(&mut self, folder_id: &str, open_in_grid: bool) {
        let mut target_folders = HashSet::new();
        target_folders.insert(folder_id.to_string());
        loop {
            let before = target_folders.len();
            for folder in &self.folders {
                if folder
                    .parent_id
                    .as_ref()
                    .is_some_and(|pid| target_folders.contains(pid))
                {
                    target_folders.insert(folder.id.clone());
                }
            }
            if target_folders.len() == before {
                break;
            }
        }
        let devices: Vec<SavedSession> = self
            .devices
            .iter()
            .filter(|d| {
                d.folder_id
                    .as_ref()
                    .is_some_and(|fid| target_folders.contains(fid))
            })
            .cloned()
            .collect();
        let count = devices.len();
        for device in devices {
            self.open_saved(&device);
        }
        if open_in_grid && self.sessions.len() >= 2 {
            self.split = false;
            self.grid = true;
        }
        self.flash = if count == 0 {
            "No devices in that folder".into()
        } else {
            format!("Opening {count} device(s) from folder")
        };
    }

    fn reconnect_all_offline(&mut self) {
        let offline: Vec<usize> = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| s.exited && !s.opening)
            .map(|(i, _)| i)
            .collect();
        let count = offline.len();
        for i in offline {
            self.reconnect_at(i);
        }
        self.flash = if count == 0 {
            "All sessions are already live".into()
        } else {
            format!("Reconnecting {count} offline session(s)")
        };
    }

    fn close_all_idle(&mut self) {
        let mut closed = 0usize;
        let mut idx = self.sessions.len();
        while idx > 0 {
            idx -= 1;
            if !self.sessions[idx].close_is_risky() {
                self.close_tab(idx);
                closed += 1;
            }
        }
        self.flash = if closed == 0 {
            "No idle tabs to close".into()
        } else {
            format!("Closed {closed} idle tab(s)")
        };
    }

    fn toggle_log_at(&mut self, index: usize) {
        let Some(sess) = self.sessions.get_mut(index) else {
            return;
        };
        let was_logging = sess.log_path.is_some();
        let prev_id = sess.log_id.take();
        let prev_path = sess.log_path.clone();
        let title = sess.title.clone();
        let saved_id = sess.saved_id.clone();
        sess.toggle_log_with_options(
            self.ui_settings.clean_audit_logs,
            self.ui_settings.audit_log_timestamps,
        );
        if was_logging {
            if let Some(id) = prev_id {
                let bytes = prev_path
                    .as_deref()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.len() as i64)
                    .unwrap_or(0);
                let _ = self.db.record_log_end(&id, bytes);
            }
            self.flash = format!("Stopped logging {title}");
        } else if let Some(path) = sess.log_path.clone() {
            let log_id = format!("log-{}-{}", sess.id, chrono_like_timestamp());
            if self
                .db
                .record_log_start(&log_id, saved_id.as_deref(), Some(&title), &path)
                .is_ok()
            {
                sess.log_id = Some(log_id);
            }
            self.flash = format!("Logging to {path}");
        }
    }

    fn write_terminal_input(&mut self, active: usize, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.sync_input {
            let mut sent = 0usize;
            for (i, sess) in self.sessions.iter_mut().enumerate() {
                if !sess.exited && !sess.opening && (sess.broadcast_selected || i == active) {
                    sess.term
                        .scroll_display(alacritty_terminal::grid::Scroll::Bottom);
                    sess.scroll_pixels = 0.0;
                    if sess.write(bytes).is_ok() {
                        sess.reconnect_tracker.touch_io();
                        sent += 1;
                    }
                    sess.clear_selection();
                }
            }
            if sent == 0 {
                self.flash = "No live sync targets".into();
            }
        } else if let Some(sess) = self.sessions.get_mut(active) {
            sess.term
                .scroll_display(alacritty_terminal::grid::Scroll::Bottom);
            sess.scroll_pixels = 0.0;
            if let Err(error) = sess.write(bytes) {
                self.flash = error.to_string();
            } else {
                sess.reconnect_tracker.touch_io();
            }
            sess.clear_selection();
        }
    }

    fn paste_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(state) = self.paste_confirm.take() else {
            return;
        };
        let mut cancel = false;
        let mut send_now = false;
        let mut to_composer = false;
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let target_label = if self.sync_input {
            let n = self
                .sessions
                .iter()
                .filter(|s| s.broadcast_selected && !s.exited && !s.opening)
                .count();
            format!("{n} synced session(s)")
        } else {
            self.sessions
                .get(state.target_session_idx)
                .map(|s| s.title.clone())
                .unwrap_or_else(|| "terminal".into())
        };
        let modal = egui::Modal::new(egui::Id::new("opsterm-paste-confirm"))
            .frame(modal_frame(ctx))
            .backdrop_color(Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(470.0);
                ui.horizontal(|ui| {
                    pill(ui, &format!("{} LINES", state.line_count), warn());
                    ui.label(egui::RichText::new("Confirm multi-line paste").strong());
                });
                ui.label(
                    egui::RichText::new(format!(
                        "Pasting multiple lines directly into {target_label} may execute commands immediately."
                    ))
                    .small()
                    .color(muted()),
                );
                ui.add_space(4.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("paste-preview-scroll")
                        .max_height(170.0)
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(&state.text)
                                    .monospace()
                                    .small()
                                    .color(text_c()),
                            );
                        });
                });
                ui.add_space(4.0);
                let is_serial = self
                    .sessions
                    .get(state.target_session_idx)
                    .is_some_and(|s| matches!(s.origin, Origin::Serial(_)));
                let mut chosen_pace = if is_serial
                    && self.ui_settings.paste_pace == session_stability::PastePace::RouterSafe
                {
                    session_stability::PastePace::SerialSafe
                } else {
                    self.ui_settings.paste_pace
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Send pace:").small().color(muted()));
                    for pace in [
                        session_stability::PastePace::Instant,
                        session_stability::PastePace::RouterSafe,
                        session_stability::PastePace::SerialSafe,
                    ] {
                        if status_pill(
                            ui,
                            pace.label(),
                            chosen_pace == pace,
                            accent(),
                            "Line-by-line pacing prevents UART/VTY buffer overflow on routers & OLT consoles",
                        )
                        .clicked()
                        {
                            chosen_pace = pace;
                            self.ui_settings.paste_pace = pace;
                            self.save_ui_settings();
                        }
                    }
                });
                dialog_footer(
                    ui,
                    |ui| {
                        if ui.compact("Edit in Composer").clicked() {
                            to_composer = true;
                        }
                    },
                    |ui| {
                        if ui.add(primary_button("Paste to terminal")).clicked() {
                            send_now = true;
                        }
                        if ui.compact("Cancel").clicked() {
                            cancel = true;
                        }
                    },
                );
                if send_now {
                    self.ui_settings.paste_pace = chosen_pace;
                }
            });
        if escape || modal.should_close() {
            cancel = true;
        }
        if to_composer {
            self.command = state.text;
            self.composer_open = true;
        } else if send_now {
            let pace = self.ui_settings.paste_pace;
            if pace == session_stability::PastePace::Instant {
                if let Some(sess) = self.sessions.get(state.target_session_idx) {
                    let bytes = paste_bytes(sess.term.mode(), state.text);
                    self.write_terminal_input(state.target_session_idx, &bytes);
                }
            } else if let Some(sess) = self.sessions.get(state.target_session_idx) {
                self.active_paced_paste = session_stability::PacedPasteJob::new(
                    sess.id,
                    self.sync_input,
                    &state.text,
                    pace,
                    Instant::now(),
                );
            }
        } else if !cancel {
            self.paste_confirm = Some(state);
        }
    }

    fn cycle_tab(&mut self, forward: bool) {
        let count = self.sessions.len();
        if count == 0 {
            return;
        }
        let next = if forward {
            (self.active + 1) % count
        } else {
            (self.active + count - 1) % count
        };
        self.focus_tab(next);
    }

    fn activate_tab_number(&mut self, number: usize) {
        if number < self.sessions.len() {
            self.focus_tab(number);
        }
    }

    /// Open another session to the same target as `index` without touching it.
    fn duplicate_session(&mut self, index: usize) {
        let Some(session) = self.sessions.get(index) else {
            return;
        };
        let origin = session.origin.clone();
        let title = session.title.clone();
        let saved_id = session.saved_id.clone();
        let saved = saved_id
            .as_deref()
            .and_then(|id| self.devices.iter().find(|device| device.id == id).cloned());
        if let Some(saved) = saved {
            self.open_saved_new(&saved);
            return;
        }
        self.queue_connection(
            connections::Request {
                title: format!("{title} (copy)"),
                origin,
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            None,
        );
    }

    /// Close every other tab that can be closed without a prompt. Live sessions
    /// are kept so a stray menu click can never tear down remote work.
    fn close_other_tabs(&mut self, keep: usize) {
        let Some(keep_id) = self.sessions.get(keep).map(|session| session.id) else {
            return;
        };
        let mut kept_live = 0;
        let mut index = self.sessions.len();
        while index > 0 {
            index -= 1;
            if self.sessions[index].id == keep_id {
                continue;
            }
            if self.sessions[index].close_is_risky() {
                kept_live += 1;
                continue;
            }
            self.close_tab(index);
        }
        if let Some(position) = self
            .sessions
            .iter()
            .position(|session| session.id == keep_id)
        {
            self.active = position;
        }
        if kept_live > 0 {
            self.flash = format!(
                "Closed idle tabs; {kept_live} live session(s) kept — close those individually"
            );
        }
    }

    /// Close idle tabs to the right of `index`; live sessions stay open.
    fn close_tabs_to_right(&mut self, index: usize) {
        if index + 1 >= self.sessions.len() {
            return;
        }
        let mut kept_live = 0;
        let mut current = self.sessions.len();
        while current > index + 1 {
            current -= 1;
            if self.sessions[current].close_is_risky() {
                kept_live += 1;
                continue;
            }
            self.close_tab(current);
        }
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
        if kept_live > 0 {
            self.flash = format!("Closed idle tabs to the right; {kept_live} live session(s) kept");
        }
    }

    fn rename_tab(&mut self, id: u64, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            self.flash = "Tab name cannot be empty".into();
            return false;
        }
        let title: String = name.chars().take(80).collect();
        if let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) {
            session.title = title;
            return true;
        }
        false
    }

    fn risky_session_count(&self) -> usize {
        self.sessions
            .iter()
            .filter(|session| session.close_is_risky())
            .count()
    }

    fn request_close_tab(&mut self, index: usize) {
        let Some(session) = self.sessions.get(index) else {
            return;
        };
        self.close_input_blocked = true;
        self.close_blocked_frame = self.context.as_ref().map(|ctx| ctx.cumulative_frame_nr());
        let risky = session.close_is_risky();
        if !risky {
            self.close_tab(index);
            self.terminal_focus = self.sessions.get(self.active).map(|session| session.id);
            if let Some(ctx) = &self.context {
                close_confirmation::discard_background_keyboard(ctx);
            }
            return;
        }
        self.close_confirmation
            .request(close_confirmation::Target::Tab {
                id: session.id,
                title: session.title.clone(),
            });
        if let Some(ctx) = &self.context {
            close_confirmation::discard_background_keyboard(ctx);
        }
    }

    fn protect_window_close(&mut self, ctx: &egui::Context) {
        if !self.allow_close
            && self.close_blocked_frame != Some(ctx.cumulative_frame_nr())
            && ctx.input(|i| i.viewport().close_requested())
        {
            // A simultaneous Enter must never reach a terminal or editor,
            // including when an idle workspace closes without a prompt.
            self.close_blocked_frame = Some(ctx.cumulative_frame_nr());
            let sessions = self.risky_session_count();
            if sessions > 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_confirmation
                    .request(close_confirmation::Target::Application { sessions });
            }
        }
    }

    fn confirm_close(&mut self, ctx: &egui::Context) {
        let Some(target) = self.close_confirmation.show(ctx) else {
            return;
        };
        match target {
            close_confirmation::Target::Tab { id, .. } => {
                if let Some(index) = self.sessions.iter().position(|session| session.id == id) {
                    self.close_tab(index);
                }
                self.terminal_focus = self.sessions.get(self.active).map(|session| session.id);
            }
            close_confirmation::Target::Application { .. } => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            close_confirmation::Target::Restart { path, .. } => match update::restart(&path) {
                Ok(()) => std::process::exit(0),
                Err(error) => self.updater.error = Some(error),
            },
        }
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.sessions.len() {
            return;
        }
        let id = self.sessions[index].id;
        self.sessions.remove(index);
        self.runners.retain(|r| r.target != id);
        self.queued_connections
            .retain(|q| q.request.target != Some(id));
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
        trim_heap();
    }

    fn export_output(&mut self) {
        let Some(sess) = self.sessions.get(self.active) else {
            return;
        };
        let text = sess.term_text();
        let title: String = sess
            .title
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir = data_dir().join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{title}_{}.txt", chrono_like_timestamp()));
        match std::fs::write(&path, text) {
            Ok(()) => self.flash = format!("exported to {}", path.display()),
            Err(e) => self.flash = format!("export failed: {e}"),
        }
    }

    fn export_backup(&mut self) {
        self.export_error = None;
        self.export_msg = None;
        let password = self.export_password.clone();
        if password != self.export_confirm {
            self.export_error = Some("Backup password confirmation does not match".into());
            return;
        }
        if password.chars().count() < 8 {
            self.export_error = Some("Backup password must be at least 8 characters".into());
            return;
        }
        let include_secrets = self.export_include_secrets;
        if include_secrets && vault::is_initialized() && self.vault.is_none() {
            self.export_error = Some(
                "Unlock the credential vault first, or export without credential secrets.".into(),
            );
            return;
        }

        let result = (|| -> opsterm_core::error::AppResult<(std::path::PathBuf, usize, usize)> {
            let sessions = self.db.list_sessions()?;
            let folders = self.db.list_folders()?;
            let commands = self.db.list_commands()?;
            let workspaces = self.db.list_workspaces()?;
            let runbooks = self.db.list_runbooks()?;
            let settings = self.db.load_settings()?;
            let records = self.db.list_credentials()?;
            let mut credentials = Vec::with_capacity(records.len());
            let mut included = 0;
            let mut missing = 0;
            for record in records {
                let secret = if include_secrets {
                    self.vault
                        .as_ref()
                        .and_then(|unlocked| unlocked.get_secret(&record.name))
                        .or_else(|| opsterm_core::credential::get(&record.name).ok())
                } else {
                    None
                };
                if include_secrets {
                    if secret.is_some() {
                        included += 1;
                    } else {
                        missing += 1;
                    }
                }
                credentials.push(serde_json::json!({
                    "name": record.name,
                    "username": record.username,
                    "kind": record.kind,
                    "tags": record.tags,
                    "createdAt": record.created_at,
                    "updatedAt": record.updated_at,
                    "secret": secret,
                }));
            }
            let payload = serde_json::json!({
                "schemaVersion": backup::BACKUP_VERSION,
                "createdAt": opsterm_core::domain::now_iso(),
                "appVersion": env!("CARGO_PKG_VERSION"),
                "containsSecrets": include_secrets,
                "devices": sessions,
                "folders": folders,
                "commands": commands,
                "workspaces": workspaces,
                "runbooks": runbooks,
                "settings": settings,
                "credentials": credentials,
            });
            let document = backup::encrypt_json(&payload, &password, include_secrets)?;

            let dir = data_dir().join("exports");
            std::fs::create_dir_all(&dir)?;
            let stamp = chrono_like_timestamp();
            let mut path = dir.join(format!("opsterm-backup-{stamp}.{}", backup::FILE_EXTENSION));
            let mut suffix = 1;
            while path.exists() {
                path = dir.join(format!(
                    "opsterm-backup-{stamp}-{suffix}.{}",
                    backup::FILE_EXTENSION
                ));
                suffix += 1;
            }
            let mut options = std::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&path)?;
            file.write_all(document.as_bytes())?;
            file.sync_all()?;
            Ok((path, included, missing))
        })();

        match result {
            Ok((path, included, missing)) => {
                self.export_password.clear();
                self.export_confirm.clear();
                let mut message = format!("Encrypted backup written to {}", path.display());
                if include_secrets {
                    message.push_str(&format!(" · {included} credential secret(s) included"));
                    if missing > 0 {
                        message.push_str(&format!(
                            ", {missing} unavailable (no vault or keyring secret)"
                        ));
                    }
                } else {
                    message.push_str(" · no credential secrets");
                }
                self.flash = message.clone();
                self.export_msg = Some(message);
                self.export_open = false;
            }
            Err(error) => self.export_error = Some(error.to_string()),
        }
    }

    fn export_backup_window(&mut self, ctx: &egui::Context) {
        if !self.export_open {
            return;
        }
        let mut open = true;
        egui::Window::new("Export encrypted backup")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.label(
                    "Creates one password-protected file containing devices, folders, \
                     commands, workspaces, runbooks, settings and — if selected — credential \
                     secrets. The file is encrypted with AES-256-GCM using an Argon2id key.",
                );
                ui.add_space(4.0);
                ui.checkbox(
                    &mut self.export_include_secrets,
                    "Include credential secrets (encrypted)",
                );
                if self.export_include_secrets && vault::is_initialized() && self.vault.is_none() {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Credential vault is locked.")
                                .small()
                                .color(Color32::from_rgb(229, 192, 123)),
                        );
                        if ui.compact("Unlock vault…").clicked() {
                            self.vault_prompt = true;
                        }
                    });
                }
                ui.label(
                    egui::RichText::new(
                        "There is no recovery: without this backup password the file cannot be opened.",
                    )
                    .small()
                    .color(muted()),
                );
                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.export_password)
                        .password(true)
                        .hint_text("Backup password (min. 8 characters)")
                        .desired_width(f32::INFINITY),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut self.export_confirm)
                        .password(true)
                        .hint_text("Confirm backup password")
                        .desired_width(f32::INFINITY),
                );
                ui.horizontal(|ui| {
                    if ui.button("Export").clicked() {
                        self.export_backup();
                    }
                    if ui.button("Cancel").clicked() {
                        self.export_open = false;
                        self.export_password.clear();
                        self.export_confirm.clear();
                        self.export_error = None;
                    }
                });
                if let Some(message) = &self.export_msg {
                    ui.colored_label(ok(), message);
                }
                if let Some(error) = &self.export_error {
                    ui.colored_label(Color32::from_rgb(224, 108, 117), error);
                }
            });
        if !open {
            self.export_open = false;
            self.export_password.clear();
            self.export_confirm.clear();
            self.export_error = None;
        }
    }

    fn run_dns(&mut self) {
        let host = self.dns_host.trim().to_string();
        if host.is_empty() {
            return;
        }
        let (tx, rx): (Sender<String>, Receiver<String>) = channel();
        self.dns_rx = Some(rx);
        self.dns_out = format!("resolving {host}…");
        std::thread::spawn(move || {
            let out = std::process::Command::new("nslookup")
                .arg(&host)
                .output()
                .or_else(|_| {
                    std::process::Command::new("getent")
                        .args(["hosts", &host])
                        .output()
                })
                .or_else(|_| std::process::Command::new("host").arg(&host).output());
            let text = match out {
                Ok(o) => {
                    let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
                    t.push_str(&String::from_utf8_lossy(&o.stderr));
                    t
                }
                Err(e) => format!("lookup failed: {e}"),
            };
            let _ = tx.send(text);
        });
    }

    fn run_trace(&mut self) {
        let host = self.trace_host.trim().to_string();
        if host.is_empty() {
            return;
        }
        let (tx, rx): (Sender<String>, Receiver<String>) = channel();
        self.trace_rx = Some(rx);
        self.trace_out = format!("traceroute {host}…");
        std::thread::spawn(move || {
            let out = std::process::Command::new("traceroute")
                .args(["-m", "20", "-w", "2", &host])
                .output()
                .or_else(|_| {
                    std::process::Command::new("tracepath")
                        .args(["-m", "20", &host])
                        .output()
                })
                .or_else(|_| {
                    std::process::Command::new("tracert")
                        .args(["-h", "20", "-w", "2000", &host])
                        .output()
                });
            let text = match out {
                Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
                Err(e) => format!("traceroute failed: {e}"),
            };
            let _ = tx.send(text);
        });
    }

    fn run_ping(&mut self) {
        let host = self.ping_host.trim().to_string();
        if host.is_empty() {
            return;
        }
        let count = self.ping_count.max(1);
        let (tx, rx): (Sender<String>, Receiver<String>) = channel();
        self.ping_rx = Some(rx);
        self.ping_out = format!("pinging {host}…");
        std::thread::spawn(move || {
            let out = ping_command(&host, count).output();
            let text = match out {
                Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
                Err(e) => format!("ping failed: {e}"),
            };
            let _ = tx.send(text);
        });
    }

    fn save_workspace(&mut self) {
        if self.ws_name.trim().is_empty() {
            self.ws_msg = "enter a name".into();
            return;
        }
        let devices: Vec<String> = self
            .sessions
            .iter()
            .filter_map(|s| s.saved_id.clone())
            .collect();
        let layout_mode = if self.grid {
            "grid"
        } else if self.split && self.split_dir == SplitDirection::Horizontal {
            "split-h"
        } else if self.split {
            "split-v"
        } else {
            "single"
        };
        let layout = serde_json::json!({
            "devices": devices,
            "layoutMode": layout_mode,
            "splitRatio": self.split_ratio,
        });
        let input = WorkspaceInput {
            id: None,
            name: self.ws_name.clone(),
            description: None,
            layout,
        };
        if self.db.upsert_workspace(&input).is_ok() {
            self.ws_msg = format!("saved {} device ref(s) ({layout_mode})", devices.len());
            self.workspaces = self.db.list_workspaces().unwrap_or_default();
        }
    }

    fn restore_workspace(&mut self, layout: &serde_json::Value) {
        let ids: Vec<String> = layout
            .get("devices")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let all = self.db.list_sessions().unwrap_or_default();
        let mut n = 0;
        for id in ids {
            if let Some(saved) = all.iter().find(|s| s.id == id) {
                self.open_saved_new(saved);
                n += 1;
            }
        }
        if let Some(ratio) = layout.get("splitRatio").and_then(|v| v.as_f64()) {
            self.split_ratio = (ratio as f32).clamp(0.2, 0.8);
        }
        if let Some(mode) = layout.get("layoutMode").and_then(|v| v.as_str()) {
            match mode {
                "grid" => {
                    self.split = false;
                    self.grid = true;
                }
                "split-h" => {
                    self.grid = false;
                    self.split = true;
                    self.split_dir = SplitDirection::Horizontal;
                }
                "split-v" => {
                    self.grid = false;
                    self.split = true;
                    self.split_dir = SplitDirection::Vertical;
                }
                _ => {
                    self.split = false;
                    self.grid = false;
                }
            }
        }
        self.ws_msg = format!("queued {n} session(s) for restore");
    }

    fn reconnect_active(&mut self) {
        self.reconnect_at(self.active);
    }

    fn reconnect_at(&mut self, idx: usize) {
        self.reconnect_at_with_approval(idx, None);
    }

    fn reconnect_at_with_approval(&mut self, idx: usize, approved_fp: Option<String>) {
        let Some(sess) = self.sessions.get(idx) else {
            return;
        };
        if self
            .pending_connections
            .iter()
            .any(|p| p.request.target == Some(sess.id))
            || self
                .queued_connections
                .iter()
                .any(|p| p.request.target == Some(sess.id))
        {
            return;
        }
        let target = sess.id;
        let title = sess.title.clone();
        let origin = sess.origin.clone();
        let saved = sess
            .saved_id
            .as_deref()
            .and_then(|id| self.db.get_session(id).ok());
        let secret = saved
            .as_ref()
            .and_then(|saved| saved.credential_ref.as_deref())
            .and_then(|reference| self.vault.as_ref()?.get_secret(reference));
        let dims = TerminalDimensions {
            cols: sess.cols as u16,
            rows: sess.rows as u16,
        };
        let previous = sess.provider();
        let request = connections::Request {
            title,
            origin,
            saved,
            secret,
            approved_host_key_fp: approved_fp,
            target: Some(target),
            dims,
        };
        self.runners.retain(|r| r.target != target);
        self.queue_connection(request, Some(previous));
    }

    fn pump_sessions(&mut self) {
        // Poll lifecycle even for panes that are not rendered, independently of
        // the output budget. Rotate the starting pane to avoid starvation.
        for session in &mut self.sessions {
            if !session.opening {
                let dead = !session.provider.is_alive();
                if dead && !session.exited {
                    session.ended_at.get_or_insert_with(Instant::now);
                }
                session.exited = dead;
            }
        }
        let count = self.sessions.len();
        if count == 0 {
            return;
        }
        let started = Instant::now();
        let alerts_on = self.live_alerts_enabled;
        for _ in 0..count {
            let index = self.pump_cursor % count;
            let before = self.sessions[index].output_bytes;
            let hit = self.sessions[index].pump_with_alerts(&self.alert_triggers, alerts_on);
            let id = self.sessions[index].id;
            if self.sessions[index].output_bytes > before {
                self.sessions[index].reconnect_tracker.touch_io();
            }
            if !self.sessions[index].exited && !self.sessions[index].opening {
                let alive_for = self.sessions[index].connected_at.elapsed();
                let out_bytes = self.sessions[index].output_bytes;
                self.sessions[index]
                    .reconnect_tracker
                    .record_live_health(alive_for, out_bytes);
                if matches!(
                    self.sessions[index].origin,
                    Origin::Telnet(_) | Origin::Serial(_)
                ) && self.sessions[index]
                    .reconnect_tracker
                    .take_anti_idle_due(Instant::now(), self.ui_settings.anti_idle_secs)
                {
                    let _ = self.sessions[index].write(b"\x00");
                }
            }
            if let Some(keyword) = hit {
                let title = self.sessions[index].title.clone();
                self.last_bell = Some(Instant::now());
                self.toast = Some((format!("ALERT on {title}: {keyword}"), Instant::now()));
            }
            if !self.sessions[index].exited
                && self.sessions[index].pending_interactive_fp.is_some()
                && self.sessions[index].has_interactive_host_key_prompt()
            {
                if let Some(fp) = self.sessions[index].pending_interactive_fp.take() {
                    let reply = format!("{fp}\r");
                    let _ = self.sessions[index].write(reply.as_bytes());
                }
            }
            if self.sessions[index].exited && !self.sessions[index].host_key_prompt_checked {
                if let Origin::Ssh(spec) = self.sessions[index].origin.clone() {
                    let tail = self.sessions[index].full_scrollback_text();
                    if opsterm_core::host_trust::looks_like_host_key_failure(&tail) {
                        self.sessions[index].host_key_prompt_checked = true;
                        if self.host_key_prompt.is_none() {
                            self.host_key_prompt =
                                Some(ssh_trust::HostKeyPromptState::start_for_spec(
                                    spec.clone(),
                                    Some(id),
                                ));
                        }
                    } else if self.sessions[index]
                        .ended_at
                        .is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
                    {
                        self.sessions[index].host_key_prompt_checked = true;
                    }
                } else {
                    self.sessions[index].host_key_prompt_checked = true;
                }
            }
            if index != self.active
                && !self.visible_session_ids.contains(&id)
                && self.sessions[index].output_bytes > before
            {
                self.sessions[index].unread_activity = true;
            }
            self.pump_cursor = (index + 1) % count;
            if started.elapsed() >= Duration::from_millis(4) {
                break;
            }
        }
    }

    /// Drain terminal replies (DA/DSR, OSC 10/11, window size) and route them
    /// back to the PTY. These are not cosmetic: Codex/opencode use OSC 10/11 to
    /// learn the real background/foreground, and many TUIs wait for DA/DSR.
    fn handle_session_events(&mut self, ctx: &egui::Context) {
        if self.sessions.is_empty() {
            return;
        }
        let colors = self.ui_settings.terminal_appearance.colors(bg(), text_c());
        let mut bell = false;
        for index in 0..self.sessions.len() {
            let events = self.sessions[index].drain_events();
            if events.is_empty() {
                continue;
            }
            let (cols, rows) = (self.sessions[index].cols, self.sessions[index].rows);
            let (cell_width, cell_height) = (
                self.sessions[index].cell_width.max(1.0) as u16,
                self.sessions[index].cell_height.max(1.0) as u16,
            );
            for event in events {
                match event {
                    Event::PtyWrite(text) => {
                        let _ = self.sessions[index].write(text.as_bytes());
                    }
                    Event::ColorRequest(color_index, format) => {
                        let rgb = terminal_query_color(&colors, color_index);
                        let reply = format(rgb);
                        let _ = self.sessions[index].write(reply.as_bytes());
                    }
                    Event::TextAreaSizeRequest(format) => {
                        let reply = format(WindowSize {
                            num_lines: rows as u16,
                            num_cols: cols as u16,
                            cell_width,
                            cell_height,
                        });
                        let _ = self.sessions[index].write(reply.as_bytes());
                    }
                    Event::ClipboardStore(_, text) => {
                        if !text.is_empty() && text.len() <= 4 * 1024 * 1024 {
                            ctx.copy_text(text);
                            self.toast =
                                Some(("Copied from terminal to clipboard".into(), Instant::now()));
                        }
                    }
                    Event::Bell => bell = true,
                    // OSC 52 reads need a clipboard backend that can read the
                    // system clipboard; unsupported reads are ignored safely.
                    Event::ClipboardLoad(_, _) => {}
                    _ => {}
                }
            }
        }
        if bell {
            self.last_bell = Some(Instant::now());
        }
    }

    /// Start an expect script on the active session and return a message that
    /// can be shown in the Runbooks window.
    fn run_script_on_active(&mut self, script: &str) -> String {
        self.flash.clear();
        let Some((target, title)) = self
            .sessions
            .get(self.active)
            .map(|session| (session.id, session.title.clone()))
        else {
            self.flash = "No active session — open a terminal first.".into();
            return self.flash.clone();
        };
        self.start_runner_for(target, script);
        let message = if self.flash.is_empty() {
            if self.runners.iter().any(|runner| runner.target == target) {
                format!("Running on {title}…")
            } else {
                "The script is empty or could not be started.".into()
            }
        } else {
            self.flash.clone()
        };
        self.flash = message.clone();
        message
    }

    fn stop_runner(&mut self) -> bool {
        let Some(target) = self.sessions.get(self.active).map(|session| session.id) else {
            return false;
        };
        let before = self.runners.len();
        self.runners.retain(|runner| runner.target != target);
        before != self.runners.len()
    }

    fn cancel_startup_pager(&mut self, target: u64) {
        if let Some(session) = self.sessions.iter_mut().find(|s| s.id == target) {
            session.startup_pager = None;
        }
    }

    fn start_runner_for(&mut self, target: u64, script: &str) {
        let steps = parse_expect(script);
        if steps.is_empty() {
            return;
        }
        if steps.len() > 1024 {
            self.flash = "script has too many steps".into();
            self.cancel_startup_pager(target);
            return;
        }
        for step in &steps {
            if let Step::WaitFor(pattern, _) = step {
                if let Err(e) = regex::Regex::new(pattern) {
                    self.flash = format!("invalid regex: {e}");
                    self.cancel_startup_pager(target);
                    return;
                }
            }
        }
        if self.runners.iter().any(|r| r.target == target) {
            self.flash = "a script is already running on this session".into();
            self.cancel_startup_pager(target);
            return;
        }
        self.runners.push(Runner {
            target,
            steps,
            index: 0,
            deadline: None,
        });
    }

    fn tick_runner(&mut self) {
        for mut r in std::mem::take(&mut self.runners) {
            let Some(session) = self.sessions.iter_mut().find(|s| s.id == r.target) else {
                self.flash = "script stopped: target session closed".into();
                continue;
            };
            if session.exited || !session.provider.is_alive() {
                self.flash = "script stopped: target session disconnected".into();
                continue;
            }
            let text = session.term_text();
            let now = Instant::now();
            let mut failed = false;
            // Bound work per frame, including scripts with many send steps.
            for _ in 0..64 {
                match r.steps.get(r.index) {
                    None => break,
                    Some(Step::Send(data, enter)) => {
                        let mut bytes = data.as_bytes().to_vec();
                        if *enter {
                            bytes.push(b'\r');
                        }
                        if let Err(e) = session.provider.write(&bytes) {
                            self.flash = format!("script write failed: {e}");
                            failed = true;
                            break;
                        }
                        if let Some(pager) = session.startup_pager.as_mut() {
                            pager.after_script_write(session.output_bytes);
                        }
                        r.index += 1;
                    }
                    Some(Step::Sleep(ms)) => {
                        let dl = *r
                            .deadline
                            .get_or_insert(now + Duration::from_millis((*ms).min(600_000)));
                        if now < dl {
                            break;
                        }
                        r.deadline = None;
                        r.index += 1;
                    }
                    Some(Step::WaitFor(pattern, ms)) => {
                        let dl = *r
                            .deadline
                            .get_or_insert(now + Duration::from_millis((*ms).min(600_000)));
                        match regex::Regex::new(pattern) {
                            Ok(re) if re.is_match(&text) => {
                                r.deadline = None;
                                r.index += 1;
                            }
                            Ok(_) if now < dl => break,
                            Ok(_) => {
                                self.flash = format!("script timeout waiting for {pattern}");
                                failed = true;
                                break;
                            }
                            Err(e) => {
                                self.flash = format!("invalid regex: {e}");
                                failed = true;
                                break;
                            }
                        }
                    }
                }
            }
            if failed {
                session.startup_pager = None;
            }
            if !failed && r.index < r.steps.len() {
                self.runners.push(r);
            }
        }
        self.tick_startup_pagers();
    }

    fn enable_legacy_crypto_and_retry(&mut self, idx: usize) {
        let Some(sess) = self.sessions.get_mut(idx) else {
            return;
        };
        if let Origin::Ssh(ref mut spec) = sess.origin {
            spec.legacy_crypto = true;
        }
        let saved_id = sess.saved_id.clone();
        if let Some(sid) = saved_id {
            if let Ok(device) = self.db.get_session(&sid) {
                let mut ed = EditorState::from_saved(&device);
                ed.legacy_crypto = true;
                let _ = self.save_editor(&ed);
            }
        }
        self.toast = Some((
            "Enabled Legacy Router SSH Crypto — reconnecting…".into(),
            Instant::now(),
        ));
        self.reconnect_at(idx);
    }

    fn open_sftp_for_tab(&mut self, tab_idx: usize) {
        let Some(sess) = self.sessions.get(tab_idx) else {
            self.show_sftp = true;
            return;
        };
        let Origin::Ssh(spec) = sess.origin.clone() else {
            self.toast = Some(("Active tab is not an SSH session".into(), Instant::now()));
            self.show_sftp = true;
            return;
        };
        let saved_id = sess.saved_id.clone();
        let ssh_devs = self.ssh_devices();
        let matched_pos = saved_id
            .as_deref()
            .and_then(|sid| ssh_devs.iter().position(|d| d.id == sid))
            .or_else(|| {
                ssh_devs
                    .iter()
                    .position(|d| d.host.eq_ignore_ascii_case(&spec.host) && d.port == spec.port)
            });
        if let Some(pos) = matched_pos {
            self.sftp_session = pos;
            self.show_sftp = true;
            self.sftp_browse();
        } else {
            let title = sess.title.clone();
            let input = SavedSessionInput {
                id: None,
                folder_id: None,
                name: title,
                host: spec.host.clone(),
                port: spec.port,
                protocol: "ssh".into(),
                username: spec.username.clone(),
                ssh_alias: None,
                identity_file: spec.identity_file.clone(),
                proxy_jump: spec.proxy_jump.clone(),
                tags: vec!["quick-sftp".into()],
                description: None,
                notes: None,
                settings_override: if spec.legacy_crypto {
                    Some(serde_json::json!({ "legacyCrypto": true }))
                } else {
                    None
                },
                credential_ref: None,
                is_favorite: false,
                sort_order: None,
            };
            if let Ok(saved) = self.db.upsert_session(&input) {
                self.refresh_devices();
                if let Some(pos) = self.ssh_devices().iter().position(|d| d.id == saved.id) {
                    self.sftp_session = pos;
                    self.show_sftp = true;
                    self.sftp_browse();
                    return;
                }
            }
            self.show_sftp = true;
        }
    }

    fn tick_auto_reconnect(&mut self, ctx: &egui::Context) {
        if !self.auto_reconnect {
            return;
        }
        let now = Instant::now();
        let mut due_indices = Vec::new();
        let mut earliest_wait: Option<Duration> = None;
        for i in 0..self.sessions.len() {
            if !self.sessions[i].exited || self.sessions[i].opening {
                continue;
            }
            let is_local = matches!(self.sessions[i].origin, Origin::Local);
            let diag = self.sessions[i]
                .connection_error
                .clone()
                .unwrap_or_else(|| self.sessions[i].full_scrollback_text());
            if self.sessions[i]
                .reconnect_tracker
                .schedule_if_eligible(now, is_local, &diag)
            {
                if self.sessions[i].reconnect_tracker.pop_due(now) {
                    due_indices.push(i);
                } else if let Some(due) = self.sessions[i].reconnect_tracker.next_retry_at {
                    let wait = due.saturating_duration_since(now);
                    earliest_wait = Some(earliest_wait.map_or(wait, |cur| cur.min(wait)));
                }
            }
        }
        for i in due_indices {
            self.reconnect_at(i);
        }
        if let Some(wait) = earliest_wait {
            ctx.request_repaint_after(wait.min(Duration::from_secs(1)));
        }
    }

    fn tick_paced_paste(&mut self, ctx: &egui::Context) {
        let Some(mut job) = self.active_paced_paste.take() else {
            return;
        };
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.toast = Some(("Stopped multi-line paste".into(), Instant::now()));
            return;
        }
        let now = Instant::now();
        if let Some(bytes) = job.poll_next_line(now) {
            if !bytes.is_empty() {
                if let Some(idx) = self
                    .sessions
                    .iter()
                    .position(|s| s.id == job.target_session_id)
                {
                    let prev_sync = self.sync_input;
                    self.sync_input = job.sync_broadcast;
                    self.write_terminal_input(idx, &bytes);
                    self.sync_input = prev_sync;
                } else {
                    return;
                }
            }
        }
        if !job.is_done() {
            let delay = job.delay().max(Duration::from_millis(8));
            ctx.request_repaint_after(delay);
            self.active_paced_paste = Some(job);
        }
    }

    fn sync_crash_recovery_snapshot(&mut self) {
        use std::hash::{Hash, Hasher};
        if self.sessions.is_empty() {
            return;
        }
        let mut tabs = Vec::new();
        for s in &self.sessions {
            if let Some(ref did) = s.saved_id {
                tabs.push(session_stability::SavedTabEntry::SavedDevice {
                    device_id: did.clone(),
                    title: s.title.clone(),
                });
            } else {
                match &s.origin {
                    Origin::Ssh(sp) => tabs.push(session_stability::SavedTabEntry::AdHocSsh {
                        title: s.title.clone(),
                        host: sp.host.clone(),
                        port: sp.port,
                        username: sp.username.clone(),
                        legacy_crypto: sp.legacy_crypto,
                    }),
                    Origin::Telnet(tp) => {
                        tabs.push(session_stability::SavedTabEntry::AdHocTelnet {
                            title: s.title.clone(),
                            host: tp.host.clone(),
                            port: tp.port,
                            username: tp.username.clone(),
                        })
                    }
                    _ => {}
                }
            }
        }
        if tabs.is_empty() {
            return;
        }
        let layout = if self.grid {
            "grid"
        } else if self.split {
            match self.split_dir {
                SplitDirection::Horizontal => "split_h",
                SplitDirection::Vertical => "split_v",
            }
        } else {
            "single"
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for t in &tabs {
            format!("{t:?}").hash(&mut hasher);
        }
        layout.hash(&mut hasher);
        self.active.hash(&mut hasher);
        ((self.split_ratio * 100.0) as i32).hash(&mut hasher);
        let fp = hasher.finish();
        if fp == self.last_snapshot_hash {
            return;
        }
        self.last_snapshot_hash = fp;
        let snap = session_stability::CrashRecoverySnapshot {
            tabs,
            active_index: self.active,
            layout: layout.to_string(),
            split_ratio: self.split_ratio,
            saved_at_hms: opsterm_core::domain::now_local_hms_string(),
        };
        let _ = self
            .db
            .save_named_setting(session_stability::CRASH_RECOVERY_SETTING_KEY, &snap);
    }

    fn dismiss_crash_recovery_snapshot(&mut self) {
        self.recoverable_snapshot = None;
        let empty = session_stability::CrashRecoverySnapshot::default();
        let _ = self
            .db
            .save_named_setting(session_stability::CRASH_RECOVERY_SETTING_KEY, &empty);
    }

    fn restore_crash_recovery_snapshot(&mut self) {
        let Some(snap) = self.recoverable_snapshot.take() else {
            self.toast = Some(("No previous session snapshot found".into(), Instant::now()));
            return;
        };
        let mut opened = 0usize;
        for entry in snap.tabs {
            match entry {
                session_stability::SavedTabEntry::SavedDevice { device_id, .. } => {
                    if let Some(dev) = self.devices.iter().find(|d| d.id == device_id).cloned() {
                        self.open_saved_new(&dev);
                        opened += 1;
                    }
                }
                session_stability::SavedTabEntry::AdHocSsh {
                    title,
                    host,
                    port,
                    username,
                    legacy_crypto,
                } => {
                    let spec = SshSpec {
                        host,
                        port,
                        username,
                        identity_file: None,
                        proxy_jump: None,
                        name: Some(title.clone()),
                        term: Some("xterm-256color".into()),
                        connect_timeout: Some(self.ui_settings.ssh_connect_timeout_secs),
                        server_alive_interval: Some(self.ui_settings.ssh_keepalive_secs),
                        x11_forwarding: false,
                        forward_agent: false,
                        compression: false,
                        certificate_file: None,
                        pkcs11_provider: None,
                        engine: Some(self.ui_settings.ssh_engine.clone()),
                        legacy_crypto,
                        password: None,
                    };
                    self.spawn_ssh(spec, title);
                    opened += 1;
                }
                session_stability::SavedTabEntry::AdHocTelnet {
                    title,
                    host,
                    port,
                    username,
                } => {
                    let spec = TelnetSpec {
                        host,
                        port,
                        username,
                        term: Some("xterm-256color".into()),
                        password: None,
                    };
                    self.open_telnet_console(spec, title);
                    opened += 1;
                }
            }
        }
        if opened >= 2 {
            match snap.layout.as_str() {
                "grid" => {
                    self.split = false;
                    self.grid = true;
                }
                "split_h" => {
                    self.grid = false;
                    self.split = true;
                    self.split_dir = SplitDirection::Horizontal;
                    self.split_ratio = snap.split_ratio.clamp(0.15, 0.85);
                }
                "split_v" => {
                    self.grid = false;
                    self.split = true;
                    self.split_dir = SplitDirection::Vertical;
                    self.split_ratio = snap.split_ratio.clamp(0.15, 0.85);
                }
                _ => {}
            }
        }
        if snap.active_index < self.sessions.len() {
            self.active = snap.active_index;
        }
        self.toast = Some((
            format!("Restored {opened} session(s) from previous snapshot"),
            Instant::now(),
        ));
    }

    fn save_editor(&mut self, ed: &EditorState) -> bool {
        let original = match ed
            .id
            .as_deref()
            .map(|id| self.db.get_session(id))
            .transpose()
        {
            Ok(original) => original,
            Err(error) => {
                self.flash = format!("Could not load device: {error}");
                return false;
            }
        };
        let mut ov = original
            .as_ref()
            .and_then(|s| s.settings_override.as_ref())
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let had_backspace = ov.contains_key("backspace");
        for key in ["pager", "backspace", "loginScript", "legacyCrypto"] {
            ov.remove(key);
        }
        if ed.pager != "none" {
            ov.insert("pager".into(), serde_json::json!(ed.pager));
        }
        if ed.backspace == "bs" || had_backspace {
            ov.insert("backspace".into(), serde_json::json!(ed.backspace));
        }
        if !ed.login_script.trim().is_empty() {
            ov.insert("loginScript".into(), serde_json::json!(ed.login_script));
        }
        if ed.protocol == "ssh" && ed.legacy_crypto {
            ov.insert("legacyCrypto".into(), serde_json::json!(true));
        }
        let settings_override = if ov.is_empty() {
            None
        } else {
            Some(serde_json::Value::Object(ov))
        };
        let mut credential_ref = ed.credential.clone();
        if ed.protocol != "serial" && !ed.password.is_empty() {
            let name = opsterm_core::credential::device_credential_name(
                &self.db,
                &ed.name,
                &ed.host,
                Some(&credential_ref),
            );
            let username = {
                let user = ed.username.trim();
                if user.is_empty() {
                    None
                } else {
                    Some(user)
                }
            };
            if let Err(error) = opsterm_core::credential::store_device_password(
                &self.db,
                &name,
                username,
                &ed.password,
            ) {
                self.flash = format!("Could not save device password: {error}");
                return false;
            }
            credential_ref = name;
        }
        let input = SavedSessionInput {
            id: ed.id.clone(),
            folder_id: ed.folder_id.clone(),
            name: ed.name.clone(),
            host: ed.host.clone(),
            port: ed.port,
            protocol: ed.protocol.clone(),
            username: if ed.username.is_empty() {
                None
            } else {
                Some(ed.username.clone())
            },
            ssh_alias: original.as_ref().and_then(|s| s.ssh_alias.clone()),
            identity_file: if ed.identity_file.trim().is_empty() {
                None
            } else {
                Some(ed.identity_file.trim().to_string())
            },
            proxy_jump: if ed.proxy_jump.trim().is_empty() {
                None
            } else {
                Some(ed.proxy_jump.trim().to_string())
            },
            tags: ed
                .tags
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect(),
            description: original.as_ref().and_then(|s| s.description.clone()),
            notes: if ed.notes.trim().is_empty() {
                None
            } else {
                Some(ed.notes.clone())
            },
            settings_override,
            credential_ref: if credential_ref.is_empty() {
                None
            } else {
                Some(credential_ref)
            },
            is_favorite: ed.is_favorite,
            sort_order: original.as_ref().map(|s| s.sort_order),
        };
        match self.db.upsert_session(&input) {
            Ok(saved) => {
                self.flash = format!("Saved {}", saved.name);
                self.refresh_devices();
                true
            }
            Err(error) => {
                self.flash = format!("Could not save device: {error}");
                false
            }
        }
    }

    fn import_csv(&mut self) {
        let mut n = 0;
        for line in self.import_text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split(',').map(str::trim).collect();
            if parts.len() < 2 {
                continue;
            }
            let input = SavedSessionInput {
                id: None,
                folder_id: None,
                name: parts[0].to_string(),
                host: parts[1].to_string(),
                port: parts.get(2).and_then(|p| p.parse().ok()).unwrap_or(22u16),
                protocol: parts
                    .get(3)
                    .filter(|p| !p.is_empty())
                    .unwrap_or(&"ssh")
                    .to_string(),
                username: parts
                    .get(4)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                ssh_alias: None,
                identity_file: None,
                proxy_jump: None,
                tags: vec![],
                description: None,
                notes: None,
                settings_override: None,
                credential_ref: parts
                    .get(5)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                is_favorite: false,
                sort_order: None,
            };
            if self.db.upsert_session(&input).is_ok() {
                n += 1;
            }
        }
        self.refresh_devices();
        self.import_msg = format!("Imported {n} device(s) from CSV");
    }
}

fn ping_command(host: &str, count: u32) -> std::process::Command {
    let mut command = std::process::Command::new("ping");
    #[cfg(target_os = "windows")]
    command.args(["-n", &count.to_string(), "-w", "2000", host]);
    #[cfg(target_os = "macos")]
    command.args(["-c", &count.to_string(), "-W", "2000", host]);
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    command.args(["-c", &count.to_string(), "-W", "2", host]);
    command
}

fn runtime_rss_mib() -> usize {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("VmRSS:"))
                    .and_then(|value| value.split_whitespace().next())
                    .and_then(|value| value.parse::<usize>().ok())
            })
            .unwrap_or(0)
            / 1024
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

fn primary_key_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    }
}

fn install_fonts(ctx: &egui::Context, terminal_path: Option<&std::path::Path>) {
    let mut defs = egui::FontDefinitions::empty();
    let mut sans = Vec::new();
    for dir in opsterm_core::platform::font_dirs() {
        sans.push(dir.join("Inter-Regular.ttf"));
    }
    for path in [
        "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
        "/Library/Fonts/Arial.ttf",
    ] {
        sans.push(std::path::PathBuf::from(path));
    }
    let mono: Vec<_> = terminal_path
        .map(std::path::Path::to_path_buf)
        .into_iter()
        .collect();
    for (key, family, paths) in [
        ("ot-sans", egui::FontFamily::Proportional, sans),
        ("ot-mono", egui::FontFamily::Monospace, mono),
    ] {
        if let Some(bytes) = paths.iter().find_map(|path| std::fs::read(path).ok()) {
            defs.font_data.insert(
                key.to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            defs.families
                .entry(family)
                .or_default()
                .insert(0, key.to_owned());
        }
    }
    append_default_fonts(&mut defs);
    ctx.set_fonts(defs);
}

fn append_default_fonts(defs: &mut egui::FontDefinitions) {
    let defaults = egui::FontDefinitions::default();
    for (family, names) in defaults.families {
        let entry = defs.families.entry(family).or_default();
        for name in names {
            if !entry.contains(&name) {
                entry.push(name.clone());
            }
            if let Some(data) = defaults.font_data.get(&name) {
                defs.font_data.entry(name).or_insert_with(|| data.clone());
            }
        }
    }
}

fn line_highlights(text: &str, rules: &[(String, [u8; 3], bool)]) -> Vec<(usize, usize, Color32)> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    for (kw, rgb, enabled) in rules {
        if !*enabled || kw.is_empty() {
            continue;
        }
        let color = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
        let kwl = kw.to_lowercase();
        let mut from = 0;
        while let Some(pos) = lower[from..].find(&kwl) {
            let start = from + pos;
            let end = start + kwl.len() - 1;
            out.push((start, end, color));
            from = start + kwl.len();
        }
    }
    out
}

fn pager_command(ov: &Option<serde_json::Value>) -> Option<String> {
    let o = ov.as_ref()?;
    match o.get("pager")?.as_str()? {
        "huawei" => Some("screen-length 0 temporary".into()),
        "cisco" | "ocnos" | "arista" => Some("terminal length 0".into()),
        "juniper" => Some("set cli screen-length 0".into()),
        "mikrotik" => Some("/terminal print".into()),
        "custom" => o
            .get("pagerCommand")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        _ => None,
    }
}

fn clipboard_text() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    clipboard.get_text().ok()
}

/// Convert clipboard text into terminal paste bytes, respecting bracketed
/// paste so shells can distinguish a paste from typed input.
fn paste_bytes(mode: &TermMode, text: String) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(text.replace("\r\n", "\n").as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        command_input::normalize(&text).into_bytes()
    }
}

/// Encode an xterm mouse report (SGR 1006 or legacy X10 encoding).
fn mouse_sequence(
    button: u8,
    column: usize,
    row: i32,
    release: bool,
    sgr: bool,
    ctx: &egui::Context,
) -> Vec<u8> {
    let modifiers = ctx.input(|i| i.modifiers);
    let mut code = button
        + u8::from(modifiers.shift) * 4
        + u8::from(modifiers.alt) * 8
        + u8::from(modifiers.ctrl || modifiers.command) * 16;
    let x = column + 1;
    let y = (row + 1).max(1) as usize;
    if sgr {
        if release {
            format!("\x1b[<{code};{x};{y}m").into_bytes()
        } else {
            format!("\x1b[<{code};{x};{y}M").into_bytes()
        }
    } else {
        if release {
            code = 3;
        }
        let mut out = vec![0x1b, b'[', b'M'];
        out.push(32 + code);
        out.push((32 + x).min(255) as u8);
        out.push((32 + y).min(255) as u8);
        out
    }
}

/// Map an OSC 10/11/4 color index to the actual palette in use.
fn terminal_query_color(colors: &appearance::Colors, index: usize) -> Rgb {
    let color = match index {
        0..=255 => colors.resolve(AnsiColor::Indexed(index as u8), false),
        256 => colors.resolve(AnsiColor::Named(NamedColor::Foreground), false),
        257 => colors.resolve(AnsiColor::Named(NamedColor::Background), true),
        258 => colors.resolve(AnsiColor::Named(NamedColor::Cursor), false),
        _ => colors.foreground,
    };
    Rgb {
        r: color.r(),
        g: color.g(),
        b: color.b(),
    }
}

/// xterm modifier parameter: 1 + Shift(1) + Alt(2) + Ctrl(4).
fn modifier_code(mods: egui::Modifiers) -> u8 {
    let mut code = 1;
    if mods.shift {
        code += 1;
    }
    if mods.alt {
        code += 2;
    }
    if mods.ctrl || mods.command {
        code += 4;
    }
    code
}

/// Cursor/Home/End style final-byte sequences. DECCKM (`?1h`, used by ncurses
/// applications such as ncdu, htop and `less`) switches the no-modifier form
/// from CSI to SS3. Sending CSI while the application expects SS3 is why arrow
/// keys appeared to do nothing or jump unpredictably.
fn cursor_key(final_byte: char, application: bool, mods: egui::Modifiers) -> Vec<u8> {
    let code = modifier_code(mods);
    if code == 1 {
        let introducer = if application { b'O' } else { b'[' };
        vec![0x1b, introducer, final_byte as u8]
    } else {
        format!("\x1b[1;{code}{final_byte}").into_bytes()
    }
}

fn tilde_key(number: u16, mods: egui::Modifiers) -> Vec<u8> {
    let code = modifier_code(mods);
    if code == 1 {
        format!("\x1b[{number}~").into_bytes()
    } else {
        format!("\x1b[{number};{code}~").into_bytes()
    }
}

fn function_key(number: u8, mods: egui::Modifiers) -> Option<Vec<u8>> {
    let code = modifier_code(mods);
    match number {
        1..=4 => {
            let final_byte = (b'P' + (number - 1)) as char;
            Some(if code == 1 {
                vec![0x1b, b'O', final_byte as u8]
            } else {
                format!("\x1b[1;{code}{final_byte}").into_bytes()
            })
        }
        5..=24 => {
            let number = match number {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                13 => 25,
                14 => 26,
                15 => 28,
                16 => 29,
                17 => 31,
                18 => 32,
                19 => 33,
                20 => 34,
                21 => 42,
                22 => 43,
                23 => 44,
                _ => 45,
            };
            Some(tilde_key(number, mods))
        }
        _ => None,
    }
}

fn ctrl_letter(key: egui::Key) -> Option<u8> {
    use egui::Key::*;
    Some(match key {
        A => 0x01,
        B => 0x02,
        C => 0x03,
        D => 0x04,
        E => 0x05,
        F => 0x06,
        G => 0x07,
        H => 0x08,
        I => 0x09,
        J => 0x0a,
        K => 0x0b,
        L => 0x0c,
        M => 0x0d,
        N => 0x0e,
        O => 0x0f,
        P => 0x10,
        Q => 0x11,
        R => 0x12,
        S => 0x13,
        T => 0x14,
        U => 0x15,
        V => 0x16,
        W => 0x17,
        X => 0x18,
        Y => 0x19,
        Z => 0x1a,
        _ => return None,
    })
}

fn key_to_bytes(key: egui::Key, mods: egui::Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    use egui::Key::*;
    // On macOS the Command key belongs to the application (copy/paste/zoom),
    // while Control is the terminal control modifier. Elsewhere they are the
    // same key, so only `ctrl` produces control bytes.
    let ctrl = mods.ctrl;
    let app_cursor = mode.contains(TermMode::APP_CURSOR);

    #[cfg(target_os = "macos")]
    if mods.command && !mods.ctrl {
        match key {
            ArrowLeft => return Some(vec![0x01]),
            ArrowRight => return Some(vec![0x05]),
            _ => {}
        }
    }

    if ctrl {
        if let Some(byte) = ctrl_letter(key) {
            let mut out = Vec::with_capacity(2);
            if mods.alt {
                out.push(0x1b);
            }
            out.push(byte);
            return Some(out);
        }
    }

    // Tabby/xterm 5 compatibility: desktop shells bind Alt+Left/Right only in
    // the Ctrl+Arrow word-jump form, so keep those sequences on Linux.
    #[cfg(target_os = "linux")]
    if mods.alt && !ctrl && !mods.shift {
        match key {
            ArrowLeft => return Some(b"\x1b[1;5D".to_vec()),
            ArrowRight => return Some(b"\x1b[1;5C".to_vec()),
            _ => {}
        }
    }

    Some(match key {
        Enter => {
            if mods.alt {
                b"\x1b\r".to_vec()
            } else {
                vec![b'\r']
            }
        }
        Backspace => vec![0x7f],
        Tab => {
            if mods.shift {
                b"\x1b[Z".to_vec()
            } else if mods.alt {
                b"\x1b\t".to_vec()
            } else {
                vec![b'\t']
            }
        }
        Escape => vec![0x1b],
        Space if ctrl => vec![0x00],
        ArrowUp => cursor_key('A', app_cursor, mods),
        ArrowDown => cursor_key('B', app_cursor, mods),
        ArrowRight => cursor_key('C', app_cursor, mods),
        ArrowLeft => cursor_key('D', app_cursor, mods),
        Home => cursor_key('H', app_cursor, mods),
        End => cursor_key('F', app_cursor, mods),
        Insert => tilde_key(2, mods),
        Delete => tilde_key(3, mods),
        PageUp => tilde_key(5, mods),
        PageDown => tilde_key(6, mods),
        F1 => function_key(1, mods)?,
        F2 => function_key(2, mods)?,
        F3 => function_key(3, mods)?,
        F4 => function_key(4, mods)?,
        F5 => function_key(5, mods)?,
        F6 => function_key(6, mods)?,
        F7 => function_key(7, mods)?,
        F8 => function_key(8, mods)?,
        F9 => function_key(9, mods)?,
        F10 => function_key(10, mods)?,
        F11 => function_key(11, mods)?,
        F12 => function_key(12, mods)?,
        F13 => function_key(13, mods)?,
        F14 => function_key(14, mods)?,
        F15 => function_key(15, mods)?,
        F16 => function_key(16, mods)?,
        F17 => function_key(17, mods)?,
        F18 => function_key(18, mods)?,
        F19 => function_key(19, mods)?,
        F20 => function_key(20, mods)?,
        F21 => function_key(21, mods)?,
        F22 => function_key(22, mods)?,
        F23 => function_key(23, mods)?,
        F24 => function_key(24, mods)?,
        Backslash if ctrl => vec![0x1c],
        CloseBracket if ctrl => vec![0x1d],
        Slash if ctrl => vec![0x1f],
        // Ctrl+^, Ctrl+@ and Ctrl+_ share physical keys with 6, 2 and - on
        // many layouts.
        Num6 if ctrl => vec![0x1e],
        Num2 if ctrl && mods.shift => vec![0x00],
        Minus if ctrl => vec![0x1f],
        _ => return None,
    })
}

/// macOS terminals treat Option as Meta: send ESC followed by the base key
/// instead of the composed character produced by the layout (Option+U = "¨").
fn meta_key_bytes(key: egui::Key, mods: egui::Modifiers) -> Option<Vec<u8>> {
    use egui::Key::*;
    let base = match key {
        A => 'a',
        B => 'b',
        C => 'c',
        D => 'd',
        E => 'e',
        F => 'f',
        G => 'g',
        H => 'h',
        I => 'i',
        J => 'j',
        K => 'k',
        L => 'l',
        M => 'm',
        N => 'n',
        O => 'o',
        P => 'p',
        Q => 'q',
        R => 'r',
        S => 's',
        T => 't',
        U => 'u',
        V => 'v',
        W => 'w',
        X => 'x',
        Y => 'y',
        Z => 'z',
        Num0 => '0',
        Num1 => '1',
        Num2 => '2',
        Num3 => '3',
        Num4 => '4',
        Num5 => '5',
        Num6 => '6',
        Num7 => '7',
        Num8 => '8',
        Num9 => '9',
        Space => ' ',
        Minus => '-',
        Equals => '=',
        Slash => '/',
        Backslash => '\\',
        OpenBracket => '[',
        CloseBracket => ']',
        Semicolon => ';',
        Quote => '\'',
        Comma => ',',
        Period => '.',
        Backtick => '`',
        _ => return None,
    };
    let base = if mods.shift {
        base.to_ascii_uppercase()
    } else {
        base
    };
    Some(vec![0x1b, base as u8])
}

fn meta_shortcut_bytes(key: egui::Key, mods: egui::Modifiers) -> Option<Vec<u8>> {
    if !cfg!(target_os = "macos") || !mods.alt || mods.ctrl || mods.command {
        return None;
    }
    meta_key_bytes(key, mods)
}

fn modifiers_after(
    events: &[egui::Event],
    index: usize,
    fallback: egui::Modifiers,
) -> egui::Modifiers {
    events[index + 1..]
        .iter()
        .find_map(|event| match event {
            egui::Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or(fallback)
}

#[cfg(target_os = "linux")]
fn trim_heap() {
    extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(target_os = "linux"))]
fn trim_heap() {}

impl App {
    fn show(&mut self, ui: &mut egui::Ui) {
        self.mark_ui_stage(responsiveness::Stage::Frame);
        if !self.fonts_ready {
            self.install_selected_fonts(ui.ctx());
        }
        if self.styled_theme != Some(self.theme_idx) || self.styled_density != Some(density()) {
            apply_style(ui.ctx());
            self.styled_theme = Some(self.theme_idx);
            self.styled_density = Some(density());
        }
        let ctx = ui.ctx().clone();
        self.context = Some(ctx.clone());
        if self.remote_consoles.is_some() {
            self.remote_wake.bind(&ctx);
        }
        self.drain_remote_consoles();
        self.close_confirmation.restore_previous_focus(&ctx);
        self.protect_window_close(&ctx);
        if self.close_confirmation.active() {
            self.close_blocked_frame = Some(ctx.cumulative_frame_nr());
        }
        self.close_input_blocked = self.close_confirmation.active()
            || self.close_blocked_frame == Some(ctx.cumulative_frame_nr());
        let close_drawn_early = self.close_input_blocked;
        if close_drawn_early {
            self.confirm_close(&ctx);
            close_confirmation::discard_background_keyboard(&ctx);
        }
        if (self.scroll_speed - self.applied_scroll_speed).abs() > 0.1 {
            ctx.options_mut(|options| {
                options.input_options.line_scroll_speed = self.scroll_speed * 2.0;
            });
            self.applied_scroll_speed = self.scroll_speed;
        }
        self.updater.maybe_auto_check();
        if self.updater.poll() {
            ctx.request_repaint();
        }
        if self.updater.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(at) = self.heap_trim_at {
            if Instant::now() >= at {
                self.heap_trim_at = None;
                trim_heap();
            }
        }
        if self.runtime_rss_mib == 0 || self.last_memory_check.elapsed() >= Duration::from_secs(1) {
            self.runtime_rss_mib = runtime_rss_mib();
            self.last_memory_check = Instant::now();
            self.check_vault_expiry();
        }
        if self
            .sessions
            .iter()
            .any(|s| s.bell.swap(false, Ordering::Relaxed))
        {
            self.last_bell = Some(Instant::now());
        }
        for s in &self.sessions {
            s.wake.bind(&ctx);
            if let Some(status) = &s.io_status {
                status.bind(&ctx);
            }
        }
        for p in &self.pending_connections {
            p.task.bind(&ctx);
        }
        if let Some(p) = &self.sftp_pending {
            p.task.bind(&ctx);
        }

        if !self.close_input_blocked
            && !self.close_confirmation.active()
            && self.connect_palette.is_none()
            && self.command_palette.is_none()
            && self.template_prompt.is_none()
            && self.risk_confirm.is_none()
            && self.paste_confirm.is_none()
        {
            let primary_shift = egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT);
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::S)) {
                self.sync_input = !self.sync_input;
                self.flash = if self.sync_input {
                    "Live Sync Input ENABLED — keystrokes mirror to selected sessions".into()
                } else {
                    "Live Sync Input disabled".into()
                };
            }
            if ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::K)
            }) {
                self.open_command_palette();
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::T)) {
                self.new_local();
            }
            if ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::T)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::T)
            }) {
                self.open_connect_palette();
            }
            if ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::F)
            }) {
                self.toggle_find_bar();
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::P)) {
                self.composer_open = !self.composer_open;
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::B)) {
                self.show_sidebar = !self.show_sidebar;
                self.save_ui_settings();
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::W)) {
                self.request_close_tab(self.active);
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::E)) {
                self.show_sessions = true;
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::O)) {
                self.open_hint_mode();
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::N)) {
                self.noc_triage.open = !self.noc_triage.open;
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::M)) {
                self.show_timestamps = !self.show_timestamps;
                self.save_ui_settings();
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::Y)) {
                self.copy_last_command_from_active(&ctx);
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::D)) {
                self.capture_snapshot_from_active(true);
                self.diff_window.open = true;
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::ArrowUp)) {
                self.jump_prompt_on_active(false);
            }
            if ctx.input_mut(|i| i.consume_key(primary_shift, egui::Key::ArrowDown)) {
                self.jump_prompt_on_active(true);
            }
            if ctx.input_mut(|i| {
                let mut shifted = egui::Modifiers::COMMAND;
                shifted.shift = true;
                i.consume_key(shifted, egui::Key::Tab)
            }) {
                self.cycle_tab(false);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Tab)) {
                self.cycle_tab(true);
            }
            for (offset, key) in [
                egui::Key::Num1,
                egui::Key::Num2,
                egui::Key::Num3,
                egui::Key::Num4,
                egui::Key::Num5,
                egui::Key::Num6,
                egui::Key::Num7,
                egui::Key::Num8,
                egui::Key::Num9,
            ]
            .iter()
            .enumerate()
            {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, *key)) {
                    self.activate_tab_number(offset);
                }
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
                self.show_settings = true;
            }
        }
        let mut zoom_changed = false;
        ctx.input(|i| {
            if i.modifiers.command {
                if i.key_pressed(egui::Key::Equals) || i.key_pressed(egui::Key::Plus) {
                    self.font_size = (self.font_size + 1.0).min(30.0);
                    zoom_changed = true;
                } else if i.key_pressed(egui::Key::Minus) {
                    self.font_size = (self.font_size - 1.0).max(10.0);
                    zoom_changed = true;
                } else if i.key_pressed(egui::Key::Num0) {
                    self.font_size = DEFAULT_TERM_FONT;
                    zoom_changed = true;
                }
            }
        });
        if zoom_changed {
            self.save_ui_settings();
        }
        self.mark_ui_stage(responsiveness::Stage::SessionOutput);
        self.poll_connections();
        self.pump_sessions();
        self.handle_session_events(&ctx);
        ctx.request_repaint_after(Duration::from_secs(1));
        self.tick_auto_reconnect(&ctx);
        self.tick_paced_paste(&ctx);
        self.sync_crash_recovery_snapshot();
        self.tick_runner();
        if !self.runners.is_empty()
            || self.dns_rx.is_some()
            || self.trace_rx.is_some()
            || self.ping_rx.is_some()
            || self.tcp_rx.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if let Some(rx) = self.tcp_rx.take() {
            match rx.try_recv() {
                Ok(text) => self.tcp_out = text,
                Err(_) => self.tcp_rx = Some(rx),
            }
        }
        if let Some(rx) = self.dns_rx.take() {
            match rx.try_recv() {
                Ok(text) => self.dns_out = text,
                Err(_) => self.dns_rx = Some(rx),
            }
        }
        if let Some(rx) = self.trace_rx.take() {
            match rx.try_recv() {
                Ok(text) => self.trace_out = text,
                Err(_) => self.trace_rx = Some(rx),
            }
        }
        if let Some(rx) = self.ping_rx.take() {
            match rx.try_recv() {
                Ok(text) => self.ping_out = text,
                Err(_) => self.ping_rx = Some(rx),
            }
        }
        self.poll_sftp();
        if self.hint_mode.is_some() {
            self.poll_hint_mode_input(&ctx);
        }
        if let Some(uploaded_dev_id) = self.sftp_transfers.poll(&ctx) {
            let current_dev_id = self
                .ssh_devices()
                .get(self.sftp_session)
                .map(|d| d.id.clone());
            if self.show_sftp
                && self.sftp_pending.is_none()
                && current_dev_id.as_deref() == Some(uploaded_dev_id.as_str())
            {
                self.sftp_browse();
            }
        }

        let dm = metrics();
        // Compact standardized menu bar.
        egui::Panel::top("menubar")
            .exact_size(dm.menubar_h)
            .frame(
                egui::Frame::NONE
                    .fill(panel())
                    .inner_margin(Margin::symmetric(10, 4))
                    .stroke(Stroke::new(1.0, border())),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let bar_width = ui.available_width();
                    if bar_width >= 500.0 {
                        ui.label(
                            egui::RichText::new("OpsTerm")
                                .size(14.5)
                                .strong()
                                .color(text_c()),
                        );
                        ui.add_space(4.0);
                    }
                    ui.separator();
                    ui.menu_button("File", |ui| {
                        if ui.button("Refresh devices").clicked() {
                            self.refresh_folders();
                            self.refresh_devices();
                            self.refresh_recent();
                            ui.close();
                        }
                        if ui.button("New Device…").clicked() {
                            self.editor = Some(EditorState::new());
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Import devices (CSV)…").clicked() {
                            self.import_open = true;
                            ui.close();
                        }
                        if ui.button("Import from ~/.ssh/config…").clicked() {
                            self.ssh_config_import.loaded = false;
                            self.ssh_config_import.open = true;
                            ui.close();
                        }
                        if ui.button("Sync from NetBox…").clicked() {
                            self.refresh_netbox_token_status();
                            self.netbox_sync.open = true;
                            ui.close();
                        }
                        if ui.button("Export devices (CSV)").clicked() {
                            self.export_devices_csv();
                            ui.close();
                        }
                        if ui.button("Export encrypted backup…").clicked() {
                            self.export_open = true;
                            self.export_error = None;
                            self.export_msg = None;
                            self.export_password.clear();
                            self.export_confirm.clear();
                            ui.close();
                        }
                        if ui.button("Restore encrypted backup…").clicked() {
                            self.restore_backup.open = true;
                            self.restore_backup.error = None;
                            self.restore_backup.msg = None;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Workspaces…").clicked() {
                            self.show_ws = true;
                            self.workspaces = self.db.list_workspaces().unwrap_or_default();
                            ui.close();
                        }
                        if ui.button("Settings…").clicked() {
                            self.show_settings = true;
                            ui.close();
                        }
                    });
                    ui.menu_button("View", |ui| {
                        if ui
                            .checkbox(
                                &mut self.show_sidebar,
                                format!("Devices sidebar ({}+Shift+B)", primary_key_label()),
                            )
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        let mut split_v = self.split && self.split_dir == SplitDirection::Vertical;
                        if ui
                            .checkbox(&mut split_v, "Split vertical (left / right)")
                            .changed()
                        {
                            self.grid = false;
                            self.split = split_v;
                            self.split_dir = SplitDirection::Vertical;
                        }
                        let mut split_h =
                            self.split && self.split_dir == SplitDirection::Horizontal;
                        if ui
                            .checkbox(&mut split_h, "Split horizontal (top / bottom)")
                            .changed()
                        {
                            self.grid = false;
                            self.split = split_h;
                            self.split_dir = SplitDirection::Horizontal;
                        }
                        if ui.checkbox(&mut self.grid, "Grid monitor (2×2)").changed() && self.grid
                        {
                            self.split = false;
                        }
                        ui.checkbox(
                            &mut self.composer_open,
                            format!("Command composer ({}+Shift+P)", primary_key_label()),
                        );
                        ui.checkbox(&mut self.show_scratch, "Scratchpad");
                        if ui
                            .checkbox(&mut self.highlight, "Keyword highlight")
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        if ui
                            .checkbox(&mut self.smart_cli_highlight, "Smart Network CLI coloring")
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        if ui
                            .checkbox(
                                &mut self.show_timestamps,
                                format!(
                                    "Timestamp gutter HH:MM:SS ({}+Shift+M)",
                                    primary_key_label()
                                ),
                            )
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        if ui
                            .checkbox(&mut self.live_alerts_enabled, "Live alert triggers")
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        if ui
                            .checkbox(&mut self.auto_reconnect, "Auto-reconnect (smart backoff)")
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        if ui
                            .checkbox(&mut self.show_button_bar, "Quick Macro Button Bar")
                            .changed()
                        {
                            self.save_ui_settings();
                        }
                        if ui
                            .checkbox(
                                &mut self.search_open,
                                format!("Find bar ({}+F)", primary_key_label()),
                            )
                            .changed()
                            && self.search_open
                        {
                            self.search_focus = true;
                        }
                        ui.separator();
                        if ui.button("Highlight & alert rules…").clicked() {
                            self.show_hl = true;
                            ui.close();
                        }
                        ui.menu_button("UI density", |ui| {
                            for d in [UiDensity::Compact, UiDensity::Standard] {
                                if ui
                                    .selectable_label(self.ui_settings.density == d, d.label())
                                    .clicked()
                                {
                                    self.ui_settings.density = d;
                                    set_density(d);
                                    self.save_ui_settings();
                                    ui.close();
                                }
                            }
                        });
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label("Font");
                            if ui.compact("−").clicked() {
                                self.font_size = (self.font_size - 1.0).max(10.0);
                                self.save_ui_settings();
                            }
                            ui.label(format!("{:.0}", self.font_size));
                            if ui.compact("+").clicked() {
                                self.font_size = (self.font_size + 1.0).min(30.0);
                                self.save_ui_settings();
                            }
                        });
                        ui.menu_button("Theme", |ui| {
                            for (index, name) in THEME_NAMES.iter().enumerate() {
                                if ui
                                    .selectable_label(self.theme_idx == index, *name)
                                    .clicked()
                                {
                                    self.theme_idx = index;
                                    set_theme(theme_for(index));
                                    self.save_ui_settings();
                                    ui.close();
                                }
                            }
                        });
                    });
                    ui.menu_button("Session", |ui| {
                        if ui.button("Connect… (Ctrl+T)").clicked() {
                            self.open_connect_palette();
                            ui.close();
                        }
                        if ui.button("New local shell").clicked() {
                            self.new_local();
                            ui.close();
                        }
                        if ui.button("Reconnect").clicked() {
                            self.reconnect_active();
                            ui.close();
                        }
                        if ui.button("Reconnect all offline").clicked() {
                            self.reconnect_all_offline();
                            ui.close();
                        }
                        if ui
                            .checkbox(
                                &mut self.sync_input,
                                format!("Live Sync Input ({}+Shift+S)", primary_key_label()),
                            )
                            .changed()
                        {
                            ui.close();
                        }
                        let log_on = self
                            .sessions
                            .get(self.active)
                            .map(|s| s.log_path.is_some())
                            .unwrap_or(false);
                        if ui
                            .button(if log_on {
                                "Stop logging"
                            } else {
                                "Start logging"
                            })
                            .clicked()
                        {
                            self.toggle_active_log();
                            ui.close();
                        }
                        if ui.button("Export output…").clicked() {
                            self.export_output();
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .button(format!(
                                "Copy last command output ({}+Shift+Y)",
                                primary_key_label()
                            ))
                            .clicked()
                        {
                            self.copy_last_command_from_active(&ctx);
                            ui.close();
                        }
                        if ui
                            .button(format!(
                                "Snapshot for Pre/Post Diff ({}+Shift+D)",
                                primary_key_label()
                            ))
                            .clicked()
                        {
                            self.capture_snapshot_from_active(true);
                            self.diff_window.open = true;
                            ui.close();
                        }
                        if ui
                            .button(format!(
                                "Jump to previous prompt ({}+Shift+Up)",
                                primary_key_label()
                            ))
                            .clicked()
                        {
                            self.jump_prompt_on_active(false);
                            ui.close();
                        }
                        if ui
                            .button(format!(
                                "Jump to next prompt ({}+Shift+Down)",
                                primary_key_label()
                            ))
                            .clicked()
                        {
                            self.jump_prompt_on_active(true);
                            ui.close();
                        }
                        if ui
                            .button(format!(
                                "Keyboard hint picker ({}+Shift+O)",
                                primary_key_label()
                            ))
                            .clicked()
                        {
                            self.open_hint_mode();
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Manage sessions…").clicked() {
                            self.show_sessions = true;
                            ui.close();
                        }
                    });
                    ui.menu_button("Tools", |ui| {
                        if ui.button("Command Palette… (Ctrl+K)").clicked() {
                            self.open_command_palette();
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Pre/Post Maintenance Snapshot Diff…").clicked() {
                            self.diff_window.open = true;
                            ui.close();
                        }
                        if ui
                            .button("SP Triage Pack (Multi-Vendor & E2E)… (Ctrl+Shift+N)")
                            .clicked()
                        {
                            self.noc_triage.open = true;
                            ui.close();
                        }
                        if ui.button("Parallel Multi-Router Batch Audit…").clicked() {
                            self.batch_audit.open = true;
                            ui.close();
                        }
                        if ui
                            .button("Network Toolbox (IPv4/IPv6/ISO/TCP/Ping)…")
                            .clicked()
                        {
                            self.show_toolbox = true;
                            ui.close();
                        }
                        if ui.button("SFTP browser…").clicked() {
                            self.show_sftp = true;
                            ui.close();
                        }
                        if ui.button("SSH tunnels…").clicked() {
                            self.show_tunnels = true;
                            ui.close();
                        }
                        if ui.button("SSH Known-Hosts & Host-Key Trust…").clicked() {
                            self.known_hosts_mgr.reload();
                            self.known_hosts_mgr.open = true;
                            ui.close();
                        }
                        if ui.button("NetBox Dynamic Inventory Sync…").clicked() {
                            self.refresh_netbox_token_status();
                            self.netbox_sync.open = true;
                            ui.close();
                        }
                        if ui.button("Runbooks…").clicked() {
                            self.show_runbooks = true;
                            self.runbooks = self.db.list_runbooks().unwrap_or_default();
                            ui.close();
                        }
                        if ui.button("Command library…").clicked() {
                            self.open_command_library(None);
                            ui.close();
                        }
                        if ui.button("Session logs & Smart Log Analyzer…").clicked() {
                            self.logs_viewer.open = true;
                            self.refresh_logs();
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Credentials vault…").clicked() {
                            self.show_credentials = true;
                            ui.close();
                        }
                        if self.vault.is_some() && ui.button("Lock vault").clicked() {
                            self.lock_vault();
                            ui.close();
                        }
                    });
                    ui.menu_button("Help", |ui| {
                        if ui.button("Check for updates…").clicked() {
                            self.updater.show = true;
                            self.updater.start_check(true);
                            ui.close();
                        }
                        if ui.button("Keyboard shortcuts").clicked() {
                            self.show_help = true;
                            ui.close();
                        }
                    });
                    if bar_width >= 600.0 {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .compact("⌘K")
                                .on_hover_text(format!(
                                    "Command Palette ({}+K)",
                                    primary_key_label()
                                ))
                                .clicked()
                            {
                                self.open_command_palette();
                            }
                            let connect = ui
                                .add_enabled(
                                    !self.quick.trim().is_empty(),
                                    primary_button("Connect"),
                                )
                                .clicked();
                            let width = ui.available_width().clamp(90.0, 280.0);
                            let q = ui.add_sized(
                                [width, dm.compact_btn_h],
                                egui::TextEdit::singleline(&mut self.quick)
                                    .id(egui::Id::new("quick-connect"))
                                    .hint_text("user@host · Quick connect"),
                            );
                            if connect
                                || (q.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                self.connect_quick();
                            }
                        });
                    }
                });
            });

        egui::Panel::top("tabbar")
            .exact_size(dm.tabbar_h)
            .frame(bar_frame())
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let mut remove = None;
                    let mut reorder = None;
                    let mut duplicate_tab = None;
                    let mut close_others = None;
                    let mut close_right = None;
                    let mut set_tab_color: Option<(u64, TabColor)> = None;
                    let mut toggle_tab_bcast: Option<u64> = None;
                    let bar_width = ui.available_width();
                    let compact = bar_width < 540.0;
                    let reserve = if compact { 44.0 } else { 72.0 };
                    let tab_min = if compact { 104.0 } else { 126.0 };
                    let active_tab_id = self.sessions.get(self.active).map(|s| s.id);
                    let scroll_to_active = self.last_scrolled_tab != active_tab_id;
                    self.last_scrolled_tab = active_tab_id;
                    let anim_secs = ui.ctx().input(|i| i.time);
                    egui::ScrollArea::horizontal()
                        .id_salt("session-tabs")
                        .max_width((bar_width - reserve).max(60.0))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let mut rename_request = None;
                                let mut open_sftp_tab: Option<u64> = None;
                                let mut animating = false;
                                for i in 0..self.sessions.len() {
                                    let selected = i == self.active;
                                    let id = self.sessions[i].id;
                                    let title = self.sessions[i].title.clone();
                                    let glyph = self.sessions[i].origin.glyph();
                                    let tab_accent = self.sessions[i].tab_color;
                                    let alert_kw = self.sessions[i].alert_hit.clone();
                                    let has_alert = alert_kw.is_some();
                                    let is_opening = self.sessions[i].opening;
                                    let is_exited = self.sessions[i].exited;
                                    let is_recording = self.sessions[i].log_path.is_some();
                                    let unread = self.sessions[i].unread_activity && !selected;
                                    let in_bcast = self.sessions[i].broadcast_selected;
                                    let visual_state = if has_alert {
                                        TabVisualState::Alert
                                    } else if is_opening {
                                        TabVisualState::Opening
                                    } else if is_exited {
                                        TabVisualState::Exited
                                    } else if is_recording {
                                        TabVisualState::Recording
                                    } else if unread {
                                        TabVisualState::Unread
                                    } else {
                                        TabVisualState::Live
                                    };
                                    if is_opening {
                                        animating = true;
                                    }
                                    let label = format!("{glyph} {}", truncate_label(&title, 22));
                                    let color = if has_alert {
                                        danger()
                                    } else if selected {
                                        text_c()
                                    } else if unread {
                                        accent()
                                    } else {
                                        muted()
                                    };
                                    let font = egui::TextStyle::Button.resolve(ui.style());
                                    let galley = ui.fonts_mut(|fonts| {
                                        fonts.layout_no_wrap(label.clone(), font, color)
                                    });
                                    let text_width = galley.size().x;
                                    // Unified pill width: [17px dot] + text + [23px close button inside pill].
                                    // `tab_min = 126.0` keeps the first tab's `×` centered at x=123..124, y=50.
                                    let pill_width = (17.0 + text_width + 23.0).max(tab_min);
                                    let target = ui
                                        .allocate_exact_size(
                                            Vec2::new(pill_width, dm.tab_h),
                                            egui::Sense::hover(),
                                        )
                                        .0;
                                    let target_x = target.left();
                                    let dt = ui.ctx().input(|input| input.stable_dt).min(0.05);
                                    let current = self.tab_x.entry(id).or_insert(target_x);
                                    let shift = {
                                        let next = animate_tab_x(*current, target_x, dt);
                                        if (next - target_x).abs() < 0.5 {
                                            target_x
                                        } else {
                                            animating = true;
                                            next
                                        }
                                    };
                                    *current = shift;
                                    let dx = shift - target_x;
                                    let pill_rect = target.translate(Vec2::new(dx, 0.0));
                                    let close_rect = Rect::from_min_size(
                                        Pos2::new(
                                            pill_rect.right() - 20.0,
                                            pill_rect.center().y - 9.0,
                                        ),
                                        Vec2::splat(18.0),
                                    );
                                    let body_rect = Rect::from_min_max(
                                        pill_rect.min,
                                        Pos2::new(close_rect.left(), pill_rect.bottom()),
                                    );
                                    let response = ui
                                        .interact(
                                            body_rect,
                                            ui.make_persistent_id(("tab", id)),
                                            egui::Sense::click_and_drag(),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(if let Some(ref kw) = alert_kw {
                                            format!("{title} — ALERT: matched '{kw}'")
                                        } else {
                                            title.clone()
                                        });
                                    let close_response = ui
                                        .interact(
                                            close_rect,
                                            ui.make_persistent_id(("tab-close", id)),
                                            egui::Sense::click(),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                                    if selected && scroll_to_active {
                                        response.scroll_to_me(Some(Align::Center));
                                    }

                                    let pill_hovered =
                                        response.hovered() || close_response.hovered();
                                    let fill = if has_alert && !selected {
                                        tint(danger(), 24)
                                    } else if selected {
                                        card()
                                    } else if pill_hovered {
                                        surface_hover()
                                    } else {
                                        tint(card(), 110)
                                    };
                                    let stroke = if has_alert {
                                        Stroke::new(1.0, danger())
                                    } else if selected {
                                        Stroke::new(1.0, border_strong())
                                    } else {
                                        Stroke::new(0.8, border())
                                    };
                                    ui.painter().rect_filled(pill_rect, 5.0, fill);
                                    ui.painter().rect_stroke(
                                        pill_rect,
                                        5.0,
                                        stroke,
                                        egui::StrokeKind::Inside,
                                    );

                                    let inner_x =
                                        (pill_rect.left() + 3.0)..=(pill_rect.right() - 3.0);
                                    if has_alert {
                                        ui.painter().hline(
                                            inner_x.clone(),
                                            pill_rect.top() + 1.2,
                                            Stroke::new(2.2, danger()),
                                        );
                                    } else if let Some(custom_color) = tab_accent.color() {
                                        ui.painter().hline(
                                            inner_x.clone(),
                                            pill_rect.top() + 1.2,
                                            Stroke::new(2.2, custom_color),
                                        );
                                    }
                                    if selected {
                                        let underline = tab_accent.color().unwrap_or_else(accent);
                                        ui.painter().hline(
                                            inner_x,
                                            pill_rect.bottom() - 1.0,
                                            Stroke::new(2.0, underline),
                                        );
                                    }

                                    paint_tab_status_dot(
                                        ui.painter(),
                                        Pos2::new(pill_rect.left() + 9.0, pill_rect.center().y),
                                        visual_state,
                                        anim_secs,
                                    );
                                    let text_clip = Rect::from_min_max(
                                        Pos2::new(pill_rect.left() + 16.0, pill_rect.top()),
                                        Pos2::new(close_rect.left() - 2.0, pill_rect.bottom()),
                                    );
                                    ui.painter().with_clip_rect(text_clip).galley(
                                        Pos2::new(
                                            pill_rect.left() + 17.0,
                                            pill_rect.center().y - galley.size().y * 0.5,
                                        ),
                                        galley,
                                        color,
                                    );

                                    let close_hovered = close_response.hovered();
                                    if close_hovered {
                                        ui.painter().rect_filled(
                                            close_rect.shrink(1.0),
                                            3.5,
                                            tint(danger(), 48),
                                        );
                                    }
                                    ui.painter().text(
                                        close_rect.center(),
                                        Align2::CENTER_CENTER,
                                        "×",
                                        FontId::proportional(13.0),
                                        if close_hovered {
                                            danger()
                                        } else if selected || pill_hovered {
                                            muted()
                                        } else {
                                            tint(muted(), 155)
                                        },
                                    );

                                    if close_response
                                        .on_hover_text(format!("Close {title}"))
                                        .clicked()
                                    {
                                        remove = Some(id);
                                    } else {
                                        response.dnd_set_drag_payload(id);
                                        if response.clicked() {
                                            self.active = i;
                                            self.sessions[i].unread_activity = false;
                                            self.sessions[i].alert_hit = None;
                                            self.terminal_focus = Some(id);
                                        }
                                        if response.double_clicked() {
                                            rename_request = Some(id);
                                        }
                                        if response.middle_clicked() {
                                            remove = Some(id);
                                        }
                                    }
                                    response.context_menu(|ui| {
                                        if ui.button("Rename tab…").clicked() {
                                            rename_request = Some(id);
                                            ui.close();
                                        }
                                        if ui.button("Duplicate tab").clicked() {
                                            duplicate_tab = Some(id);
                                            ui.close();
                                        }
                                        if glyph == "ssh" && ui.button("Open SFTP here…").clicked()
                                        {
                                            open_sftp_tab = Some(id);
                                            ui.close();
                                        }
                                        let mut b = in_bcast;
                                        if ui
                                            .checkbox(&mut b, "Include in Sync / Broadcast")
                                            .changed()
                                        {
                                            toggle_tab_bcast = Some(id);
                                            ui.close();
                                        }
                                        ui.menu_button("Tab color", |ui| {
                                            for (tc, lbl) in TabColor::ALL {
                                                if ui
                                                    .selectable_label(tab_accent == tc, lbl)
                                                    .clicked()
                                                {
                                                    set_tab_color = Some((id, tc));
                                                    ui.close();
                                                }
                                            }
                                        });
                                        ui.separator();
                                        if ui.button("Close tab").clicked() {
                                            remove = Some(id);
                                            ui.close();
                                        }
                                        if ui.button("Close other tabs").clicked() {
                                            close_others = Some(id);
                                            ui.close();
                                        }
                                        if ui.button("Close tabs to the right").clicked() {
                                            close_right = Some(id);
                                            ui.close();
                                        }
                                    });
                                    if let Some(payload) = response.dnd_release_payload::<u64>() {
                                        if *payload != id {
                                            reorder = Some((*payload, id));
                                        }
                                    }
                                }
                                if animating {
                                    ui.ctx().request_repaint();
                                }
                                if let Some(id) = open_sftp_tab {
                                    if let Some(pos) = self.sessions.iter().position(|s| s.id == id)
                                    {
                                        self.open_sftp_for_tab(pos);
                                    }
                                }
                                if let Some(id) = rename_request {
                                    let title = self
                                        .sessions
                                        .iter()
                                        .find(|session| session.id == id)
                                        .map(|session| session.title.clone())
                                        .unwrap_or_default();
                                    self.tab_rename = Some(TabRenameState {
                                        id,
                                        value: title,
                                        focus: true,
                                    });
                                }
                                let live: Vec<u64> =
                                    self.sessions.iter().map(|session| session.id).collect();
                                self.tab_x.retain(|id, _| live.contains(id));
                            });
                        });
                    if let Some((from, to)) = reorder {
                        if let (Some(from), Some(to)) = (
                            self.sessions.iter().position(|s| s.id == from),
                            self.sessions.iter().position(|s| s.id == to),
                        ) {
                            self.move_tab(from, to);
                        }
                    }
                    if let Some(id) = remove {
                        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
                            self.request_close_tab(i);
                        }
                    }
                    if let Some(id) = duplicate_tab {
                        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
                            self.duplicate_session(i);
                        }
                    }
                    if let Some(id) = close_others {
                        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
                            self.close_other_tabs(i);
                        }
                    }
                    if let Some((id, tc)) = set_tab_color {
                        if let Some(sess) = self.sessions.iter_mut().find(|s| s.id == id) {
                            sess.tab_color = tc;
                        }
                    }
                    if let Some(id) = toggle_tab_bcast {
                        if let Some(sess) = self.sessions.iter_mut().find(|s| s.id == id) {
                            sess.broadcast_selected = !sess.broadcast_selected;
                        }
                    }
                    if let Some(id) = close_right {
                        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
                            self.close_tabs_to_right(i);
                        }
                    }
                    let new_tab = if compact { "+" } else { "+ New" };
                    ui.menu_button(new_tab, |ui| {
                        if ui.button("Local shell").clicked() {
                            self.new_local();
                            ui.close();
                        }
                        if ui.button("Connect…").clicked() {
                            self.open_connect_palette();
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Duplicate current tab").clicked() {
                            self.duplicate_session(self.active);
                            ui.close();
                        }
                        if ui.button("Manage sessions…").clicked() {
                            self.show_sessions = true;
                            ui.close();
                        }
                    })
                    .response
                    .on_hover_text("New tab · Ctrl+T to connect");
                });
            });

        // Live Keystroke Sync Input banner: one slim, non-selectable strip with
        // the controls laid out first so the summary truncates instead of
        // pushing the buttons off-screen or clipping them vertically.
        if self.sync_input {
            let targets: Vec<String> = self
                .sessions
                .iter()
                .enumerate()
                .filter(|(i, s)| {
                    !s.exited && !s.opening && (s.broadcast_selected || *i == self.active)
                })
                .map(|(_, s)| s.title.clone())
                .collect();
            let summary = match targets.len() {
                0 => "No live session will receive input".to_string(),
                1 => format!("Typing goes to 1 session: {}", targets[0]),
                n => {
                    let mut names = targets
                        .iter()
                        .take(3)
                        .map(|t| truncate_label(t, 18))
                        .collect::<Vec<_>>()
                        .join(", ");
                    if n > 3 {
                        names.push_str(&format!(" +{}", n - 3));
                    }
                    format!("Typing is mirrored to {n} sessions: {names}")
                }
            };
            let mut stop = false;
            let mut pick = false;
            egui::Panel::top("sync_banner")
                .exact_size(24.0)
                .frame(
                    egui::Frame::NONE
                        .fill(tint(warn(), 26))
                        .stroke(Stroke::new(1.0, tint(warn(), 110)))
                        .inner_margin(Margin::symmetric(8, 0)),
                )
                .show(ui, |ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if status_pill(
                            ui,
                            "STOP",
                            true,
                            danger(),
                            &format!("Stop Sync Input ({}+Shift+S)", primary_key_label()),
                        )
                        .clicked()
                        {
                            stop = true;
                        }
                        if status_pill(ui, "TARGETS", false, warn(), "Choose synced sessions")
                            .clicked()
                        {
                            pick = true;
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new("⏺ SYNC")
                                        .font(FontId::monospace(11.0))
                                        .strong()
                                        .color(warn()),
                                )
                                .selectable(false),
                            );
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(summary).small().color(text_c()),
                                )
                                .selectable(false)
                                .truncate(),
                            );
                        });
                    });
                });
            if stop {
                self.sync_input = false;
            }
            if pick {
                self.show_targets = true;
            }
        }

        // Compact single-row Command Library chip bar.
        if self.composer_open && !self.commands.is_empty() && !self.show_button_bar {
            let needle = self.command_bar_filter.trim().to_lowercase();
            let visible: Vec<Command> = self
                .commands
                .iter()
                .filter(|command| {
                    needle.is_empty()
                        || command.name.to_lowercase().contains(&needle)
                        || command.content.to_lowercase().contains(&needle)
                        || command
                            .vendor_profile
                            .as_deref()
                            .unwrap_or_default()
                            .to_lowercase()
                            .contains(&needle)
                        || command
                            .tags
                            .iter()
                            .any(|tag| tag.to_lowercase().contains(&needle))
                })
                .cloned()
                .collect();
            let mut trigger_cmd: Option<Command> = None;
            let mut manage = false;
            egui::Panel::top("buttons")
                .exact_size(dm.commandbar_h)
                .frame(bar_frame())
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.add(
                            egui::TextEdit::singleline(&mut self.command_bar_filter)
                                .hint_text("Filter cmds…")
                                .desired_width(120.0),
                        );
                        if ui
                            .compact("Manage")
                            .on_hover_text("Add, edit, or delete commands")
                            .clicked()
                        {
                            manage = true;
                        }
                        ui.separator();
                        egui::ScrollArea::horizontal()
                            .id_salt("command-buttons")
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.horizontal_centered(|ui| {
                                    if visible.is_empty() {
                                        ui.label(
                                            egui::RichText::new("No matching commands")
                                                .small()
                                                .color(muted()),
                                        );
                                    }
                                    for command in &visible {
                                        let prefix = match command.risk_level.as_str() {
                                            "high" => "! ",
                                            "medium" => "• ",
                                            _ => "",
                                        };
                                        let color = match command.risk_level.as_str() {
                                            "high" => danger(),
                                            "medium" => warn(),
                                            _ => text_c(),
                                        };
                                        let response = ui
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new(format!(
                                                        "{prefix}{}",
                                                        truncate_label(&command.name, 28)
                                                    ))
                                                    .size(11.5)
                                                    .color(color),
                                                )
                                                .corner_radius(4)
                                                .min_size(Vec2::new(0.0, 21.0)),
                                            )
                                            .on_hover_text(format!(
                                                "{} [{} · {}]\n{}",
                                                command.name,
                                                command.execute_mode,
                                                command.risk_level,
                                                command.content
                                            ));
                                        if response.clicked() {
                                            trigger_cmd = Some(command.clone());
                                        }
                                    }
                                });
                            });
                    });
                });
            if manage {
                self.open_command_library(None);
            }
            if let Some(cmd) = trigger_cmd {
                self.trigger_saved_command(&cmd);
            }
        }

        // Compact interactive Status Bar.
        let active_tunnels = self.tunnels.list().iter().filter(|t| t.running).count();
        let active_logging = self
            .sessions
            .get(self.active)
            .is_some_and(|s| s.log_path.is_some());
        egui::Panel::bottom("status")
            .exact_size(dm.statusbar_h)
            .frame(
                egui::Frame::NONE
                    .fill(panel())
                    .inner_margin(Margin::symmetric(8, 2))
                    .stroke(Stroke::new(1.0, border())),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let bar_width = ui.available_width();
                    let compact = bar_width < 880.0;
                    let medium = bar_width < 1080.0;
                    let tiny = bar_width < 540.0;
                    ui.spacing_mut().item_spacing.x = if compact { 4.0 } else { 5.0 };
                    if let Some(session) = self.sessions.get(self.active) {
                        let (state, state_color) = if session.opening {
                            ("Connecting", accent())
                        } else if session.connection_error.is_some() {
                            ("Failed", danger())
                        } else if session.exited {
                            ("Offline", muted())
                        } else {
                            ("Live", ok())
                        };
                        status_dot(ui, state_color, 3.0);
                        ui.label(egui::RichText::new(state).small().color(state_color));
                        let title_width = if tiny {
                            58.0
                        } else if compact {
                            96.0
                        } else {
                            136.0
                        };
                        ui.add_sized(
                            [title_width, 18.0],
                            egui::Label::new(egui::RichText::new(&session.title).small())
                                .truncate(),
                        );
                        if session.connection_error.is_some() && session.output_bytes == 0 {
                            if !tiny {
                                ui.label(
                                    egui::RichText::new(session.origin.target())
                                        .small()
                                        .monospace()
                                        .color(muted()),
                                );
                            }
                        } else if !session.opening {
                            ui.label(
                                egui::RichText::new(format!("{}×{}", session.cols, session.rows))
                                    .small()
                                    .monospace()
                                    .color(muted()),
                            );
                            if !compact {
                                let secs = session.elapsed_secs();
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{:02}:{:02}",
                                        secs / 60,
                                        secs % 60
                                    ))
                                    .small()
                                    .monospace()
                                    .color(muted()),
                                );
                            }
                        }
                    } else {
                        ui.label(egui::RichText::new("Ready").small().color(muted()));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if status_pill(
                            ui,
                            "CMD",
                            self.composer_open,
                            accent(),
                            &format!("Toggle command composer ({}+Shift+P)", primary_key_label()),
                        )
                        .clicked()
                        {
                            self.composer_open = !self.composer_open;
                        }
                        if !compact
                            && status_pill(
                                ui,
                                "MACRO",
                                self.show_button_bar,
                                accent(),
                                "Show/hide Quick Macro Button Bar",
                            )
                            .clicked()
                        {
                            self.show_button_bar = !self.show_button_bar;
                            self.save_ui_settings();
                        }
                        if !tiny
                            && status_pill(
                                ui,
                                "SYNC",
                                self.sync_input,
                                warn(),
                                &format!(
                                    "Mirror live terminal keystrokes to selected sessions ({}+Shift+S)",
                                    primary_key_label()
                                ),
                            )
                            .clicked()
                        {
                            self.sync_input = !self.sync_input;
                        }
                        if !tiny
                            && status_pill(
                                ui,
                                "LOG",
                                active_logging,
                                ok(),
                                "Start / stop logging active session",
                            )
                            .clicked()
                        {
                            self.toggle_active_log();
                        }
                        if !tiny
                            && status_pill(
                                ui,
                                "HL",
                                self.highlight || self.smart_cli_highlight,
                                info(),
                                "Toggle output keyword highlighting",
                            )
                            .clicked()
                        {
                            self.highlight = !self.highlight;
                            self.save_ui_settings();
                        }
                        if !compact
                            && status_pill(
                                ui,
                                "TIME",
                                self.show_timestamps,
                                info(),
                                &format!(
                                    "Toggle HH:MM:SS timestamp gutter ({}+Shift+M)",
                                    primary_key_label()
                                ),
                            )
                            .clicked()
                        {
                            self.show_timestamps = !self.show_timestamps;
                            self.save_ui_settings();
                        }
                        if !compact
                            && status_pill(
                                ui,
                                "DIFF",
                                self.diff_window.open || !self.diff_window.snapshots.is_empty(),
                                accent(),
                                "Open Pre/Post Maintenance Snapshot Diff",
                            )
                            .clicked()
                        {
                            self.diff_window.open = !self.diff_window.open;
                        }
                        if let Some((alert_idx, alert_title, alert_kw)) = self
                            .sessions
                            .iter()
                            .enumerate()
                            .find_map(|(i, s)| {
                                s.alert_hit
                                    .as_ref()
                                    .map(|kw| (i, s.title.clone(), kw.clone()))
                            })
                        {
                            if status_pill(
                                ui,
                                &format!("! {}", truncate_label(&alert_kw, 10)),
                                true,
                                danger(),
                                &format!("Click to focus alerting tab: {alert_title}"),
                            )
                            .clicked()
                            {
                                self.active = alert_idx;
                                self.sessions[alert_idx].alert_hit = None;
                                self.sessions[alert_idx].unread_activity = false;
                            }
                        }
                        if !compact
                            && status_pill(
                                ui,
                                if self.split_dir == SplitDirection::Horizontal {
                                    "SPL-H"
                                } else {
                                    "SPLIT"
                                },
                                self.split,
                                accent(),
                                "Toggle split pane view",
                            )
                            .clicked()
                        {
                            self.grid = false;
                            self.split = !self.split;
                        }
                        if !compact
                            && status_pill(ui, "GRID", self.grid, accent(), "Toggle 2×2 grid view")
                                .clicked()
                        {
                            self.split = false;
                            self.grid = !self.grid;
                        }
                        if !compact && active_tunnels > 0
                            && status_pill(
                                ui,
                                &format!("TUN:{active_tunnels}"),
                                true,
                                ok(),
                                "Open active SSH tunnels",
                            )
                            .clicked()
                        {
                            self.show_tunnels = true;
                        }
                        if !compact && vault::is_initialized() {
                            let unlocked = self.vault.is_some();
                            if status_pill(
                                ui,
                                if unlocked { "VAULT" } else { "LOCKED" },
                                unlocked,
                                if unlocked { ok() } else { warn() },
                                "Open credential vault",
                            )
                            .clicked()
                            {
                                self.show_credentials = true;
                            }
                        }
                        if !medium {
                            ui.label(
                                egui::RichText::new(format!("{} MiB", self.runtime_rss_mib))
                                    .small()
                                    .monospace()
                                    .color(muted()),
                            )
                            .on_hover_text("Process resident memory (RSS)");
                        }
                        if self
                            .last_bell
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
                        {
                            pill(ui, "BELL", accent());
                        }
                    });
                });
            });

        // Bottom: Context-Aware Quick Macro Button Bar (auto-adapts to Juniper/Huawei/Cisco/MikroTik/Linux).
        if self.show_button_bar && !self.sessions.is_empty() {
            let active_idx = self.active.min(self.sessions.len() - 1);
            let is_local = matches!(self.sessions[active_idx].origin, Origin::Local);
            let tab_title = self.sessions[active_idx].title.clone();
            let prompt_hint = self.sessions[active_idx].current_prompt_line_hint();
            let saved_dev = self.sessions[active_idx]
                .saved_id
                .as_deref()
                .and_then(|sid| self.devices.iter().find(|d| d.id == sid));
            let vendor = button_bar::detect_vendor(is_local, &tab_title, saved_dev, &prompt_hint);
            let macros = button_bar::resolve_macros(vendor, &self.commands);
            if let Some(bb_act) =
                button_bar::show_quick_button_bar(ui, vendor, &macros, self.sync_input)
            {
                match bb_act {
                    button_bar::ButtonBarAction::CloseBar => {
                        self.show_button_bar = false;
                        self.save_ui_settings();
                    }
                    button_bar::ButtonBarAction::OpenCommandLibrary => {
                        self.open_command_library(None);
                    }
                    button_bar::ButtonBarAction::TriggerCommand {
                        item,
                        insert_to_composer,
                    } => {
                        if insert_to_composer {
                            self.command = item.command;
                            self.composer_open = true;
                        } else if let Some(saved_cmd) = item.saved_command {
                            self.trigger_saved_command(&saved_cmd);
                        } else {
                            let mut payload = item.command.into_bytes();
                            payload.push(b'\r');
                            self.write_terminal_input(active_idx, &payload);
                        }
                    }
                }
            }
        }

        // Bottom: Compact Command Composer with history.
        if self.composer_open {
            egui::Panel::bottom("cmdinput")
                .exact_size(dm.composer_h)
                .frame(composer_frame())
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("COMMAND")
                                .font(FontId::proportional(11.0))
                                .strong()
                                .color(muted()),
                        );
                        if !self.command_history.is_empty() {
                            ui.menu_button("History", |ui| {
                                for item in self
                                    .command_history
                                    .iter()
                                    .rev()
                                    .take(12)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                {
                                    if ui.button(truncate_label(&item, 48)).clicked() {
                                        self.command = item;
                                        ui.close();
                                    }
                                }
                            });
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .compact("×")
                                .on_hover_text(format!(
                                    "Close Command Composer ({}+Shift+P)",
                                    primary_key_label()
                                ))
                                .clicked()
                            {
                                self.composer_open = false;
                            }
                            let can_send = !self.command.trim().is_empty()
                                && self.sessions.iter().enumerate().any(|(i, s)| {
                                    !s.exited
                                        && !s.opening
                                        && if self.broadcast {
                                            s.broadcast_selected
                                        } else {
                                            i == self.active
                                        }
                                });
                            if ui
                                .add_enabled(can_send, primary_button("Send"))
                                .on_hover_text(
                                    "Enter sends · Shift+Enter newline · Alt+Up/Down history",
                                )
                                .clicked()
                            {
                                self.send_command(true);
                            }
                            if ui
                                .add_enabled(can_send, egui::Button::new("Insert"))
                                .on_hover_text("Send text without executing")
                                .clicked()
                            {
                                self.send_command(false);
                            }
                            ui.add_space(4.0);
                            if ui
                                .selectable_label(self.broadcast, "Broadcast")
                                .on_hover_text("Send to selected targets")
                                .clicked()
                            {
                                self.broadcast = !self.broadcast;
                            }
                            if ui.compact("Targets").clicked() {
                                self.show_targets = true;
                            }
                            if self.broadcast {
                                let n = self
                                    .sessions
                                    .iter()
                                    .filter(|s| s.broadcast_selected && !s.exited && !s.opening)
                                    .count();
                                pill(ui, &format!("{n} targets"), warn());
                            } else if let Some(s) = self.sessions.get(self.active) {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!("To: {}", s.title))
                                            .small()
                                            .color(muted()),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    });
                    if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowUp)) {
                        self.navigate_command_history(true);
                    } else if ctx.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::ArrowDown))
                    {
                        self.navigate_command_history(false);
                    }
                    if command_input::show(ui, &mut self.command) {
                        self.send_command(true);
                    }
                });
        }

        // Left: Devices sidebar with All / Favorites / Recent & protocol filter chips.
        let sidebar_was_visible = self.show_sidebar;
        let mut sidebar_open = self.show_sidebar;
        let mut hide_sidebar = false;
        let sidebar_min = (ui.available_width() * 0.35).clamp(140.0, 185.0);
        let sidebar_max = (ui.available_width() * 0.60).clamp(185.0, 340.0);
        let sidebar_rendered = egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(236.0)
            .min_size(sidebar_min)
            .max_size(sidebar_max)
            .frame(panel_frame())
            .show_collapsible(ui, &mut sidebar_open, |ui| {
                let narrow = ui.available_width() < 215.0;
                ui.horizontal(|ui| {
                    if !narrow {
                        ui.label(
                            egui::RichText::new("INVENTORY")
                                .font(FontId::proportional(11.0))
                                .strong()
                                .color(muted()),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .compact(if narrow { "+" } else { "+ New" })
                            .on_hover_text("Add a saved device")
                            .clicked()
                        {
                            self.editor = Some(EditorState::new());
                        }
                        if ui
                            .compact(if narrow { "⊞" } else { "+ Dir" })
                            .on_hover_text("Create a folder")
                            .clicked()
                        {
                            self.folder_editor = Some(FolderEditorState::new(None));
                        }
                        if ui
                            .compact("«")
                            .on_hover_text(format!(
                                "Hide sidebar ({}+Shift+B)",
                                primary_key_label()
                            ))
                            .clicked()
                        {
                            hide_sidebar = true;
                        }
                    });
                });

                // Segmented view: All | ★ Fav | Recent.
                let prev_tab = self.sidebar_tab;
                segmented_tabs(
                    ui,
                    &mut self.sidebar_tab,
                    &[
                        (SidebarTab::All, "All"),
                        (SidebarTab::Favorites, "★ Fav"),
                        (SidebarTab::Recent, "Recent"),
                    ],
                );
                if self.sidebar_tab != prev_tab {
                    self.refilter_devices();
                    if self.sidebar_tab == SidebarTab::Recent {
                        self.refresh_recent();
                    }
                }

                if self.sidebar_tab == SidebarTab::Recent {
                    ui.add_space(4.0);
                    let mut open_recent_id: Option<String> = None;
                    let mut open_recent_quick: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("recent-list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.recent_connections.is_empty() {
                                empty_state(
                                    ui,
                                    "No recent connections",
                                    "Devices you connect to appear here for one-click access.",
                                );
                            }
                            for item in &self.recent_connections {
                                let label = truncate_label(&item.safe_host_label, 30);
                                let resp = ui
                                    .add_sized(
                                        [ui.available_width(), 26.0],
                                        egui::Button::selectable(false, label).corner_radius(4),
                                    )
                                    .on_hover_text(&item.last_used_at);
                                if resp.clicked() {
                                    if let Some(sid) = &item.session_id {
                                        open_recent_id = Some(sid.clone());
                                    } else {
                                        open_recent_quick = Some(item.safe_host_label.clone());
                                    }
                                }
                            }
                        });
                    if let Some(sid) = open_recent_id {
                        if let Some(dev) = self.devices.iter().find(|d| d.id == sid).cloned() {
                            self.open_saved(&dev);
                        }
                    } else if let Some(target) = open_recent_quick {
                        self.quick = target;
                        self.connect_quick();
                    }
                    return;
                }

                ui.add(
                    egui::TextEdit::singleline(&mut self.dev_filter)
                        .hint_text("Filter name, host, user, #tag…")
                        .desired_width(f32::INFINITY),
                );
                // Protocol filter pills + quick actions.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    let prev_proto = self.protocol_filter;
                    for (pf, lbl) in [
                        (ProtocolFilter::All, "All"),
                        (ProtocolFilter::Ssh, "SSH"),
                        (ProtocolFilter::Telnet, "TEL"),
                        (ProtocolFilter::Serial, "COM"),
                    ] {
                        if status_pill(
                            ui,
                            lbl,
                            self.protocol_filter == pf,
                            accent(),
                            "Filter by protocol",
                        )
                        .clicked()
                        {
                            self.protocol_filter = pf;
                        }
                    }
                    if self.protocol_filter != prev_proto {
                        self.refilter_devices();
                    }
                    if !narrow {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.compact("↻").on_hover_text("Refresh devices").clicked() {
                                self.refresh_folders();
                                self.refresh_devices();
                            }
                        });
                    }
                });
                if self.applied_filter != self.dev_filter {
                    self.refilter_devices();
                }
                let active_saved = self
                    .sessions
                    .get(self.active)
                    .and_then(|s| s.saved_id.as_deref());
                let live_ids: HashSet<&str> = self
                    .sessions
                    .iter()
                    .filter(|s| !s.exited)
                    .filter_map(|s| s.saved_id.as_deref())
                    .collect();
                let folder_choices = self.folder_choices();
                let action = if self.sidebar_shows_tree() {
                    device_list::show_tree(
                        ui,
                        &self.devices,
                        &self.device_indices,
                        &self.folders,
                        active_saved,
                        &live_ids,
                        &folder_choices,
                    )
                } else if self.device_indices.is_empty() {
                    empty_state(
                        ui,
                        if self.devices.is_empty() {
                            "No devices yet"
                        } else if self.sidebar_tab == SidebarTab::Favorites {
                            "No pinned favorites"
                        } else {
                            "No matching devices"
                        },
                        if self.devices.is_empty() {
                            "Click + New to save an SSH, Telnet, or Serial device."
                        } else if self.sidebar_tab == SidebarTab::Favorites {
                            "Hover any device and click ☆ to pin it."
                        } else {
                            "Try another name, host, protocol, or #tag."
                        },
                    );
                    None
                } else {
                    device_list::show_with_live(
                        ui,
                        &self.devices,
                        &self.device_indices,
                        active_saved,
                        &live_ids,
                        &folder_choices,
                    )
                };
                if let Some(action) = action {
                    match action {
                        device_list::Action::Activate(i) => {
                            let device = self.devices[i].clone();
                            self.open_saved(&device);
                        }
                        device_list::Action::OpenNew(i) => {
                            let device = self.devices[i].clone();
                            self.open_saved_new(&device);
                        }
                        device_list::Action::Edit(i) => {
                            self.editor = Some(EditorState::from_saved(&self.devices[i]))
                        }
                        device_list::Action::Delete(i) => {
                            self.device_delete = Some(self.devices[i].clone());
                        }
                        device_list::Action::ToggleFavorite(i) => {
                            self.toggle_favorite(i);
                        }
                        device_list::Action::ConnectFolder(folder_id) => {
                            self.connect_folder(&folder_id, false);
                        }
                        device_list::Action::ConnectFolderGrid(folder_id) => {
                            self.connect_folder(&folder_id, true);
                        }
                        device_list::Action::AuditFolder(folder_id) => {
                            self.batch_audit.scope = batch_audit::BatchScope::Folder;
                            self.batch_audit.selected_folder_id = Some(folder_id);
                            self.batch_audit.open = true;
                        }
                        device_list::Action::PickFolder(i) => {
                            self.folder_pick = Some(FolderPick {
                                index: i,
                                name: self.devices[i].name.clone(),
                                filter: String::new(),
                            });
                        }
                        device_list::Action::NewSubfolder(parent_id) => {
                            self.folder_editor = Some(FolderEditorState::new(Some(parent_id)));
                        }
                        device_list::Action::RenameFolder(id) => {
                            if let Some(folder) =
                                self.folders.iter().find(|folder| folder.id == id).cloned()
                            {
                                self.folder_editor = Some(FolderEditorState::rename(&folder));
                            }
                        }
                        device_list::Action::DeleteFolder(id) => {
                            if let Some(folder) =
                                self.folders.iter().find(|folder| folder.id == id).cloned()
                            {
                                self.folder_delete = Some(folder);
                            }
                        }
                    }
                }
            })
            .is_some();
        if hide_sidebar {
            sidebar_open = false;
        }
        self.show_sidebar = sidebar_open;
        if sidebar_was_visible != self.show_sidebar {
            self.save_ui_settings();
        }
        if !sidebar_rendered && !self.show_sidebar {
            egui::Panel::left("sidebar_rail")
                .exact_size(34.0)
                .frame(
                    egui::Frame::NONE
                        .fill(panel())
                        .stroke(Stroke::new(1.0, border())),
                )
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    let rail_btn =
                        |ui: &mut egui::Ui, icon: RailIcon, tip: &str, active: bool| -> bool {
                            let (rect, response) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), 26.0),
                                egui::Sense::click(),
                            );
                            let button = rect.shrink2(Vec2::new(3.0, 2.0));
                            if active {
                                ui.painter().rect_filled(button, 4.0, tint(accent(), 30));
                                ui.painter().rect_filled(
                                    Rect::from_min_size(
                                        Pos2::new(rect.left() + 0.5, button.top() + 3.0),
                                        Vec2::new(2.2, button.height() - 6.0),
                                    ),
                                    1.0,
                                    accent(),
                                );
                            } else if response.hovered() {
                                ui.painter().rect_filled(button, 4.0, surface_hover());
                            }
                            let fg = if active {
                                accent()
                            } else if response.hovered() {
                                text_c()
                            } else {
                                muted()
                            };
                            paint_rail_icon(ui.painter(), button.center(), icon, fg);
                            response
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(tip)
                                .clicked()
                        };
                    if rail_btn(
                        ui,
                        RailIcon::SidebarExpand,
                        &format!("Show devices sidebar ({}+Shift+B)", primary_key_label()),
                        false,
                    ) {
                        self.show_sidebar = true;
                        self.save_ui_settings();
                    }
                    ui.separator();
                    if rail_btn(
                        ui,
                        RailIcon::Connect,
                        "Connect palette (Ctrl+T)",
                        self.connect_palette.is_some(),
                    ) {
                        self.open_connect_palette();
                    }
                    if rail_btn(
                        ui,
                        RailIcon::CommandPalette,
                        "Command Palette (Ctrl+K)",
                        self.command_palette.is_some(),
                    ) {
                        self.open_command_palette();
                    }
                    if rail_btn(
                        ui,
                        RailIcon::Sessions,
                        "Sessions Manager (Ctrl+Shift+E)",
                        self.show_sessions,
                    ) {
                        self.show_sessions = !self.show_sessions;
                    }
                    if rail_btn(ui, RailIcon::Grid, "Toggle Grid monitor", self.grid) {
                        self.split = false;
                        self.grid = !self.grid;
                    }
                    if rail_btn(
                        ui,
                        RailIcon::Diff,
                        "Pre/Post Maintenance Snapshot Diff (Ctrl+Shift+D)",
                        self.diff_window.open,
                    ) {
                        self.diff_window.open = !self.diff_window.open;
                    }
                    if rail_btn(
                        ui,
                        RailIcon::BatchAudit,
                        "Parallel Multi-Router Batch Audit",
                        self.batch_audit.open,
                    ) {
                        self.batch_audit.open = !self.batch_audit.open;
                    }
                    if rail_btn(
                        ui,
                        RailIcon::Toolbox,
                        "Network Toolbox (IPv4/IPv6/ISO/TCP)",
                        self.show_toolbox,
                    ) {
                        self.show_toolbox = !self.show_toolbox;
                    }
                    if rail_btn(
                        ui,
                        RailIcon::Sftp,
                        "SFTP Browser (auto-selects active SSH tab)",
                        self.show_sftp,
                    ) {
                        if self.show_sftp {
                            self.show_sftp = false;
                        } else if self
                            .sessions
                            .get(self.active)
                            .is_some_and(|s| matches!(s.origin, Origin::Ssh(_)))
                        {
                            self.open_sftp_for_tab(self.active);
                        } else {
                            self.show_sftp = true;
                        }
                    }
                    if rail_btn(ui, RailIcon::Tunnels, "SSH Tunnels", self.show_tunnels) {
                        self.show_tunnels = !self.show_tunnels;
                    }
                    if rail_btn(
                        ui,
                        RailIcon::Logs,
                        "Session Logs Viewer",
                        self.logs_viewer.open,
                    ) {
                        self.logs_viewer.open = !self.logs_viewer.open;
                        if self.logs_viewer.open {
                            self.refresh_logs();
                        }
                    }
                    if rail_btn(
                        ui,
                        RailIcon::Settings,
                        "Settings (Ctrl+,)",
                        self.show_settings,
                    ) {
                        self.show_settings = !self.show_settings;
                    }
                });
        }

        // Right: scratchpad (temporary notes for copy/paste).
        if self.show_scratch {
            egui::Panel::right("scratch")
                .resizable(true)
                .default_size(300.0)
                .frame(panel_frame())
                .show(ui, |ui| {
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new("SCRATCHPAD").small().color(muted()));
                    ui.add_space(4.0);
                    let add = ui.add(
                        egui::TextEdit::multiline(&mut self.scratch_input)
                            .hint_text("paste / type a note…")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .font(FontId::monospace(12.5)),
                    );
                    if (ui.button("Add note").clicked()
                        || (add.has_focus()
                            && ctx.input(|i| {
                                i.key_pressed(egui::Key::Enter)
                                    && (i.modifiers.ctrl || i.modifiers.command)
                            })))
                        && !self.scratch_input.trim().is_empty()
                    {
                        self.scratch.push(self.scratch_input.trim_end().to_string());
                        self.scratch_input.clear();
                        save_scratch(&self.scratch);
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    let mut delete: Option<usize> = None;
                    let mut copy: Option<String> = None;
                    let mut send: Option<String> = None;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.scratch.is_empty() {
                                ui.label(
                                    egui::RichText::new("No notes yet").small().color(muted()),
                                );
                            }
                            for i in 0..self.scratch.len() {
                                let note = self.scratch[i].clone();
                                egui::Frame::NONE
                                    .fill(card())
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(9, 7))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            egui::RichText::new(&note).monospace().color(text_c()),
                                        );
                                        ui.horizontal(|ui| {
                                            if ui.compact("Copy").clicked() {
                                                copy = Some(note.clone());
                                            }
                                            if ui.compact("Send").clicked() {
                                                send = Some(note.clone());
                                            }
                                            if ui.compact("Delete").clicked() {
                                                delete = Some(i);
                                            }
                                        });
                                    });
                                ui.add_space(3.0);
                            }
                        });
                    if let Some(text) = copy {
                        self.copy_to_clipboard(&ctx, text);
                    }
                    if let Some(text) = send {
                        if let Some(sess) = self.sessions.get(self.active) {
                            let mut bytes = text.into_bytes();
                            bytes.push(b'\r');
                            if let Err(error) = sess.write(&bytes) {
                                self.flash = error.to_string();
                            }
                        }
                    }
                    if let Some(i) = delete {
                        self.scratch.remove(i);
                        save_scratch(&self.scratch);
                    }
                });
        }

        // Centre: terminal inside standardized single / split / grid panes.
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::NONE.fill(bg()).inner_margin(Margin::same(0)))
            .show(ui, |ui| {
                if (self.split || self.grid) && self.sessions.len() < 2 {
                    self.split = false;
                    self.grid = false;
                    self.flash = "Split/Grid view needs at least 2 open tabs".into();
                }
                let area = ui.available_rect_before_wrap();
                self.visible_session_ids.clear();
                let mut find_anchor_rect = area;
                let mut find_in_multi_pane = false;
                if self.grid {
                    let n = self.sessions.len();
                    let mut order: Vec<usize> = (0..n.min(MAX_GRID_PANES)).collect();
                    // Keep the active tab on screen even beyond the visible six.
                    if self.active >= MAX_GRID_PANES {
                        order[MAX_GRID_PANES - 1] = self.active;
                    }
                    let rects = grid_rects(area, order.len(), PANE_GAP);
                    for (&idx, &r) in order.iter().zip(&rects) {
                        if idx == self.active {
                            find_anchor_rect = r;
                            find_in_multi_pane = true;
                        }
                    }
                    let mut actions = Vec::new();
                    for (idx, rect) in order.into_iter().zip(rects) {
                        actions.extend(self.pane_view(ui, rect, idx, PaneKind::Grid));
                    }
                    ui.advance_cursor_after_rect(area);
                    self.apply_pane_actions(actions);
                } else if self.split {
                    if let Some((first, second)) = self.resolve_split_panes() {
                        let (rect_a, divider, rect_b) =
                            split_rects(area, self.split_dir, self.split_ratio, PANE_GAP + 2.0);
                        find_anchor_rect = if self.active == second {
                            rect_b
                        } else {
                            rect_a
                        };
                        find_in_multi_pane = true;
                        let mut actions = self.pane_view(ui, rect_a, first, PaneKind::SplitPrimary);
                        let handle = ui
                            .interact(divider, ui.id().with("split-divider"), egui::Sense::drag())
                            .on_hover_cursor(match self.split_dir {
                                SplitDirection::Vertical => egui::CursorIcon::ResizeHorizontal,
                                SplitDirection::Horizontal => egui::CursorIcon::ResizeVertical,
                            });
                        let line_color = if handle.hovered() || handle.dragged() {
                            accent()
                        } else {
                            border()
                        };
                        let _ = match self.split_dir {
                            SplitDirection::Vertical => ui.painter().vline(
                                divider.center().x,
                                divider.y_range(),
                                Stroke::new(1.0, line_color),
                            ),
                            SplitDirection::Horizontal => ui.painter().hline(
                                divider.x_range(),
                                divider.center().y,
                                Stroke::new(1.0, line_color),
                            ),
                        };
                        if handle.dragged() {
                            let delta = handle.drag_delta();
                            let step = match self.split_dir {
                                SplitDirection::Vertical => delta.x / area.width().max(1.0),
                                SplitDirection::Horizontal => delta.y / area.height().max(1.0),
                            };
                            self.split_ratio = (self.split_ratio + step).clamp(0.15, 0.85);
                        }
                        if handle.double_clicked() {
                            self.split_ratio = 0.5;
                        }
                        actions.extend(self.pane_view(
                            ui,
                            rect_b,
                            second,
                            PaneKind::SplitSecondary,
                        ));
                        ui.advance_cursor_after_rect(area);
                        self.apply_pane_actions(actions);
                    }
                } else {
                    egui::Frame::NONE
                        .fill(bg())
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_min_size(ui.available_size());
                            self.terminal_pane(
                                ui,
                                self.active.min(self.sessions.len().saturating_sub(1)),
                            );
                        });
                }
                if self.search_open {
                    self.show_floating_find_bar(&ctx, find_anchor_rect, find_in_multi_pane);
                }
            });

        if self.last_flash != self.flash {
            self.last_flash.clone_from(&self.flash);
            self.flash_until = Instant::now() + Duration::from_secs(4);
            if !self.flash.is_empty()
                && self.flash != "connection opened"
                && !self.flash.starts_with("queued connection")
            {
                self.toast = Some((self.flash.clone(), Instant::now()));
            }
        }

        // Standardized compact Device Editor window.
        if let Some(mut ed) = self.editor.take() {
            let mut close = false;
            let mut save = false;
            let mut delete = false;
            let title = if ed.id.is_some() {
                "Edit Device"
            } else {
                "New Device"
            };
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .vscroll(true)
                .max_height((ctx.content_rect().height() - 64.0).max(240.0))
                .default_width(480.0)
                .show(&ctx, |ui| {
                    section_header(ui, "Connection");
                    form_grid("dev-ed-conn", ui, |ui| {
                        ui.label("Name");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut ed.name).desired_width(220.0));
                            ui.checkbox(&mut ed.is_favorite, "★ Favorite");
                        });
                        ui.end_row();

                        ui.label("Folder");
                        let choices = self.folder_choices();
                        let selected = choices
                            .iter()
                            .find(|(_, id)| id.as_deref() == ed.folder_id.as_deref())
                            .map(|(label, _)| label.clone())
                            .unwrap_or_else(|| "No folder".into());
                        egui::ComboBox::from_id_salt("ed-folder")
                            .selected_text(selected)
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                for (label, id) in &choices {
                                    if ui.selectable_label(ed.folder_id == *id, label).clicked() {
                                        ed.folder_id = id.clone();
                                    }
                                }
                            });
                        ui.end_row();

                        ui.label("Protocol & Port");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("ed-proto")
                                .selected_text(ed.protocol.to_uppercase())
                                .width(100.0)
                                .show_ui(ui, |ui| {
                                    for p in ["ssh", "telnet", "serial"] {
                                        if ui
                                            .selectable_value(
                                                &mut ed.protocol,
                                                p.to_string(),
                                                p.to_uppercase(),
                                            )
                                            .changed()
                                        {
                                            ed.port = match p {
                                                "telnet" => 23,
                                                "ssh" => 22,
                                                _ => ed.port,
                                            };
                                        }
                                    }
                                });
                            if ed.protocol != "serial" {
                                ui.add(egui::DragValue::new(&mut ed.port).range(1..=65535));
                            }
                            ui.label("Vendor");
                            egui::ComboBox::from_id_salt("ed-vendor")
                                .selected_text(
                                    VENDORS
                                        .get(self.vendor_idx)
                                        .map(|v| v.label)
                                        .unwrap_or("(none)"),
                                )
                                .width(135.0)
                                .show_ui(ui, |ui| {
                                    for (i, v) in VENDORS.iter().enumerate() {
                                        if ui
                                            .selectable_label(self.vendor_idx == i, v.label)
                                            .clicked()
                                        {
                                            self.vendor_idx = i;
                                            if let Some((p, b, l)) = self.apply_vendor(v.label) {
                                                ed.pager = p;
                                                ed.backspace = b;
                                                if ed.login_script.trim().is_empty() {
                                                    ed.login_script = l;
                                                }
                                            }
                                        }
                                    }
                                });
                        });
                        ui.end_row();

                        ui.label(if ed.protocol == "serial" {
                            "Device path"
                        } else {
                            "Host / IP"
                        });
                        ui.add(
                            egui::TextEdit::singleline(&mut ed.host)
                                .desired_width(320.0)
                                .hint_text(if ed.protocol == "serial" {
                                    "/dev/ttyUSB0"
                                } else {
                                    "10.0.0.1 or pe-jkt-01.net"
                                }),
                        );
                        ui.end_row();

                        if ed.protocol != "serial" {
                            ui.label("Username");
                            ui.add(
                                egui::TextEdit::singleline(&mut ed.username).desired_width(220.0),
                            );
                            ui.end_row();

                            ui.label("Credential");
                            let creds = self.db.list_credentials().unwrap_or_default();
                            let selected = if ed.credential.is_empty() {
                                "(prompt each time)".to_string()
                            } else {
                                ed.credential.clone()
                            };
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_salt("ed-cred")
                                    .selected_text(selected)
                                    .width(220.0)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut ed.credential,
                                            String::new(),
                                            "(prompt each time)",
                                        );
                                        for c in &creds {
                                            let label = if c.tags.is_empty() {
                                                c.name.clone()
                                            } else {
                                                format!("{}  #{}", c.name, c.tags.join(" #"))
                                            };
                                            ui.selectable_value(
                                                &mut ed.credential,
                                                c.name.clone(),
                                                label,
                                            );
                                        }
                                    });
                                if let Some(c) = creds.iter().find(|c| c.name == ed.credential) {
                                    if let Some(who) = c.username.as_deref() {
                                        ui.label(
                                            egui::RichText::new(format!("user {who}"))
                                                .small()
                                                .color(muted()),
                                        );
                                    }
                                }
                            });
                            ui.end_row();

                            ui.label("Password");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut ed.password)
                                        .password(!ed.reveal_password)
                                        .desired_width(220.0)
                                        .hint_text(if ed.credential.is_empty() {
                                            "save for this device"
                                        } else {
                                            "leave blank to keep current"
                                        }),
                                );
                                ui.checkbox(&mut ed.reveal_password, "Show");
                            });
                            ui.end_row();
                        }

                        if ed.protocol == "ssh" {
                            ui.label("ProxyJump");
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut ed.proxy_jump)
                                        .desired_width(320.0)
                                        .hint_text("optional bastion, e.g. jump@10.0.0.254"),
                                );
                                let ssh_peers: Vec<&SavedSession> = self
                                    .devices
                                    .iter()
                                    .filter(|d| {
                                        d.protocol == "ssh"
                                            && Some(d.id.as_str()) != ed.id.as_deref()
                                    })
                                    .collect();
                                if !ssh_peers.is_empty() {
                                    ui.horizontal(|ui| {
                                        ui.menu_button("Pick Bastion", |ui| {
                                            for peer in &ssh_peers {
                                                let hop = ssh_trust::format_bastion_hop(peer);
                                                if ui
                                                    .button(format!("{} ({hop})", peer.name))
                                                    .clicked()
                                                {
                                                    ed.proxy_jump = ssh_trust::append_bastion_hop(
                                                        &ed.proxy_jump,
                                                        &hop,
                                                    );
                                                    ui.close();
                                                }
                                            }
                                        });
                                        if !ed.proxy_jump.trim().is_empty()
                                            && ui.compact("Clear").clicked()
                                        {
                                            ed.proxy_jump.clear();
                                        }
                                    });
                                }
                            });
                            ui.end_row();

                            ui.label("Identity file");
                            ui.add(
                                egui::TextEdit::singleline(&mut ed.identity_file)
                                    .desired_width(320.0)
                                    .hint_text("optional key path, e.g. ~/.ssh/id_ed25519"),
                            );
                            ui.end_row();

                            ui.label("Compatibility");
                            ui.checkbox(
                                &mut ed.legacy_crypto,
                                "Legacy router SSH crypto (SHA-1 KEX / ssh-rsa / CBC)",
                            )
                            .on_hover_text(
                                "Enable for older Cisco IOS, Huawei VRP, MikroTik v6, or OLT firmware. Never disables host-key verification.",
                            );
                            ui.end_row();
                        }

                        ui.label("Tags");
                        ui.add(
                            egui::TextEdit::singleline(&mut ed.tags)
                                .desired_width(320.0)
                                .hint_text("comma-separated, e.g. core, jakarta, bgp"),
                        );
                        ui.end_row();

                        ui.label("Pager & BS");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("ed-pager")
                                .selected_text(ed.pager.clone())
                                .width(115.0)
                                .show_ui(ui, |ui| {
                                    for p in ["none", "ocnos", "arista", "huawei", "cisco", "juniper", "mikrotik"] {
                                        ui.selectable_value(&mut ed.pager, p.to_string(), p);
                                    }
                                });
                            egui::ComboBox::from_id_salt("ed-bs")
                                .selected_text(if ed.backspace == "bs" {
                                    "BS (0x08)"
                                } else {
                                    "DEL (0x7F)"
                                })
                                .width(115.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut ed.backspace,
                                        "del".to_string(),
                                        "DEL (0x7F)",
                                    );
                                    ui.selectable_value(
                                        &mut ed.backspace,
                                        "bs".to_string(),
                                        "BS (0x08)",
                                    );
                                });
                        });
                        ui.end_row();
                    });

                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(
                        egui::RichText::new("Login script & Notes")
                            .small()
                            .strong()
                            .color(muted()),
                    )
                    .id_salt("ed-adv-collapse")
                    .default_open(!ed.login_script.trim().is_empty() || !ed.notes.trim().is_empty())
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "Login script (expect): send/sendline/waitfor/sleep",
                            )
                            .small()
                            .color(muted()),
                        );
                        ui.add(
                            egui::TextEdit::multiline(&mut ed.login_script)
                                .desired_rows(3)
                                .desired_width(430.0)
                                .font(FontId::monospace(12.0)),
                        );
                        ui.label(egui::RichText::new("Device notes").small().color(muted()));
                        ui.add(
                            egui::TextEdit::multiline(&mut ed.notes)
                                .desired_rows(2)
                                .desired_width(430.0)
                                .hint_text("rack, port, circuit ID, maintenance notes…"),
                        );
                    });

                    if let Some(error) = &ed.error {
                        ui.colored_label(danger(), error);
                    }
                    dialog_footer(
                        ui,
                        |ui| {
                            if ed.id.is_some() && ui.add(danger_ghost_button("Delete…")).clicked()
                            {
                                delete = true;
                            }
                        },
                        |ui| {
                            if ui.add(primary_button("Save")).clicked() {
                                save = true;
                            }
                            if ui.compact("Cancel").clicked() {
                                close = true;
                            }
                        },
                    );
                });
            if delete {
                if let Some(id) = ed.id.as_deref() {
                    self.device_delete =
                        self.devices.iter().find(|device| device.id == id).cloned();
                }
                close = true;
            } else if save {
                if self.save_editor(&ed) {
                    close = true;
                } else {
                    ed.error = Some(self.flash.clone());
                }
            }
            if close {
                self.editor = None;
            } else {
                self.editor = Some(ed);
            }
        }

        // Import / Export CSV window.
        if self.import_open {
            let mut open = true;
            let mut close_btn = false;
            let mut do_import = false;
            let mut do_export = false;
            egui::Window::new("Import / Export devices (CSV)")
                .collapsible(false)
                .resizable(true)
                .open(&mut open)
                .default_width(500.0)
                .show(&ctx, |ui| {
                    ui.label(
                        egui::RichText::new(
                            "CSV rows: name,host,port,protocol,username,credential",
                        )
                        .small()
                        .color(muted()),
                    );
                    ui.add(
                        egui::TextEdit::multiline(&mut self.import_text)
                            .desired_rows(5)
                            .desired_width(480.0)
                            .font(FontId::monospace(12.0)),
                    );
                    if !self.import_msg.is_empty() {
                        ui.label(egui::RichText::new(&self.import_msg).small().color(ok()));
                    }
                    let has_csv = !self.import_text.trim().is_empty();
                    dialog_footer(
                        ui,
                        |ui| {
                            if ui.compact("Export current CSV").clicked() {
                                do_export = true;
                            }
                        },
                        |ui| {
                            if ui
                                .add_enabled(has_csv, primary_button("Import CSV"))
                                .clicked()
                            {
                                do_import = true;
                            }
                            if ui.compact("Close").clicked() {
                                close_btn = true;
                            }
                        },
                    );
                });
            if do_export {
                self.export_devices_csv();
            }
            if do_import {
                self.import_csv();
            }
            if !open || close_btn {
                self.import_open = false;
            }
        }

        // Sessions window: full multi-session manager with bulk controls.
        if self.show_sessions {
            let mut open = true;
            let mut focus = None;
            let mut reconnect = None;
            let mut duplicate = None;
            let mut toggle_log = None;
            let mut close = None;
            let mut do_reconnect_all = false;
            let mut do_close_idle = false;
            let mut bcast_all: Option<bool> = None;
            let mut toggle_bcast = None;
            egui::Window::new("Sessions Manager")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(660.0)
                .default_height(430.0)
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.sessions_filter)
                                .hint_text("Filter open sessions…")
                                .desired_width(180.0),
                        );
                        if ui.compact("Reconnect offline").clicked() {
                            do_reconnect_all = true;
                        }
                        if ui.compact("Close idle").clicked() {
                            do_close_idle = true;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.compact("Sync None").clicked() {
                                bcast_all = Some(false);
                            }
                            if ui.compact("Sync All").clicked() {
                                bcast_all = Some(true);
                            }
                        });
                    });
                    ui.separator();
                    let needle = self.sessions_filter.trim().to_lowercase();
                    if self.sessions.is_empty() {
                        empty_state(
                            ui,
                            "No open sessions",
                            "Press Ctrl+T to connect or Ctrl+Shift+T for a local shell.",
                        );
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("sessions-mgr-scroll")
                        .max_height(360.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (index, session) in self.sessions.iter().enumerate() {
                                if !needle.is_empty()
                                    && !session.title.to_lowercase().contains(&needle)
                                    && !session.origin.target().to_lowercase().contains(&needle)
                                    && !session.origin.protocol().to_lowercase().contains(&needle)
                                {
                                    continue;
                                }
                                let selected = index == self.active;
                                let (status, status_color) = if session.opening {
                                    ("Connecting", accent())
                                } else if session.exited {
                                    ("Offline", muted())
                                } else {
                                    ("Live", ok())
                                };
                                let secs = session.connected_at.elapsed().as_secs();
                                let uptime = format!(
                                    "{:02}:{:02}:{:02}",
                                    secs / 3600,
                                    (secs / 60) % 60,
                                    secs % 60
                                );
                                egui::Frame::NONE
                                    .fill(if selected { card() } else { panel() })
                                    .stroke(Stroke::new(
                                        1.0,
                                        session.tab_color.color().unwrap_or_else(border),
                                    ))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            if status_pill(
                                                ui,
                                                "B",
                                                session.broadcast_selected,
                                                warn(),
                                                "Include in Sync / Broadcast",
                                            )
                                            .clicked()
                                            {
                                                toggle_bcast = Some(index);
                                            }
                                            status_dot(ui, status_color, 3.0);
                                            protocol_badge(ui, session.origin.protocol());
                                            if ui
                                                .selectable_label(
                                                    selected,
                                                    egui::RichText::new(&session.title).strong(),
                                                )
                                                .clicked()
                                            {
                                                focus = Some(index);
                                            }
                                            ui.label(
                                                egui::RichText::new(status)
                                                    .small()
                                                    .color(status_color),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add(danger_ghost_button("Close"))
                                                        .clicked()
                                                    {
                                                        close = Some(index);
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !session.opening,
                                                            egui::Button::new("Reconnect"),
                                                        )
                                                        .clicked()
                                                    {
                                                        reconnect = Some(index);
                                                    }
                                                    if ui
                                                        .compact("Dup")
                                                        .on_hover_text("Duplicate tab")
                                                        .clicked()
                                                    {
                                                        duplicate = Some(index);
                                                    }
                                                    if status_pill(
                                                        ui,
                                                        "LOG",
                                                        session.log_path.is_some(),
                                                        ok(),
                                                        "Toggle session logging",
                                                    )
                                                    .clicked()
                                                    {
                                                        toggle_log = Some(index);
                                                    }
                                                },
                                            );
                                        });
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(session.origin.target())
                                                    .small()
                                                    .monospace()
                                                    .color(muted()),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "{}×{}  ·  {}  ·  {uptime}",
                                                            session.cols,
                                                            session.rows,
                                                            human_bytes(session.output_bytes)
                                                        ))
                                                        .small()
                                                        .monospace()
                                                        .color(muted()),
                                                    );
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                });
            if do_reconnect_all {
                self.reconnect_all_offline();
            }
            if do_close_idle {
                self.close_all_idle();
            }
            if let Some(val) = bcast_all {
                for s in &mut self.sessions {
                    s.broadcast_selected = val;
                }
            }
            if let Some(index) = toggle_bcast {
                if let Some(s) = self.sessions.get_mut(index) {
                    s.broadcast_selected = !s.broadcast_selected;
                }
            }
            if let Some(index) = toggle_log {
                self.toggle_log_at(index);
            }
            if let Some(index) = focus {
                self.focus_tab(index);
            }
            if let Some(index) = reconnect {
                self.reconnect_at(index);
            }
            if let Some(index) = duplicate {
                self.duplicate_session(index);
            }
            if let Some(index) = close {
                self.request_close_tab(index);
            }
            if !open {
                self.show_sessions = false;
            }
        }

        // Tunnels window.
        if self.show_tunnels {
            let mut open = true;
            let devs = self.ssh_devices();
            egui::Window::new("Tunnels")
                .open(&mut open)
                .resizable(true)
                .default_width(600.0)
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Device");
                        let sel = devs
                            .get(self.t_session)
                            .map(|d| d.name.clone())
                            .unwrap_or_default();
                        egui::ComboBox::from_id_salt("tun-dev")
                            .selected_text(sel)
                            .show_ui(ui, |ui| {
                                for (i, d) in devs.iter().enumerate() {
                                    ui.selectable_value(&mut self.t_session, i, &d.name);
                                }
                            });
                        ui.label("Kind");
                        egui::ComboBox::from_id_salt("tun-kind")
                            .selected_text(self.t_kind.clone())
                            .show_ui(ui, |ui| {
                                for k in ["local", "remote", "dynamic"] {
                                    ui.selectable_value(&mut self.t_kind, k.to_string(), k);
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Bind");
                        ui.add(egui::TextEdit::singleline(&mut self.t_bind).desired_width(140.0));
                        ui.add(egui::DragValue::new(&mut self.t_bind_port).range(1..=65535));
                        if self.t_kind != "dynamic" {
                            ui.label("Dest");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.t_dest).desired_width(140.0),
                            );
                            ui.add(egui::DragValue::new(&mut self.t_dest_port).range(1..=65535));
                        }
                        if ui.button("Start tunnel").clicked() {
                            self.tunnel_start();
                        }
                    });
                    ui.separator();
                    let views = self.tunnels.list();
                    if views.is_empty() {
                        empty_state(
                            ui,
                            "No SSH tunnels configured",
                            "Start a Local (-L), Remote (-R), or Dynamic SOCKS (-D) forward above. Tunnels auto-restart if the bastion link drops.",
                        );
                    }
                    let mut any_retrying = false;
                    for v in views {
                        if v.next_retry_secs.is_some() {
                            any_retrying = true;
                        }
                        card_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if v.running && v.port_listening {
                                    pill(ui, "LISTENING", ok());
                                } else if v.running {
                                    pill(ui, "RUNNING", accent());
                                } else if let Some(secs) = v.next_retry_secs {
                                    pill(ui, &format!("RETRY {secs}S"), warn());
                                } else {
                                    pill(ui, "STOPPED", danger());
                                }
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{}  {}  {}  via {}",
                                        v.kind.to_uppercase(),
                                        v.bind,
                                        v.dest
                                            .as_deref()
                                            .map(|d| format!("-> {d}"))
                                            .unwrap_or_default(),
                                        v.ssh_host
                                    ))
                                    .monospace()
                                    .small()
                                    .color(text_c()),
                                );
                                if v.restarts > 0 {
                                    ui.label(
                                        egui::RichText::new(format!("(#{} restarts)", v.restarts))
                                            .small()
                                            .color(muted()),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.add(danger_ghost_button("Stop")).clicked() {
                                        let _ = self.tunnels.stop(&v.id);
                                    }
                                    if ui.compact("Restart").clicked() {
                                        let _ = self.tunnels.restart_now(&v.id);
                                    }
                                    let mut auto_on = v.auto_reconnect;
                                    if ui.checkbox(&mut auto_on, "Auto").changed() {
                                        self.tunnels.set_auto_reconnect(&v.id, auto_on);
                                    }
                                });
                            });
                            if let Some(err) = &v.error {
                                ui.label(
                                    egui::RichText::new(truncate_label(err, 110))
                                        .small()
                                        .monospace()
                                        .color(warn()),
                                );
                            }
                        });
                        ui.add_space(3.0);
                    }
                    if any_retrying {
                        ctx.request_repaint_after(Duration::from_secs(1));
                    }
                });
            if !open {
                self.show_tunnels = false;
            }
        }

        // Upgraded SFTP window with OS drag-and-drop, Transfer Queue, and Quick Remote Edit.
        if self.show_sftp {
            let mut open = true;
            let devs = self.ssh_devices();
            let selection_before = (self.sftp_session, self.sftp_path.clone());
            let selected_location = devs
                .get(self.sftp_session)
                .map(|d| (d.id.clone(), self.sftp_path.clone()));
            if self.sftp_location != selected_location {
                self.sftp_entries.clear();
            }
            let hovered_drop_count = ctx.input(|i| i.raw.hovered_files.len());
            let dropped_paths: Vec<String> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned()))
                    .collect()
            });
            for p in dropped_paths {
                self.enqueue_sftp_upload_file(&p);
            }
            let entries = self.sftp_entries.clone();
            let busy = self.sftp_pending.is_some();
            let mut delete: Option<(String, bool)> = None;
            let mut download: Option<String> = None;
            let mut edit_remote: Option<String> = None;
            let mut copy_path: Option<String> = None;
            let mut start_rename: Option<(String, String)> = None;
            let mut commit_rename: Option<(String, String)> = None;
            let mut save_dl_dir = false;
            egui::Window::new("SFTP Browser")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(780.0)
                .default_height(520.0)
                .show(&ctx, |ui| {
                    if hovered_drop_count > 0 {
                        egui::Frame::NONE
                            .fill(tint(accent(), 30))
                            .stroke(Stroke::new(1.0, accent()))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Drop {hovered_drop_count} file(s) here to queue upload into {}",
                                        self.sftp_path
                                    ))
                                    .strong()
                                    .color(accent()),
                                );
                            });
                    }
                    ui.horizontal(|ui| {
                        ui.label("Device");
                        let sel = devs
                            .get(self.sftp_session)
                            .map(|d| d.name.clone())
                            .unwrap_or_else(|| "(no SSH devices)".into());
                        egui::ComboBox::from_id_salt("sftp-dev")
                            .selected_text(sel)
                            .width(170.0)
                            .show_ui(ui, |ui| {
                                for (i, d) in devs.iter().enumerate() {
                                    ui.selectable_value(&mut self.sftp_session, i, &d.name);
                                }
                            });
                        ui.label("Path");
                        let p_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.sftp_path).desired_width(230.0),
                        );
                        if ui.add(primary_button("Browse")).clicked()
                            || (p_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            self.sftp_browse();
                        }
                        if ui.compact("Up").clicked() {
                            self.sftp_path = normalize_path(&self.sftp_path);
                            let p = self.sftp_path.trim_end_matches('/').to_string();
                            self.sftp_path = match p.rfind('/') {
                                Some(0) | None => "/".to_string(),
                                Some(i) => p[..i].to_string(),
                            };
                            self.sftp_browse();
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.sftp_new)
                                .hint_text("new folder name")
                                .desired_width(130.0),
                        );
                        if ui.compact("+ Folder").clicked() {
                            self.sftp_mkdir();
                        }
                        ui.separator();
                        ui.add(
                            egui::TextEdit::singleline(&mut self.sftp_upload_path)
                                .hint_text("/local/file (or drag & drop files)")
                                .desired_width(210.0),
                        );
                        if ui.compact("Queue Upload").clicked() {
                            self.sftp_upload();
                        }
                        ui.separator();
                        ui.label(egui::RichText::new("Save to:").small().color(muted()));
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut self.sftp_transfers.download_dir)
                                    .desired_width(145.0),
                            )
                            .changed()
                        {
                            save_dl_dir = true;
                        }
                    });
                    if let Some(mut ren) = self.sftp_rename.take() {
                        let mut cancel_ren = false;
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Rename to").small().color(accent()));
                            ui.add(
                                egui::TextEdit::singleline(&mut ren.new_name).desired_width(220.0),
                            );
                            if ui
                                .add_enabled(
                                    !ren.new_name.trim().is_empty(),
                                    primary_button("Apply"),
                                )
                                .clicked()
                            {
                                let parent =
                                    ren.from.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
                                let to = if parent.is_empty() {
                                    format!("/{}", ren.new_name.trim())
                                } else {
                                    format!("{parent}/{}", ren.new_name.trim())
                                };
                                commit_rename = Some((ren.from.clone(), to));
                                cancel_ren = true;
                            }
                            if ui.compact("Cancel").clicked() {
                                cancel_ren = true;
                            }
                        });
                        if !cancel_ren {
                            self.sftp_rename = Some(ren);
                        }
                    }
                    ui.separator();
                    let same_directory =
                        selection_before == (self.sftp_session, self.sftp_path.clone());
                    ui.add_enabled_ui(!busy && same_directory, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("sftp-entries-scroll")
                            .max_height(265.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if entries.is_empty() {
                                    empty_state(
                                        ui,
                                        if busy {
                                            "Loading directory…"
                                        } else {
                                            "No entries loaded"
                                        },
                                        "Click Browse to list files, or drag & drop local files onto this window to upload.",
                                    );
                                } else {
                                    egui::Grid::new("sftp-table")
                                        .num_columns(5)
                                        .striped(true)
                                        .spacing(Vec2::new(10.0, 3.0))
                                        .show(ui, |ui| {
                                            for h in [
                                                "Name",
                                                "Size",
                                                "Permissions",
                                                "Modified",
                                                "Actions",
                                            ] {
                                                ui.label(
                                                    egui::RichText::new(h)
                                                        .small()
                                                        .strong()
                                                        .color(muted()),
                                                );
                                            }
                                            ui.end_row();
                                            for e in &entries {
                                                let name = e
                                                    .path
                                                    .rsplit('/')
                                                    .next()
                                                    .unwrap_or(&e.name)
                                                    .to_string();
                                                let prefix = if e.is_dir {
                                                    "⊞ "
                                                } else if e.is_link {
                                                    "⎘ "
                                                } else {
                                                    "· "
                                                };
                                                if ui
                                                    .selectable_label(
                                                        false,
                                                        format!(
                                                            "{prefix}{}",
                                                            truncate_label(&name, 34)
                                                        ),
                                                    )
                                                    .on_hover_text(&e.path)
                                                    .clicked()
                                                    && e.is_dir
                                                {
                                                    self.sftp_path = normalize_path(&e.path);
                                                    self.sftp_browse();
                                                }
                                                ui.label(
                                                    egui::RichText::new(if e.is_dir {
                                                        "—".into()
                                                    } else {
                                                        human_bytes(e.size)
                                                    })
                                                    .small()
                                                    .monospace()
                                                    .color(muted()),
                                                );
                                                ui.label(
                                                    egui::RichText::new(&e.permissions)
                                                        .small()
                                                        .monospace()
                                                        .color(muted()),
                                                );
                                                ui.label(
                                                    egui::RichText::new(&e.modified)
                                                        .small()
                                                        .color(muted()),
                                                );
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 3.0;
                                                    if !e.is_dir {
                                                        if ui
                                                            .compact("Get")
                                                            .on_hover_text("Queue download")
                                                            .clicked()
                                                        {
                                                            download = Some(e.path.clone());
                                                        }
                                                        if e.size
                                                            <= remote_files::QUICK_EDIT_MAX_BYTES
                                                                as u64
                                                            && ui
                                                                .compact("Edit")
                                                                .on_hover_text(
                                                                    "Quick edit remote text file (<= 512 KiB)",
                                                                )
                                                                .clicked()
                                                        {
                                                            edit_remote = Some(e.path.clone());
                                                        }
                                                    }
                                                    if ui
                                                        .compact("Ren")
                                                        .on_hover_text("Rename")
                                                        .clicked()
                                                    {
                                                        start_rename = Some((e.path.clone(), name));
                                                    }
                                                    if ui
                                                        .compact("Path")
                                                        .on_hover_text("Copy remote path")
                                                        .clicked()
                                                    {
                                                        copy_path = Some(e.path.clone());
                                                    }
                                                    if ui.add(danger_ghost_button("Del")).clicked()
                                                    {
                                                        delete = Some((e.path.clone(), e.is_dir));
                                                    }
                                                });
                                                ui.end_row();
                                            }
                                        });
                                }
                            });
                    });
                    if !self.sftp_transfers.jobs.is_empty() {
                        ui.separator();
                        ui.horizontal(|ui| {
                            section_header(
                                ui,
                                &format!("Transfer Queue ({})", self.sftp_transfers.jobs.len()),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.compact("Clear Finished").clicked() {
                                    self.sftp_transfers.clear_finished();
                                }
                            });
                        });
                        egui::ScrollArea::vertical()
                            .id_salt("sftp-transfer-queue-scroll")
                            .max_height(105.0)
                            .show(ui, |ui| {
                                for job in &self.sftp_transfers.jobs {
                                    let (frac, summary) = job.progress_summary();
                                    ui.horizontal(|ui| {
                                        let col = match job.state {
                                            remote_files::TransferState::Done { .. } => ok(),
                                            remote_files::TransferState::Failed(_) => danger(),
                                            remote_files::TransferState::Running { .. } => accent(),
                                            remote_files::TransferState::Queued => muted(),
                                        };
                                        pill(ui, job.direction.label(), col);
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} ({})",
                                                truncate_label(&job.file_name, 26),
                                                job.device_name
                                            ))
                                            .small()
                                            .strong()
                                            .color(text_c()),
                                        );
                                        ui.add(
                                            egui::ProgressBar::new(frac)
                                                .desired_width(110.0)
                                                .desired_height(6.0),
                                        );
                                        ui.label(
                                            egui::RichText::new(summary)
                                                .small()
                                                .monospace()
                                                .color(col),
                                        );
                                    });
                                }
                            });
                    }
                    if !self.sftp_msg.is_empty() {
                        ui.label(egui::RichText::new(&self.sftp_msg).small().color(muted()));
                    }
                });
            if save_dl_dir {
                self.save_ui_settings();
            }
            if selection_before != (self.sftp_session, self.sftp_path.clone()) {
                self.sftp_entries.clear();
            }
            if let Some((from, name)) = start_rename {
                self.sftp_rename = Some(SftpRenameState {
                    from,
                    new_name: name,
                });
            }
            if let Some((from, to)) = commit_rename {
                self.sftp_rename(&from, &to);
            }
            if let Some(p) = copy_path {
                self.copy_to_clipboard(&ctx, p);
            }
            if let Some((path, is_dir)) = delete {
                self.sftp_remove(&path, is_dir);
            }
            if let Some(remote) = download {
                self.sftp_download(&remote);
            }
            if let Some(remote) = edit_remote {
                self.open_sftp_remote_editor(&remote);
            }
            if !open {
                self.show_sftp = false;
            }
        }

        // Quick Remote File Editor window (opened from SFTP Browser).
        if let Some(mut ed) = self.sftp_editor.take() {
            let saved_ok = ed.poll(&ctx);
            if saved_ok && self.show_sftp && self.sftp_pending.is_none() {
                self.sftp_browse();
            }
            let mut open = true;
            egui::Window::new(format!(
                "Remote Edit — {} ({})",
                ed.remote_path, ed.device_name
            ))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(700.0)
            .default_height(460.0)
            .show(&ctx, |ui| {
                let ctrl_s = ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)
                        || i.consume_key(egui::Modifiers::CTRL, egui::Key::S)
                });
                ui.horizontal(|ui| {
                    let busy = ed.loading.is_some() || ed.saving.is_some();
                    if (ui
                        .add_enabled(!busy, primary_button("Save & Upload (Ctrl+S)"))
                        .clicked()
                        || ctrl_s)
                        && !busy
                    {
                        ed.save_remote();
                    }
                    if ed.dirty {
                        pill(ui, "MODIFIED", warn());
                    }
                    if busy {
                        ui.spinner();
                    }
                    if let Some(ref err) = ed.error {
                        ui.colored_label(danger(), err);
                    } else if !ed.status.is_empty() {
                        ui.label(egui::RichText::new(&ed.status).small().color(muted()));
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("sftp-quick-edit-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if ui
                            .add(
                                egui::TextEdit::multiline(&mut ed.content)
                                    .code_editor()
                                    .font(FontId::monospace(12.5))
                                    .desired_rows(22)
                                    .desired_width(f32::INFINITY),
                            )
                            .changed()
                        {
                            ed.dirty = true;
                        }
                    });
            });
            if open {
                self.sftp_editor = Some(ed);
            }
        }

        // Runbooks window (expect scripts) with live step progress.
        if self.show_runbooks {
            let mut open = true;
            let list = self.runbooks.clone();
            let mut load: Option<Runbook> = None;
            let mut delete: Option<String> = None;
            let mut run = false;
            let mut stop = false;
            let mut save = false;
            let mut clear_rb = false;
            let active = self
                .sessions
                .get(self.active)
                .map(|session| (session.title.clone(), session.id));
            let active_runner = active.as_ref().and_then(|(_, id)| {
                self.runners
                    .iter()
                    .find(|runner| runner.target == *id)
                    .map(|r| {
                        let desc = match r.steps.get(r.index) {
                            Some(Step::Send(s, _)) => format!("send {}", truncate_label(s, 28)),
                            Some(Step::WaitFor(p, _)) => {
                                format!("waitfor {}", truncate_label(p, 28))
                            }
                            Some(Step::Sleep(ms)) => format!("sleep {ms}ms"),
                            None => "finishing".into(),
                        };
                        (r.index + 1, r.steps.len().max(1), desc)
                    })
            });
            let running = active_runner.is_some();
            egui::Window::new("Runbooks")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(580.0)
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        if let Some((title, _)) = &active {
                            ui.label(
                                egui::RichText::new(format!("Target: {title}"))
                                    .small()
                                    .color(muted()),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new("No active session — open a terminal first")
                                    .small()
                                    .color(danger()),
                            );
                        }
                        if let Some((step, total, desc)) = &active_runner {
                            pill(ui, &format!("STEP {step}/{total}"), ok());
                            ui.label(egui::RichText::new(desc).small().monospace().color(muted()));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.compact("+ New").clicked() {
                                clear_rb = true;
                            }
                        });
                    });
                    if let Some((step, total, _)) = &active_runner {
                        let frac = (*step as f32 / *total as f32).clamp(0.0, 1.0);
                        ui.add(egui::ProgressBar::new(frac).desired_height(6.0));
                    }
                    ui.label(
                        egui::RichText::new(
                            "Commands: send · sendline · waitfor <regex> [ms] · sleep <ms>",
                        )
                        .small()
                        .color(muted()),
                    );
                    ui.add_space(2.0);
                    egui::ScrollArea::vertical()
                        .id_salt("runbooks-list")
                        .max_height(125.0)
                        .show(ui, |ui| {
                            for rb in &list {
                                let selected = self.rb_id.as_deref() == Some(rb.id.as_str());
                                if ui.selectable_label(selected, &rb.name).clicked() {
                                    load = Some(rb.clone());
                                }
                            }
                            if list.is_empty() {
                                empty_state(
                                    ui,
                                    "No runbooks yet",
                                    "Write an expect script below and click Save.",
                                );
                            }
                        });
                    ui.separator();
                    form_grid("rb-form", ui, |ui| {
                        ui.label("Name");
                        ui.add(egui::TextEdit::singleline(&mut self.rb_name).desired_width(300.0));
                        ui.end_row();
                    });
                    ui.add(
                        egui::TextEdit::multiline(&mut self.rb_script)
                            .desired_rows(6)
                            .desired_width(f32::INFINITY)
                            .font(FontId::monospace(12.0)),
                    );
                    if !self.rb_msg.is_empty() {
                        ui.label(egui::RichText::new(&self.rb_msg).small().color(muted()));
                    }
                    dialog_footer(
                        ui,
                        |ui| {
                            if ui
                                .add_enabled(self.rb_id.is_some(), danger_ghost_button("Delete"))
                                .clicked()
                            {
                                if let Some(id) = &self.rb_id {
                                    delete = Some(id.clone());
                                }
                            }
                        },
                        |ui| {
                            if ui.add(primary_button("Run")).clicked() {
                                run = true;
                            }
                            if ui.add_enabled(running, danger_button("Stop")).clicked() {
                                stop = true;
                            }
                            if ui.compact("Save").clicked() {
                                save = true;
                            }
                        },
                    );
                });
            if clear_rb {
                self.rb_id = None;
                self.rb_name.clear();
                self.rb_script.clear();
                self.rb_msg.clear();
            }
            if let Some(rb) = load {
                self.rb_id = Some(rb.id.clone());
                self.rb_name = rb.name.clone();
                self.rb_script = rb.script.clone();
                self.rb_msg.clear();
            }
            if save {
                if self.rb_name.trim().is_empty() {
                    self.rb_msg = "Name is required.".into();
                } else {
                    let input = RunbookInput {
                        id: self.rb_id.clone(),
                        name: self.rb_name.clone(),
                        description: None,
                        script: self.rb_script.clone(),
                    };
                    match self.db.upsert_runbook(&input) {
                        Ok(rb) => {
                            self.rb_id = Some(rb.id);
                            self.rb_msg = format!("Saved {}.", rb.name);
                            self.runbooks = self.db.list_runbooks().unwrap_or_default();
                        }
                        Err(error) => self.rb_msg = format!("Could not save: {error}"),
                    }
                }
            }
            if run {
                let script = self.rb_script.clone();
                self.rb_msg = self.run_script_on_active(&script);
            }
            if stop {
                self.rb_msg = if self.stop_runner() {
                    "Stopped the running script.".into()
                } else {
                    "No script is running on this session.".into()
                };
            }
            if let Some(id) = delete {
                let _ = self.db.delete_runbook(&id);
                self.runbooks = self.db.list_runbooks().unwrap_or_default();
                self.rb_id = None;
                self.rb_name.clear();
                self.rb_script.clear();
                self.rb_msg = "Deleted.".into();
            }
            if !open {
                self.show_runbooks = false;
            }
        }

        // Broadcast targets window.
        if self.show_targets {
            let mut open = true;
            let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            egui::Window::new("Broadcast targets")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .constrain_to(ctx.content_rect())
                .default_width(320.0)
                .show(&ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.compact("All").clicked() {
                            for s in &mut self.sessions {
                                s.broadcast_selected = true;
                            }
                        }
                        if ui.compact("None").clicked() {
                            for s in &mut self.sessions {
                                s.broadcast_selected = false;
                            }
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("broadcast-targets-scroll")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for session in &mut self.sessions {
                                ui.add_enabled(
                                    !session.exited,
                                    egui::Checkbox::new(
                                        &mut session.broadcast_selected,
                                        &session.title,
                                    ),
                                );
                            }
                            if self.sessions.is_empty() {
                                empty_state(
                                    ui,
                                    "No open sessions",
                                    "Connect to devices first to mirror keystrokes.",
                                );
                            }
                        });
                });
            if !open || escape {
                self.show_targets = false;
            }
        }

        // Help / shortcuts window.
        if self.show_help {
            let mut open = true;
            let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            egui::Window::new("Keyboard shortcuts")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .vscroll(true)
                .constrain_to(ctx.content_rect())
                .max_height((ctx.content_rect().height() - 72.0).max(240.0))
                .default_width(500.0)
                .show(&ctx, |ui| {
                    egui::Grid::new("shortcuts-grid")
                        .num_columns(2)
                        .striped(true)
                        .spacing(Vec2::new(14.0, 5.0))
                        .show(ui, |ui| {
                            for (k, v) in [
                                (
                                    "Ctrl + K",
                                    "Command Palette (actions, tools, themes, devices)",
                                ),
                                ("Ctrl + T", "Search and connect"),
                                ("Ctrl + Shift + T", "New local shell"),
                                (
                                    "Ctrl + F",
                                    "Floating Find bar (Enter / Shift+Enter next/prev)",
                                ),
                                ("Ctrl + Shift + P", "Toggle command composer"),
                                (
                                    "Ctrl + Shift + S",
                                    "Toggle live Sync Input (keystroke broadcast)",
                                ),
                                (
                                    "Ctrl + Shift + O",
                                    "Keyboard Hint Picker (IPs, interfaces, URLs)",
                                ),
                                (
                                    "Ctrl + Shift + D",
                                    "Snapshot last command & open Pre/Post Diff",
                                ),
                                ("Ctrl + Shift + Y", "Copy last command block output"),
                                (
                                    "Ctrl + Shift + Up/Down",
                                    "Jump to previous / next CLI prompt",
                                ),
                                ("Ctrl + Shift + M", "Toggle HH:MM:SS timestamp gutter"),
                                ("Ctrl + Shift + B", "Show/hide devices sidebar"),
                                ("Ctrl + Shift + E", "Manage sessions"),
                                ("Ctrl + ,", "Open settings"),
                                ("Ctrl + Tab / Shift+Tab", "Next / previous tab"),
                                ("Ctrl + 1…9", "Jump to a tab"),
                                ("Ctrl + Shift + W", "Close the active tab"),
                                ("Middle-click tab", "Close that tab"),
                                ("Ctrl + = / - / 0", "Zoom in / out / reset"),
                                ("Ctrl + C", "Copy selection (or ETX if none)"),
                                ("Ctrl + Shift + C / V", "Copy / Paste"),
                                ("Ctrl + Shift + A", "Select all"),
                                ("Double / Triple click", "Select word / whole line"),
                                ("Shift + Page Up/Down", "Scroll history by a page"),
                                ("Enter / Shift+Enter", "Send / newline in Composer"),
                                ("Alt + Up / Down", "Cycle command composer history"),
                            ] {
                                let mac = cfg!(target_os = "macos");
                                let key = if mac {
                                    k.replace("Ctrl", "Cmd")
                                } else {
                                    k.to_string()
                                };
                                let description = if mac && k == "Ctrl + C" {
                                    "Copy selection"
                                } else {
                                    v
                                };
                                keycap(ui, &key);
                                ui.label(egui::RichText::new(description).color(muted()));
                                ui.end_row();
                            }
                            if cfg!(target_os = "macos") {
                                for (k, v) in [
                                    ("Ctrl + C", "Interrupt (ETX)"),
                                    ("Option + key", "Meta (ESC prefix)"),
                                ] {
                                    keycap(ui, k);
                                    ui.label(egui::RichText::new(v).color(muted()));
                                    ui.end_row();
                                }
                            }
                        });
                });
            if !open || escape {
                self.show_help = false;
            }
        }

        // Workspace window.
        if self.show_ws {
            let mut open = true;
            let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            let list = self.workspaces.clone();
            let mut restore: Option<serde_json::Value> = None;
            let mut delete: Option<String> = None;
            let mut save = false;
            egui::Window::new("Workspaces")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .constrain_to(ctx.content_rect())
                .default_width(460.0)
                .show(&ctx, |ui| {
                    ui.label(
                        egui::RichText::new(
                            "Save the current open devices and layout to restore later.",
                        )
                        .small()
                        .color(muted()),
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.ws_name)
                                .hint_text("Workspace name…")
                                .desired_width(240.0),
                        );
                        let enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ui.add(primary_button("Save current")).clicked() || enter {
                            save = true;
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt("workspaces-list-scroll")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for w in &list {
                                card_frame().show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(egui::RichText::new(&w.name).strong());
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui.add(danger_ghost_button("Delete")).clicked() {
                                                    delete = Some(w.id.clone());
                                                }
                                                if ui.compact("Restore").clicked() {
                                                    restore = Some(w.layout.clone());
                                                }
                                            },
                                        );
                                    });
                                });
                                ui.add_space(3.0);
                            }
                            if list.is_empty() {
                                empty_state(
                                    ui,
                                    "No workspaces saved yet",
                                    "Open a set of routers/servers and click Save current.",
                                );
                            }
                        });
                    if !self.ws_msg.is_empty() {
                        ui.label(egui::RichText::new(&self.ws_msg).small().color(ok()));
                    }
                });
            if save {
                self.save_workspace();
            }
            if let Some(layout) = restore {
                self.restore_workspace(&layout);
            }
            if let Some(id) = delete {
                let _ = self.db.delete_workspace(&id);
                self.workspaces = self.db.list_workspaces().unwrap_or_default();
            }
            if !open || escape {
                self.show_ws = false;
            }
        }

        // Highlight & live alert trigger rules editor.
        if self.show_hl {
            let mut open = true;
            let rules_before = self.hl_rules.clone();
            let triggers_before = self.alert_triggers.clone();
            let smart_before = self.smart_cli_highlight;
            let alerts_before = self.live_alerts_enabled;
            let mut remove: Option<usize> = None;
            let mut add = false;
            let mut remove_trig: Option<usize> = None;
            let mut add_trig = false;
            egui::Window::new("Highlight & Alert Trigger Rules")
                .open(&mut open)
                .default_width(480.0)
                .vscroll(true)
                .show(&ctx, |ui| {
                    ui.checkbox(
                        &mut self.smart_cli_highlight,
                        "Smart Network CLI coloring (BGP/OSPF/interface states, IPs, ASNs)",
                    );
                    ui.separator();
                    section_header(ui, "Custom Keyword Colors");
                    for idx in 0..self.hl_rules.len() {
                        ui.horizontal(|ui| {
                            let (kw, col, en) = &mut self.hl_rules[idx];
                            ui.checkbox(en, "");
                            ui.add(egui::TextEdit::singleline(kw).desired_width(150.0));
                            let mut c = egui::Color32::from_rgb(col[0], col[1], col[2]);
                            if ui.color_edit_button_srgba(&mut c).changed() {
                                *col = [c.r(), c.g(), c.b()];
                            }
                            if ui.compact("×").clicked() {
                                remove = Some(idx);
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.hl_new)
                                .hint_text("new keyword")
                                .desired_width(150.0),
                        );
                        let mut c = egui::Color32::from_rgb(
                            self.hl_color[0],
                            self.hl_color[1],
                            self.hl_color[2],
                        );
                        if ui.color_edit_button_srgba(&mut c).changed() {
                            self.hl_color = [c.r(), c.g(), c.b()];
                        }
                        if ui.button("Add").clicked() {
                            add = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.separator();
                    section_header(ui, "Live Background Alert Triggers");
                    ui.checkbox(
                        &mut self.live_alerts_enabled,
                        "Raise red tab alert + toast when output matches:",
                    );
                    for idx in 0..self.alert_triggers.len() {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.alert_triggers[idx])
                                    .desired_width(240.0),
                            );
                            if ui.compact("×").clicked() {
                                remove_trig = Some(idx);
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.alert_new_trigger)
                                .hint_text("new alert trigger (e.g. OSPF_ADJ_DOWN)")
                                .desired_width(240.0),
                        );
                        if ui.button("Add Trigger").clicked() {
                            add_trig = true;
                        }
                    });
                });
            if add && !self.hl_new.trim().is_empty() {
                self.hl_rules
                    .push((self.hl_new.trim().to_string(), self.hl_color, true));
                self.hl_new.clear();
            }
            if let Some(i) = remove {
                self.hl_rules.remove(i);
            }
            if add_trig && !self.alert_new_trigger.trim().is_empty() {
                self.alert_triggers
                    .push(self.alert_new_trigger.trim().to_string());
                self.alert_new_trigger.clear();
            }
            if let Some(i) = remove_trig {
                self.alert_triggers.remove(i);
            }
            if !open {
                self.show_hl = false;
            }
            if self.hl_rules != rules_before
                || self.alert_triggers != triggers_before
                || self.smart_cli_highlight != smart_before
                || self.live_alerts_enabled != alerts_before
            {
                self.save_ui_settings();
            }
        }

        // Pre/Post Maintenance Snapshot Diff window.
        let active_title = self.sessions.get(self.active).map(|s| s.title.clone());
        if let Some(act) = self.diff_window.show(&ctx, active_title.as_deref()) {
            match act {
                noc_diff::DiffUiAction::CaptureActive { last_block_only } => {
                    self.capture_snapshot_from_active(last_block_only);
                }
                noc_diff::DiffUiAction::CopyText(text) => {
                    self.copy_to_clipboard(&ctx, text);
                }
                noc_diff::DiffUiAction::SaveNote(note) => {
                    self.scratch.push(note);
                    save_scratch(&self.scratch);
                    self.show_scratch = true;
                    self.toast = Some(("Saved diff report to Scratchpad".into(), Instant::now()));
                }
            }
        }

        // Parallel Multi-Router Batch Audit window.
        let batch_act = self
            .batch_audit
            .show(&ctx, &self.devices, &self.folders, &self.commands);
        if let Some(act) = batch_act {
            match act {
                batch_audit::BatchUiAction::StartRun {
                    devices,
                    effective_command,
                } => {
                    self.start_batch_audit_run(devices, effective_command);
                }
                batch_audit::BatchUiAction::StartIntentRun { devices, intent_id } => {
                    self.start_batch_audit_intent_run(devices, intent_id);
                }
                batch_audit::BatchUiAction::CopyText(text) => {
                    self.copy_to_clipboard(&ctx, text);
                }
                batch_audit::BatchUiAction::SaveNote(note) => {
                    self.scratch.push(note);
                    save_scratch(&self.scratch);
                    self.show_scratch = true;
                    self.toast = Some(("Saved audit report to Scratchpad".into(), Instant::now()));
                }
            }
        }

        // One-Click SP Triage Pack & PE-A vs PE-B End-to-End Check.
        if let Some(act) = self.noc_triage.show(&ctx, &self.devices) {
            match act {
                noc_triage::NocTriageAction::StartRun {
                    pe_a,
                    vendor_a,
                    pe_b,
                } => {
                    self.start_noc_triage_run(*pe_a, vendor_a, pe_b.map(|b| *b));
                }
                noc_triage::NocTriageAction::CopyText(text) => {
                    self.copy_to_clipboard(&ctx, text);
                }
                noc_triage::NocTriageAction::SaveNote(note) => {
                    self.scratch.push(note);
                    save_scratch(&self.scratch);
                    self.show_scratch = true;
                    self.toast = Some(("Saved triage report to Scratchpad".into(), Instant::now()));
                }
            }
        }

        // Interactive SSH Host-Key Fingerprint Trust Modal & Known-Hosts Manager.
        if let Some(ssh_trust::TrustModalAction::TrustedAndRetry {
            reconnect_session_id,
            approved_fingerprint,
        }) = ssh_trust::show_host_key_modal(&ctx, &mut self.host_key_prompt)
        {
            if self.known_hosts_mgr.open {
                self.known_hosts_mgr.reload();
            }
            self.toast = Some((
                "Host key trusted for ~/.ssh/known_hosts".into(),
                Instant::now(),
            ));
            if let Some(sid) = reconnect_session_id {
                if let Some(idx) = self.sessions.iter().position(|s| s.id == sid) {
                    if !self.sessions[idx].exited
                        && self.sessions[idx].has_interactive_host_key_prompt()
                    {
                        let reply = match approved_fingerprint {
                            Some(fp) => format!("{fp}\r"),
                            None => "yes\r".to_string(),
                        };
                        let _ = self.sessions[idx].write(reply.as_bytes());
                        self.terminal_focus = Some(sid);
                    } else {
                        self.reconnect_at_with_approval(idx, approved_fingerprint);
                    }
                }
            }
        }
        if let Some(kh_act) = ssh_trust::show_known_hosts_manager(&ctx, &mut self.known_hosts_mgr) {
            match kh_act {
                ssh_trust::KnownHostsUiAction::ProbeHost { host, port } => {
                    self.host_key_prompt =
                        Some(ssh_trust::HostKeyPromptState::start(host, port, None));
                }
                ssh_trust::KnownHostsUiAction::CopyText(text) => {
                    self.copy_to_clipboard(&ctx, text);
                }
            }
        }

        // ~/.ssh/config one-click importer window.
        if let Some(entries) = self.ssh_config_import.show(&ctx) {
            self.import_ssh_config_entries(entries);
        }

        // NetBox Dynamic Inventory Sync window.
        let cred_names: Vec<String> = self
            .db
            .list_credentials()
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.name)
            .collect();
        if let Some(nb_act) = self.netbox_sync.show(&ctx, &cred_names) {
            match nb_act {
                netbox_sync::NetboxUiAction::SaveToken(token) => {
                    let saved_ok = if let Some(ref mut v) = self.vault {
                        v.set_secret(netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME, &token)
                            .is_ok()
                    } else {
                        opsterm_core::credential::store(
                            netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME,
                            &token,
                        )
                        .is_ok()
                    };
                    if saved_ok {
                        let _ = self.db.upsert_credential(
                            netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME,
                            None,
                            "token",
                            &["netbox".to_string()],
                        );
                        self.netbox_sync.has_saved_token = true;
                        self.netbox_sync.msg =
                            "Saved NetBox API token to secure keyring/vault.".into();
                        self.netbox_sync.error = None;
                    } else {
                        self.netbox_sync.error = Some(
                            "Could not store token in OS keyring (unlock Vault first).".into(),
                        );
                    }
                }
                netbox_sync::NetboxUiAction::FetchPreview { endpoint_url } => {
                    let token = self
                        .vault
                        .as_ref()
                        .and_then(|v| v.get_secret(netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME))
                        .or_else(|| {
                            opsterm_core::credential::resolve(
                                netbox_sync::NETBOX_TOKEN_CREDENTIAL_NAME,
                            )
                            .ok()
                        });
                    if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
                        let grp = self.netbox_sync.group_by;
                        self.save_ui_settings();
                        self.netbox_sync.pending = background::Task::spawn(move || {
                            netbox_sync::fetch_netbox_devices(&endpoint_url, &tok, grp)
                        })
                        .ok();
                    } else {
                        self.netbox_sync.error = Some(
                            "Paste your NetBox API token and click 'Save Token' first (or unlock Vault)."
                                .into(),
                        );
                    }
                }
                netbox_sync::NetboxUiAction::ApplyImport {
                    devices,
                    default_username,
                    credential_ref,
                } => {
                    self.sync_netbox_devices(devices, default_username, credential_ref);
                }
            }
        }

        self.tab_rename_window(&ctx);
        self.folder_windows(&ctx);
        self.update_window(&ctx);
        if !close_drawn_early {
            self.confirm_close(&ctx);
        }
        if !self.close_input_blocked && !self.close_confirmation.active() {
            self.close_confirmation.remember_background_focus(&ctx);
        }
    }

    fn tab_rename_window(&mut self, ctx: &egui::Context) {
        let Some(mut rename) = self.tab_rename.take() else {
            return;
        };
        let mut open = true;
        let mut commit = false;
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Window::new("Rename tab")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .constrain_to(ctx.content_rect())
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(340.0)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("Tab name").small().color(muted()));
                let response = ui.add(
                    egui::TextEdit::singleline(&mut rename.value)
                        .hint_text("Terminal title")
                        .desired_width(f32::INFINITY),
                );
                if rename.focus {
                    response.request_focus();
                    rename.focus = false;
                }
                let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                let can_save = !rename.value.trim().is_empty();
                dialog_footer(
                    ui,
                    |_ui| {},
                    |ui| {
                        if ui.add_enabled(can_save, primary_button("Rename")).clicked()
                            || (enter && can_save)
                        {
                            commit = true;
                        }
                        if ui.compact("Cancel").clicked() {
                            cancel = true;
                        }
                    },
                );
            });
        if commit && self.rename_tab(rename.id, &rename.value) {
            self.flash = format!("renamed tab to {}", rename.value.trim());
        } else if open && !cancel {
            rename.focus = false;
            self.tab_rename = Some(rename);
        }
    }

    fn folder_windows(&mut self, ctx: &egui::Context) {
        let parent_label = self
            .folder_editor
            .as_ref()
            .and_then(|editor| editor.parent_id.as_ref())
            .and_then(|id| self.folders.iter().find(|folder| &folder.id == id))
            .map(|folder| folder.name.clone());
        let mut save = false;
        let mut cancel = false;
        if let Some(editor) = self.folder_editor.as_mut() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
            let title = if editor.id.is_some() {
                "Rename folder"
            } else {
                "New folder"
            };
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .constrain_to(ctx.content_rect())
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .default_width(340.0)
                .show(ctx, |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "Parent: {}",
                            parent_label.as_deref().unwrap_or("top level")
                        ))
                        .small()
                        .color(muted()),
                    );
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut editor.name)
                            .hint_text("folder name")
                            .desired_width(f32::INFINITY),
                    );
                    let can_save = !editor.name.trim().is_empty();
                    if response.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && can_save
                    {
                        save = true;
                    }
                    if let Some(error) = &editor.error {
                        ui.label(egui::RichText::new(error).small().color(danger()));
                    }
                    dialog_footer(
                        ui,
                        |_ui| {},
                        |ui| {
                            if ui.add_enabled(can_save, primary_button("Save")).clicked() {
                                save = true;
                            }
                            if ui.compact("Cancel").clicked() {
                                cancel = true;
                            }
                        },
                    );
                });
        }
        if save {
            self.commit_folder();
        }
        if cancel {
            self.folder_editor = None;
        }

        if let Some(folder) = self.folder_delete.clone() {
            let mut open = true;
            let mut delete = false;
            let mut cancel_delete = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            egui::Window::new("Delete folder")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .constrain_to(ctx.content_rect())
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .default_width(360.0)
                .show(ctx, |ui| {
                    ui.label(egui::RichText::new(format!("Delete “{}”?", folder.name)).strong());
                    ui.label(
                        egui::RichText::new(
                            "Subfolders are deleted too. Devices inside them are kept and moved to No folder.",
                        )
                        .small()
                        .color(muted()),
                    );
                    dialog_footer(
                        ui,
                        |_ui| {},
                        |ui| {
                            if ui.add(danger_button("Delete")).clicked() {
                                delete = true;
                            }
                            if ui.compact("Cancel").clicked() {
                                cancel_delete = true;
                            }
                        },
                    );
                });
            if delete {
                self.delete_confirmed_folder();
            } else if cancel_delete || !open {
                self.folder_delete = None;
            }
        }

        if let Some(device) = self.device_delete.clone() {
            let mut open = true;
            let mut delete = false;
            let mut cancel_delete = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            egui::Window::new("Delete device")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .constrain_to(ctx.content_rect())
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .default_width(360.0)
                .show(ctx, |ui| {
                    ui.label(egui::RichText::new(format!("Delete “{}”?", device.name)).strong());
                    ui.label(
                        egui::RichText::new(format!(
                            "{}:{}. Open terminals stay open, but the saved device is removed.",
                            device.host, device.port
                        ))
                        .small()
                        .color(muted()),
                    );
                    dialog_footer(
                        ui,
                        |_ui| {},
                        |ui| {
                            if ui.add(danger_button("Delete")).clicked() {
                                delete = true;
                            }
                            if ui.compact("Cancel").clicked() {
                                cancel_delete = true;
                            }
                        },
                    );
                });
            if delete {
                self.delete_confirmed_device();
            } else if cancel_delete || !open {
                self.device_delete = None;
            }
        }

        self.command_library_window(ctx);
        self.network_toolbox_window(ctx);
        self.logs_viewer_window(ctx);
        self.restore_backup_window(ctx);
        self.settings_window(ctx);
        self.credentials_window(ctx);
        self.credential_delete_dialog(ctx);
        self.vault_prompt_dialog(ctx);
        self.export_backup_window(ctx);
        self.folder_picker_window(ctx);
        self.connect_palette(ctx);
        self.command_palette_window(ctx);
        self.template_prompt_window(ctx);
        self.risk_confirm_window(ctx);
        self.paste_confirm_window(ctx);
        self.draw_toast(ctx);
        if ctx.input(|i| i.is_scrolling()) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn update_window(&mut self, ctx: &egui::Context) {
        if !self.updater.show {
            return;
        }
        let mut open = true;
        let mut save = false;
        let mut check = false;
        let mut install = false;
        let mut restart_now = false;
        let risky_sessions = self.risky_session_count();
        let updater = &mut self.updater;
        egui::Window::new("Software update")
            .open(&mut open)
            .resizable(false)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.label(format!("OpsTerm v{}", update::CURRENT_VERSION));
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Update manifest URL")
                        .small()
                        .color(muted()),
                );
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut updater.manifest_url)
                            .desired_width(330.0)
                            .hint_text("https://… or file:///path/manifest.json"),
                    );
                    if ui.button("Save").clicked() {
                        save = true;
                    }
                    if ui
                        .add_enabled(!updater.busy(), egui::Button::new("Check now"))
                        .clicked()
                    {
                        check = true;
                    }
                });
                if ui
                    .checkbox(&mut updater.auto_check, "Check automatically on startup")
                    .changed()
                {
                    save = true;
                }
                if !updater.configured() {
                    ui.label(
                        egui::RichText::new("Set a manifest URL to enable update checks.")
                            .small()
                            .color(muted()),
                    );
                }
                ui.separator();
                if updater.checking {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking for updates…");
                    });
                }
                if updater.installing {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Downloading and verifying…");
                    });
                }
                if !updater.message.is_empty() {
                    ui.label(egui::RichText::new(&updater.message).color(ok()));
                }
                if let Some(error) = &updater.error {
                    ui.label(
                        egui::RichText::new(error).color(egui::Color32::from_rgb(224, 108, 117)),
                    );
                }
                if let Some(available) = &updater.available {
                    ui.add_space(6.0);
                    let title = if updater.installed.is_some() {
                        format!("Version {} is installed", available.version)
                    } else if available.rebuilt {
                        format!("New build of v{} is available", available.version)
                    } else {
                        format!("Version {} is available", available.version)
                    };
                    ui.label(egui::RichText::new(title).strong().color(text_c()));
                    if updater.installed.is_none() {
                        ui.label(
                            egui::RichText::new(format!(
                                "Download size: {:.1} MiB",
                                available.asset.size as f64 / 1_048_576.0
                            ))
                            .small()
                            .color(muted()),
                        );
                    }
                    if !available.notes.trim().is_empty() {
                        egui::ScrollArea::vertical()
                            .max_height(140.0)
                            .show(ui, |ui| {
                                ui.label(&available.notes);
                            });
                    }
                    if updater.installed.is_some() {
                        if ui.button("Restart now").clicked() {
                            restart_now = true;
                        }
                    } else if ui
                        .add_enabled(!updater.busy(), egui::Button::new("Install update"))
                        .clicked()
                    {
                        install = true;
                    }
                }
                if let Some(path) = &updater.installed {
                    ui.label(
                        egui::RichText::new(format!("Installed at {}", path.display()))
                            .small()
                            .color(muted()),
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Updates are verified with Ed25519 before installation.")
                        .small()
                        .color(muted()),
                );
            });
        if save {
            updater.save_config();
        }
        if check {
            updater.start_check(true);
        }
        if install {
            updater.start_install();
        }
        if restart_now {
            if let Some(path) = updater.installed.clone() {
                if risky_sessions > 0 {
                    self.close_confirmation
                        .request(close_confirmation::Target::Restart {
                            path,
                            sessions: risky_sessions,
                        });
                    close_confirmation::discard_background_keyboard(ctx);
                } else {
                    match update::restart(&path) {
                        Ok(()) => std::process::exit(0),
                        Err(error) => updater.error = Some(error),
                    }
                }
            }
        }
        if !open {
            updater.show = false;
        }
    }
}

impl App {
    fn mark_ui_stage(&self, stage: responsiveness::Stage) {
        if let Some(monitor) = &self.ui_watchdog {
            monitor.mark(stage);
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        self.mark_ui_stage(responsiveness::Stage::Input);
        if let Some(monitor) = &self.ui_watchdog {
            monitor.minimized(
                input
                    .viewports
                    .get(&input.viewport_id)
                    .and_then(|v| v.minimized)
                    .unwrap_or(false),
            );
        }
        // Driver limits (often 16K) needlessly widen the CPU and GPU font atlas.
        // This changes packing, not glyph size, antialiasing or font quality.
        input.max_texture_side = Some(input.max_texture_side.unwrap_or(2048).min(2048));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
        self.mark_ui_stage(responsiveness::Stage::NativeLoop);
    }
}

fn chrono_like_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("{now}")
}

fn scratch_path() -> std::path::PathBuf {
    data_dir().join("scratchpad.json")
}

fn load_scratch() -> Vec<String> {
    std::fs::read_to_string(scratch_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_scratch(notes: &[String]) {
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(text) = serde_json::to_string_pretty(notes) {
        let _ = std::fs::write(scratch_path(), text);
    }
}

fn data_dir() -> std::path::PathBuf {
    opsterm_core::platform::data_dir().join("org.opsterm.app")
}

fn main() -> eframe::Result<()> {
    #[cfg(target_os = "linux")]
    std::env::set_var("MALLOC_ARENA_MAX", "2");
    distribution::initialize();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if let Some(code) = update::cli(&args) {
        std::process::exit(code);
    }
    let launch = match startup::parse(&args) {
        Ok(startup::Launch::Help) => {
            print!("{}", startup::HELP);
            return Ok(());
        }
        Ok(startup::Launch::Version) => {
            println!("OpsTerm v{}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Ok(launch) => launch,
        Err(error) => {
            eprintln!("OpsTerm: {error}");
            std::process::exit(2);
        }
    };
    let backend = display_backend::parse(std::env::var("OPSTERM_DISPLAY_BACKEND").ok().as_deref())
        .unwrap_or_else(|error| {
            eprintln!("OpsTerm: {error}");
            std::process::exit(2);
        });
    // A GNS3 console launch reuses the running window when one is listening,
    // so connecting to a node adds a tab instead of opening another window.
    let console_request = match &launch {
        startup::Launch::Telnet { spec, title } => Some(single_instance::ConsoleRequest {
            host: spec.host.clone(),
            port: spec.port,
            title: title.clone(),
        }),
        _ => None,
    };
    if let Some(request) = &console_request {
        if single_instance::forward(request) {
            return Ok(());
        }
    }
    let window_title = match &launch {
        startup::Launch::Telnet { title, .. } => format!("{title} — OpsTerm"),
        _ => "OpsTerm".into(),
    };
    let db = Database::open(&data_dir().join("opsterm.db")).expect("open database");
    let mut app = App::new(db);
    let remote_wake = repaint::Wake::default();
    let remote_rx = single_instance::listen(remote_wake.clone());
    if remote_rx.is_none() {
        // Another instance won the socket during startup; hand this console to
        // it instead of opening an unnecessary window.
        if let Some(request) = &console_request {
            if single_instance::forward(request) {
                return Ok(());
            }
        }
    }
    app.remote_consoles = remote_rx;
    app.remote_wake = remote_wake;
    match launch {
        startup::Launch::Telnet { spec, title } => app.open_telnet_console(spec, title),
        _ => app.new_local(),
    }
    #[allow(unused_mut)]
    let mut options = native_options(window_title);
    #[cfg(target_os = "linux")]
    match backend {
        display_backend::Backend::Auto => {}
        display_backend::Backend::X11 => {
            options.event_loop_builder = Some(Box::new(|builder| {
                use winit::platform::x11::EventLoopBuilderExtX11;
                builder.with_x11();
            }));
        }
        display_backend::Backend::Wayland => {
            options.event_loop_builder = Some(Box::new(|builder| {
                use winit::platform::wayland::EventLoopBuilderExtWayland;
                builder.with_wayland();
            }));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = backend;
    let result = eframe::run_native(
        "OpsTerm",
        options,
        Box::new(|cc| {
            app.ui_watchdog = responsiveness::Monitor::start(data_dir().join("diagnostics")).ok();
            app.install_selected_fonts(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    );
    single_instance::clear();
    result
}

/// Window/renderer options.
///
/// vsync is disabled on purpose: with swap interval 1, Mesa's Wayland EGL
/// `eglSwapBuffers` blocks the main thread in `poll()` until the compositor
/// delivers a frame callback. GNOME withholds frame callbacks for hidden or
/// occluded windows, so the UI thread could not answer the compositor ping and
/// GNOME showed "OpsTerm is not responding". Repaints are already demand-driven
/// and capped by `request_repaint_after`, so vsync buys nothing here.
fn native_options(window_title: String) -> eframe::NativeOptions {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([760.0, 500.0])
            .with_title(window_title),
        ..Default::default()
    };
    options.glow_options.vsync = false;
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_never_blocks_on_compositor_frame_callbacks() {
        let options = native_options("OpsTerm".into());
        assert!(!options.glow_options.vsync);
    }
    use std::sync::atomic::AtomicUsize;

    struct TestProvider {
        reader: Mutex<Option<Box<dyn Read + Send>>>,
        writes: Arc<Mutex<Vec<u8>>>,
        alive: Arc<AtomicBool>,
    }

    impl ConnectionProvider for TestProvider {
        fn write(&self, bytes: &[u8]) -> opsterm_core::error::AppResult<()> {
            self.writes.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }
        fn resize(&self, _: TerminalDimensions) -> opsterm_core::error::AppResult<()> {
            Ok(())
        }
        fn kill(&self) -> opsterm_core::error::AppResult<()> {
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
        fn take_reader(&self) -> opsterm_core::error::AppResult<Box<dyn Read + Send>> {
            Ok(self.reader.lock().unwrap().take().unwrap())
        }
        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }
    }

    fn test_app() -> App {
        let mut app = App::new(Database::open_in_memory().unwrap());
        for s in &app.sessions {
            let _ = s.provider.kill();
        }
        app.sessions.clear();
        app.vault_prompt = false;
        app.active = 0;
        app
    }

    #[test]
    fn custom_fonts_keep_default_glyph_fallbacks() {
        let mut defs = egui::FontDefinitions::empty();
        defs.families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .push("ot-sans".to_owned());
        append_default_fonts(&mut defs);

        let proportional = &defs.families[&egui::FontFamily::Proportional];
        assert_eq!(proportional.first().map(String::as_str), Some("ot-sans"));
        assert!(proportional.iter().any(|name| name == "emoji-icon-font"));
        assert!(defs.font_data.contains_key("emoji-icon-font"));

        let monospace = &defs.families[&egui::FontFamily::Monospace];
        assert!(monospace.iter().any(|name| name == "Hack"));
    }

    #[test]
    fn backup_export_validates_the_password_before_writing() {
        let mut app = test_app();
        app.export_include_secrets = false;
        app.export_password = "short".into();
        app.export_confirm = "short".into();
        app.export_backup();
        assert!(app
            .export_error
            .as_deref()
            .is_some_and(|error| error.contains("8 characters")));

        app.export_password = "correct horse battery".into();
        app.export_confirm = "different password".into();
        app.export_backup();
        assert!(app
            .export_error
            .as_deref()
            .is_some_and(|error| error.contains("does not match")));
    }

    fn test_session(reader: impl Read + Send + 'static) -> (Session, Arc<Mutex<Vec<u8>>>) {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let p = TestProvider {
            reader: Mutex::new(Some(Box::new(reader))),
            writes: writes.clone(),
            alive: Arc::new(AtomicBool::new(true)),
        };
        (
            Session::new("test".into(), Box::new(p), 80, 24, None, Origin::Local),
            writes,
        )
    }

    #[test]
    fn gns3_startup_opens_only_named_telnet_tab_without_inventory_credentials() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut app = test_app();
        app.vault_prompt = true;
        app.open_telnet_console(
            TelnetSpec {
                host: "127.0.0.1".into(),
                port,
                username: None,
                term: Some("xterm-256color".into()),
                password: None,
            },
            "GNS3 R1".into(),
        );
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].title, "GNS3 R1");
        assert!(!app.vault_prompt);
        assert!(matches!(&app.sessions[0].origin, Origin::Telnet(spec) if spec.port == port));
        assert_eq!(app.db.list_sessions().unwrap().len(), 0);
    }

    #[test]
    fn broadcast_selection_follows_device_after_reorder() {
        let mut app = test_app();
        let (a, wa) = test_session(std::io::empty());
        let (b, wb) = test_session(std::io::empty());
        app.sessions.extend([a, b]);
        app.broadcast = true;
        app.sessions[0].broadcast_selected = true;
        app.sessions[1].broadcast_selected = false;
        app.move_tab(0, 1);
        app.command = "show version".into();
        app.send_command(true);
        assert_eq!(&*wa.lock().unwrap(), b"show version\r");
        assert!(wb.lock().unwrap().is_empty());
    }

    #[test]
    fn command_buttons_respect_broadcast_targets() {
        let mut app = test_app();
        let (a, wa) = test_session(std::io::empty());
        let (b, wb) = test_session(std::io::empty());
        app.sessions.extend([a, b]);
        app.broadcast = true;
        app.sessions[0].broadcast_selected = true;
        app.sessions[1].broadcast_selected = false;
        app.send_raw("show version");
        assert_eq!(&*wa.lock().unwrap(), b"show version\r");
        assert!(wb.lock().unwrap().is_empty());
    }

    #[test]
    fn drag_selection_starts_at_the_press_point_and_updates_live() {
        let mut app = test_app();
        let (session, _) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let start = Pos2::new(430.0, 250.0);
        let _ = ctx.run_ui(
            input(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| app.show(ui),
        );
        let anchor = app.sessions[0].sel_anchor.expect("anchor at press point");
        assert!(app.sessions[0].selecting, "drag selection starts on press");
        let end = Pos2::new(620.0, 250.0);
        let _ = ctx.run_ui(input(vec![egui::Event::PointerMoved(end)]), |ui| {
            app.show(ui)
        });
        assert_ne!(
            app.sessions[0].sel_head,
            Some(anchor),
            "selection must follow the pointer before the drag threshold"
        );
        let _ = ctx.run_ui(
            input(vec![egui::Event::PointerButton {
                pos: end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| app.show(ui),
        );
        assert!(!app.sessions[0].selecting);
        assert!(app.sessions[0].selection().is_some());
    }

    fn drag_selection_across_viewport_edge(upward: bool) {
        let mut app = test_app();
        let (session, _) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let session = &mut app.sessions[0];
        for line in 0..200 {
            session.processor.advance(
                &mut session.term,
                format!("history-{line:03}\r\n").as_bytes(),
            );
        }
        if !upward {
            session
                .term
                .scroll_display(alacritty_terminal::grid::Scroll::Delta(30));
        }
        let initial_offset = session.term.grid().display_offset();
        let start = Pos2::new(430.0, 250.0);
        let _ = ctx.run_ui(
            input(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| app.show(ui),
        );
        let anchor = app.sessions[0].sel_anchor.unwrap();
        let edge = Pos2::new(430.0, if upward { 40.0 } else { 499.0 });
        let _ = ctx.run_ui(input(vec![egui::Event::PointerMoved(edge)]), |ui| {
            app.show(ui)
        });
        let after_drag = app.sessions[0].term.grid().display_offset();
        if upward {
            assert!(
                after_drag > initial_offset,
                "dragging above viewport must reveal older history"
            );
        } else {
            assert!(
                after_drag < initial_offset,
                "dragging below viewport must return toward live output"
            );
        }
        // A held pointer must keep scrolling even without another movement event.
        app.sessions[0].sel_scroll_at = Some(Instant::now() - Duration::from_millis(60));
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let after_hold = app.sessions[0].term.grid().display_offset();
        assert_ne!(
            after_hold, after_drag,
            "held selection must continue scrolling"
        );
        assert_eq!(app.sessions[0].sel_anchor, Some(anchor));
        assert_ne!(app.sessions[0].sel_head, Some(anchor));
        assert!(!app.sessions[0].selection_text().is_empty());
    }

    #[test]
    fn drag_selection_above_viewport_scrolls_into_history() {
        drag_selection_across_viewport_edge(true);
    }

    #[test]
    fn drag_selection_below_viewport_scrolls_toward_live_output() {
        drag_selection_across_viewport_edge(false);
    }

    #[test]
    fn word_selection_expands_to_the_whole_token() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, b"ip route 10.10.42.1/24\r\n");
        session.sel_mode = SelMode::Word;
        session.sel_anchor = Some(Point::new(Line(0), Column(12)));
        session.sel_head = session.sel_anchor;
        assert_eq!(session.selection_text(), "10.10.42.1/24");
    }

    #[test]
    fn reversed_drag_normalizes_the_selection() {
        let (mut session, _) = test_session(std::io::empty());
        session.sel_mode = SelMode::Char;
        session.sel_anchor = Some(Point::new(Line(1), Column(5)));
        session.sel_head = Some(Point::new(Line(0), Column(2)));
        let (start, end) = session.selection().expect("selection");
        assert_eq!((start.line.0, start.column.0), (0, 2));
        assert_eq!((end.line.0, end.column.0), (1, 5));
    }

    #[test]
    fn line_selection_covers_the_whole_row() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, b"hostname core-1\r\n");
        session.sel_mode = SelMode::Line;
        session.sel_anchor = Some(Point::new(Line(0), Column(3)));
        session.sel_head = session.sel_anchor;
        let (start, end) = session.selection().expect("selection");
        assert_eq!(start.column.0, 0);
        assert_eq!(end.column.0, session.cols - 1);
        assert!(session.selection_text().starts_with("hostname core-1"));
    }

    #[test]
    fn device_backspace_override_is_respected() {
        let (mut session, _) = test_session(std::io::empty());
        session.backspace = 0x08;
        assert_eq!(
            session.key_bytes(egui::Key::Backspace, egui::Modifiers::NONE),
            Some(vec![0x08])
        );
    }

    #[test]
    fn ctrl_c_copy_event_without_selection_interrupts_the_terminal() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events, modifiers| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            modifiers,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![], egui::Modifiers::NONE), |ui| app.show(ui));
        let pos = Pos2::new(450.0, 250.0);
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    egui::Modifiers::NONE,
                ),
                |ui| app.show(ui),
            );
        }
        assert!(ctx.memory(|m| m.focused().is_some()));
        let _ = ctx.run_ui(
            input(vec![egui::Event::Copy], egui::Modifiers::CTRL),
            |ui| app.show(ui),
        );
        assert_eq!(&*writes.lock().unwrap(), &[0x03]);
        writes.lock().unwrap().clear();
        // Native backends can batch release of C and Ctrl into one frame.
        let _ = ctx.run_ui(
            input(
                vec![
                    egui::Event::Copy,
                    egui::Event::Key {
                        key: egui::Key::C,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers: egui::Modifiers::CTRL,
                    },
                ],
                egui::Modifiers::NONE,
            ),
            |ui| app.show(ui),
        );
        assert_eq!(
            &*writes.lock().unwrap(),
            &[0x03],
            "quick Ctrl+C lost its event modifiers"
        );
        writes.lock().unwrap().clear();
        let _ = ctx.run_ui(
            input(
                vec![
                    egui::Event::Copy,
                    egui::Event::Key {
                        key: egui::Key::ControlLeft,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers: egui::Modifiers::CTRL,
                    },
                ],
                egui::Modifiers::NONE,
            ),
            |ui| app.show(ui),
        );
        assert_eq!(
            &*writes.lock().unwrap(),
            &[0x03],
            "native Copy plus Ctrl release lost its modifiers"
        );
        writes.lock().unwrap().clear();
        app.sessions[0].sel_anchor = Some(Point::new(Line(0), Column(0)));
        app.sessions[0].sel_head = Some(Point::new(Line(0), Column(1)));
        let _ = ctx.run_ui(
            input(vec![egui::Event::Copy], egui::Modifiers::CTRL),
            |ui| app.show(ui),
        );
        assert!(
            writes.lock().unwrap().is_empty(),
            "copying selection must not interrupt"
        );
        app.sessions[0].sel_anchor = None;
        app.sessions[0].sel_head = None;
        let modifiers = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![egui::Event::Copy], modifiers), |ui| app.show(ui));
        assert!(
            writes.lock().unwrap().is_empty(),
            "Ctrl+Shift+C must only copy"
        );
        let _ = ctx.run_ui(
            input(
                vec![
                    egui::Event::Copy,
                    egui::Event::Key {
                        key: egui::Key::C,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers,
                    },
                ],
                egui::Modifiers::NONE,
            ),
            |ui| app.show(ui),
        );
        assert!(
            writes.lock().unwrap().is_empty(),
            "quick Ctrl+Shift+C must not interrupt"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nano_control_keys_and_quick_ctrl_v_reach_the_terminal() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events, modifiers| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            modifiers,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![], egui::Modifiers::NONE), |ui| app.show(ui));
        let pos = Pos2::new(450.0, 250.0);
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    egui::Modifiers::NONE,
                ),
                |ui| app.show(ui),
            );
        }
        let _ = ctx.run_ui(
            input(
                vec![egui::Event::Key {
                    key: egui::Key::O,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::CTRL,
                }],
                egui::Modifiers::CTRL,
            ),
            |ui| app.show(ui),
        );
        assert_eq!(
            &*writes.lock().unwrap(),
            &[0x0f],
            "nano write-out (Ctrl+O) must reach the terminal"
        );
        writes.lock().unwrap().clear();
        let _ = ctx.run_ui(
            input(
                vec![
                    egui::Event::Paste("clipboard text".into()),
                    egui::Event::Key {
                        key: egui::Key::V,
                        physical_key: None,
                        pressed: false,
                        repeat: false,
                        modifiers: egui::Modifiers::CTRL,
                    },
                ],
                egui::Modifiers::NONE,
            ),
            |ui| app.show(ui),
        );
        assert_eq!(
            &*writes.lock().unwrap(),
            &[0x16],
            "Ctrl+V must page down in nano instead of pasting"
        );
    }

    #[test]
    fn tab_and_arrows_stay_with_the_focused_terminal() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let pos = Pos2::new(450.0, 250.0);
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]),
                |ui| app.show(ui),
            );
        }
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let focused = ctx.memory(|memory| memory.focused());
        assert!(focused.is_some(), "terminal should have keyboard focus");
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = ctx.run_ui(
            input(vec![key(egui::Key::Tab), key(egui::Key::ArrowDown)]),
            |ui| app.show(ui),
        );
        assert_eq!(ctx.memory(|memory| memory.focused()), focused);
        assert_eq!(&*writes.lock().unwrap(), b"\t\x1b[B");
    }

    #[test]
    fn unsent_command_is_preserved_without_a_target() {
        let mut app = test_app();
        app.command = "show version".into();
        app.send_command(true);
        assert_eq!(app.command, "show version");
    }

    #[test]
    fn closing_an_earlier_tab_keeps_active_device_and_broadcast_selection() {
        let mut app = test_app();
        let (a, _) = test_session(std::io::empty());
        let (b, wb) = test_session(std::io::empty());
        let (c, wc) = test_session(std::io::empty());
        app.sessions.extend([a, b, c]);
        app.active = 1;
        let active_id = app.sessions[1].id;
        app.sessions[0].broadcast_selected = false;
        app.sessions[2].broadcast_selected = false;
        app.close_tab(0);
        assert_eq!(app.sessions[app.active].id, active_id);
        app.broadcast = true;
        app.send_raw("show version");
        assert_eq!(&*wb.lock().unwrap(), b"show version\r");
        assert!(wc.lock().unwrap().is_empty());
    }

    #[test]
    fn moving_a_background_tab_keeps_active_device() {
        let mut app = test_app();
        for _ in 0..3 {
            app.sessions.push(test_session(std::io::empty()).0);
        }
        app.active = 1;
        let active_id = app.sessions[1].id;
        app.move_tab(0, 2);
        assert_eq!(app.sessions[app.active].id, active_id);
        app.move_tab(2, 0);
        assert_eq!(app.sessions[app.active].id, active_id);
    }

    #[test]
    fn cycle_tab_wraps_in_both_directions() {
        let mut app = test_app();
        for _ in 0..3 {
            app.sessions.push(test_session(std::io::empty()).0);
        }
        let ids: Vec<u64> = app.sessions.iter().map(|s| s.id).collect();
        app.active = 0;
        app.cycle_tab(true);
        assert_eq!(app.sessions[app.active].id, ids[1]);
        app.cycle_tab(true);
        assert_eq!(app.sessions[app.active].id, ids[2]);
        app.cycle_tab(true);
        assert_eq!(app.sessions[app.active].id, ids[0]);
        app.cycle_tab(false);
        assert_eq!(app.sessions[app.active].id, ids[2]);
        assert_eq!(app.terminal_focus, Some(ids[2]));
    }

    #[test]
    fn tab_number_shortcuts_ignore_missing_tabs() {
        let mut app = test_app();
        for _ in 0..2 {
            app.sessions.push(test_session(std::io::empty()).0);
        }
        app.active = 0;
        app.activate_tab_number(1);
        assert_eq!(app.active, 1);
        app.activate_tab_number(8);
        assert_eq!(app.active, 1);
    }

    #[test]
    fn close_other_tabs_keeps_the_chosen_tab_by_identity() {
        let mut app = test_app();
        for _ in 0..3 {
            app.sessions.push(idle_test_session());
        }
        app.active = 0;
        let keep = app.sessions[1].id;
        app.close_other_tabs(1);
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].id, keep);
        assert_eq!(app.sessions[app.active].id, keep);
        assert!(!app.close_confirmation.active());
    }

    #[test]
    fn close_tabs_to_right_keeps_live_sessions() {
        let mut app = test_app();
        app.sessions.push(idle_test_session());
        let mut live = test_session(std::io::empty()).0;
        live.origin = Origin::Telnet(TelnetSpec {
            host: "127.0.0.1".into(),
            port: 23,
            username: None,
            term: None,
            password: None,
        });
        app.sessions.push(live);
        app.sessions.push(idle_test_session());
        app.close_tabs_to_right(0);
        assert_eq!(app.sessions.len(), 2);
        assert!(matches!(app.sessions[1].origin, Origin::Telnet(_)));
        assert!(app.flash.contains("live session"));
    }

    fn hold_connection_workers(app: &mut App) -> Vec<Sender<()>> {
        let mut releases = Vec::new();
        for _ in 0..connections::MAX_WORKERS {
            let (release, wait) = channel();
            releases.push(release);
            app.pending_connections.push(connections::Pending {
                request: connections::Request {
                    title: "busy worker".into(),
                    origin: Origin::Local,
                    saved: None,
                    secret: None,
                    approved_host_key_fp: None,
                    target: None,
                    dims: TerminalDimensions { cols: 80, rows: 24 },
                },
                task: background::Task::spawn(move || {
                    let _ = wait.recv();
                    Err("controlled test completion".into())
                })
                .unwrap(),
            });
        }
        releases
    }

    #[test]
    fn device_click_opens_its_tab_before_a_worker_is_available() {
        let mut app = test_app();
        let _release = hold_connection_workers(&mut app);
        let saved = saved_ssh(&app.db, "immediate", None);
        let start = Instant::now();
        app.open_saved(&saved);
        assert!(start.elapsed() < Duration::from_millis(50));
        assert_eq!(
            app.sessions.len(),
            1,
            "clicked device must get its tab immediately"
        );
        assert_eq!(
            app.sessions[app.active].saved_id.as_deref(),
            Some(saved.id.as_str())
        );
        assert_eq!(app.queued_connections.len(), 1);
    }

    #[test]
    fn repeated_device_click_focuses_the_existing_tab_without_another_connection() {
        let mut app = test_app();
        let _release = hold_connection_workers(&mut app);
        let a = saved_ssh(&app.db, "A", None);
        let b = saved_ssh(&app.db, "B", None);
        app.open_saved(&a);
        app.open_saved(&b);
        app.open_saved(&a);
        assert_eq!(app.sessions.len(), 2);
        assert_eq!(
            app.sessions[app.active].saved_id.as_deref(),
            Some(a.id.as_str())
        );
        assert_eq!(app.queued_connections.len(), 2);
    }

    #[test]
    fn selecting_a_device_allows_typing_without_an_extra_terminal_click() {
        let mut app = test_app();
        app.fonts_ready = true;
        let saved = saved_ssh(&app.db, "Keyboard device", None);
        app.refresh_devices();
        app.sessions.push(test_session(std::io::empty()).0);
        let (mut device, writes) = test_session(std::io::empty());
        device.saved_id = Some(saved.id);
        app.sessions.push(device);
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let pos = Pos2::new(45.0, 208.0);
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]),
                |ui| app.show(ui),
            );
        }
        assert_eq!(app.active, 1);
        let _ = ctx.run_ui(input(vec![egui::Event::Text("login-test".into())]), |ui| {
            app.show(ui)
        });
        assert_eq!(&*writes.lock().unwrap(), b"login-test");
    }

    #[test]
    fn missing_saved_password_is_reported_before_a_telnet_socket_is_opened() {
        let mut app = test_app();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut saved = saved_ssh(&app.db, "Missing credential", None);
        saved.protocol = "telnet".into();
        saved.port = listener.local_addr().unwrap().port();
        saved.username = Some("test-user".into());
        saved.credential_ref = Some(format!("absent-{}-{}", std::process::id(), saved.id));
        app.open_saved(&saved);
        poll_until_connections_finish(&mut app);
        assert!(
            listener.accept().is_err(),
            "must not open a passwordless connection after keyring failure"
        );
        assert!(app.sessions[0].connection_error.is_some());
        assert!(app.sessions[0].exited);
    }

    #[test]
    fn local_sessions_do_not_require_an_unrelated_saved_password() {
        let mut app = test_app();
        let mut saved = saved_ssh(&app.db, "Local fixture", None);
        saved.protocol = "local".into();
        saved.credential_ref = Some(format!("absent-{}-{}", std::process::id(), saved.id));
        app.open_saved(&saved);
        poll_until_connections_finish(&mut app);
        assert!(app.sessions[0].connection_error.is_none());
        assert!(!app.sessions[0].opening);
    }

    #[test]
    fn completing_an_open_does_not_steal_focus_or_change_its_tab_id() {
        let mut app = test_app();
        let _release = hold_connection_workers(&mut app);
        let a = saved_ssh(&app.db, "A", None);
        let b = saved_ssh(&app.db, "B", None);
        app.open_saved(&a);
        let target = app.sessions[0].id;
        app.open_saved(&b);
        let active = app.sessions[app.active].id;
        let request = app.queued_connections.pop_front().unwrap().request;
        app.pending_connections.push(connections::Pending {
            request,
            task: background::Task::spawn(|| {
                Ok(connections::OpenedProvider(
                    Some(Box::new(TestProvider {
                        reader: Mutex::new(Some(Box::new(std::io::empty()))),
                        writes: Arc::new(Mutex::new(Vec::new())),
                        alive: Arc::new(AtomicBool::new(true)),
                    })),
                    None,
                ))
            })
            .unwrap(),
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while app.sessions[0].opening {
            app.poll_connections();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(app.sessions[0].id, target);
        assert_eq!(app.sessions[app.active].id, active);
        assert_eq!(app.sessions.len(), 2);
    }

    #[test]
    fn idle_workspace_does_not_schedule_sixty_frames_per_second() {
        let mut app = test_app();
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let mut delay = Duration::ZERO;
        for frame in 0..8 {
            let output = ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64 * 2.0),
                    ..Default::default()
                },
                |ui| app.show(ui),
            );
            delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        }
        assert!(
            delay >= Duration::from_millis(250),
            "idle repaint interval: {delay:?}"
        );
    }

    #[test]
    fn terminal_paints_selected_palette_and_dims_highlights_once() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, b"\x1b[34mDIRECTORY\x1b[0m ALERT");
        let style = appearance::Appearance {
            palette: appearance::Palette::Soft,
            brightness: 80.0,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            terminal_render::paint(
                ui,
                &session,
                terminal_render::Paint {
                    origin: Pos2::ZERO,
                    colors: style.colors(bg(), text_c()),
                    font: FontId::monospace(14.0),
                    cell: Vec2::new(10.0, 20.0),
                    selection: None,
                    hover: None,
                    rules: &[("ALERT".into(), [200, 150, 100], true)],
                    search: "",
                    search_case: false,
                    search_regex: false,
                    search_active_line: None,
                },
            );
        });
        let color = |sample: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == sample => {
                        Some(text.galley.job.sections[0].format.color)
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(color("DIRECTORY"), Color32::from_rgb(90, 116, 144));
        assert_eq!(color("ALERT"), Color32::from_rgb(160, 120, 80));
    }

    #[test]
    fn appearance_choices_survive_settings_save_and_reload() {
        let mut app = test_app();
        let value = serde_json::json!({
            "terminal_appearance": {"font": "builtin", "palette": "soft", "brightness": 80.0}
        });
        app.db.save_named_setting("ui.egui", &value).unwrap();
        app.load_ui_settings();
        app.save_ui_settings();
        let saved = app
            .db
            .load_named_setting::<serde_json::Value>("ui.egui")
            .unwrap()
            .unwrap();
        assert_eq!(saved["terminal_appearance"]["palette"], "soft");
        assert_eq!(saved["terminal_appearance"]["font"], "builtin");
        assert_eq!(saved["terminal_appearance"]["brightness"], 80.0);
    }

    #[test]
    fn legacy_settings_gain_original_terminal_appearance_defaults() {
        let settings: UiSettings =
            serde_json::from_value(serde_json::json!({"font_size": 16.0})).unwrap();
        let value = serde_json::to_value(settings).unwrap();
        assert_eq!(value["terminal_appearance"]["palette"], "original");
        assert_eq!(value["terminal_appearance"]["font"], "system");
        assert_eq!(value["terminal_appearance"]["brightness"], 100.0);
        assert_eq!(value["sidebar_visible"], true);
    }

    #[test]
    fn hidden_sidebar_survives_settings_save_and_reload() {
        let mut app = test_app();
        app.show_sidebar = false;
        app.save_ui_settings();
        app.show_sidebar = true;
        app.load_ui_settings();
        assert!(!app.show_sidebar);
    }

    #[test]
    fn select_all_copies_the_partially_visible_history_row() {
        let mut app = test_app();
        app.fonts_ready = true;
        app.sessions.push(test_session(std::io::empty()).0);
        app.terminal_focus = Some(app.sessions[0].id);
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let session = &mut app.sessions[0];
        let lines: String = (0..200).map(|i| format!("HISTORY_{i:03}\r\n")).collect();
        session
            .processor
            .advance(&mut session.term, lines.as_bytes());
        session
            .term
            .scroll_display(alacritty_terminal::grid::Scroll::Delta(1));
        session.scroll_pixels = 7.0;
        let preceding: String = session.row_text(-2).iter().collect();
        let _ = ctx.run_ui(
            input(vec![egui::Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            }]),
            |ui| app.show(ui),
        );
        assert_eq!(app.sessions[0].selection().unwrap().0.line.0, -2);
        assert!(app.sessions[0].selection_text().contains(preceding.trim()));
    }

    #[test]
    fn mouse_wheel_is_reported_to_apps_that_enable_mouse_tracking() {
        let mut app = test_app();
        let (mut session, writes) = test_session(std::io::empty());
        // Same modes opencode/opentui enables at startup.
        session.processor.advance(
            &mut session.term,
            b"\x1b[?1049h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h",
        );
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let pos = Pos2::new(450.0, 250.0);
        let _ = ctx.run_ui(
            input(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(0.0, 1.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| app.show(ui),
        );
        let written = writes.lock().unwrap().clone();
        assert!(
            written.windows(5).any(|w| w == b"\x1b[<64"),
            "expected an SGR wheel-up report, got {:?}",
            String::from_utf8_lossy(&written)
        );
    }

    #[test]
    fn plain_ctrl_a_and_ctrl_v_stay_with_the_terminal() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events, modifiers| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            modifiers,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![], egui::Modifiers::NONE), |ui| app.show(ui));
        let pos = Pos2::new(450.0, 250.0);
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    egui::Modifiers::NONE,
                ),
                |ui| app.show(ui),
            );
        }
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        };
        let _ = ctx.run_ui(
            input(vec![key(egui::Key::A)], egui::Modifiers::CTRL),
            |ui| app.show(ui),
        );
        assert_eq!(&*writes.lock().unwrap(), &[0x01]);
        writes.lock().unwrap().clear();
        let _ = ctx.run_ui(
            input(
                vec![egui::Event::Paste("echo hi".into())],
                egui::Modifiers::CTRL,
            ),
            |ui| app.show(ui),
        );
        assert_eq!(&*writes.lock().unwrap(), &[0x16]);
        writes.lock().unwrap().clear();
        let _ = ctx.run_ui(
            input(
                vec![egui::Event::Paste("echo hi".into())],
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
            ),
            |ui| app.show(ui),
        );
        assert_eq!(&*writes.lock().unwrap(), b"echo hi");
    }

    #[test]
    fn fractional_scroll_clamps_at_history_edges_without_reverse_dead_zone() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, "line\r\n".repeat(200).as_bytes());
        session.scroll_by_pixels(7.0, 20.0);
        assert_eq!(session.term.grid().display_offset(), 0);
        assert!((session.scroll_pixels - 7.0).abs() < 0.001);
        session.scroll_by_pixels(14.0, 20.0);
        assert_eq!(session.term.grid().display_offset(), 1);
        assert!((session.scroll_pixels - 1.0).abs() < 0.001);
        session.scroll_by_pixels(-7.0, 20.0);
        assert_eq!(session.term.grid().display_offset(), 0);
        assert!((session.scroll_pixels - 14.0).abs() < 0.001);
        session.scroll_by_pixels(1e6, 20.0);
        assert_eq!(
            session.term.grid().display_offset(),
            session.term.history_size()
        );
        assert_eq!(session.scroll_pixels, 0.0);
        session.scroll_by_pixels(-7.0, 20.0);
        assert_eq!(
            session.term.grid().display_offset(),
            session.term.history_size() - 1
        );
        assert!((session.scroll_pixels - 13.0).abs() < 0.001);
        session.scroll_by_pixels(-1e6, 20.0);
        assert_eq!(session.term.grid().display_offset(), 0);
        assert_eq!(session.scroll_pixels, 0.0);
    }

    #[test]
    fn regression_borderless_buttons_have_visible_hover_feedback() {
        let ctx = egui::Context::default();
        apply_style(&ctx);
        let visuals = ctx.style_of(egui::Theme::Dark).visuals.clone();
        assert_ne!(
            visuals.widgets.inactive.fg_stroke,
            visuals.widgets.hovered.fg_stroke
        );
    }

    #[test]
    fn regression_font_atlas_does_not_use_driver_maximum_width() {
        let mut app = test_app();
        let mut input = egui::RawInput {
            max_texture_side: Some(16384),
            ..Default::default()
        };
        eframe::App::raw_input_hook(&mut app, &egui::Context::default(), &mut input);
        assert!(input.max_texture_side.unwrap() <= 2048);
        input.max_texture_side = Some(1024);
        eframe::App::raw_input_hook(&mut app, &egui::Context::default(), &mut input);
        assert_eq!(input.max_texture_side, Some(1024));
    }

    #[test]
    fn regression_terminal_paints_fractional_scroll_between_rows() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, b"FRACTIONAL_SCROLL");
        session.scroll_pixels = 7.0;
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            terminal_render::paint(
                ui,
                &session,
                terminal_render::Paint {
                    colors: appearance::Appearance::default().colors(bg(), text_c()),
                    origin: Pos2::new(30.0, 40.0),
                    font: FontId::monospace(14.0),
                    cell: Vec2::new(10.0, 20.0),
                    selection: None,
                    hover: None,
                    rules: &[],
                    search: "",
                    search_case: false,
                    search_regex: false,
                    search_active_line: None,
                },
            );
        });
        let y = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text().contains("FRACTIONAL_SCROLL") => {
                    Some(text.pos.y)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(y, 47.0);
    }

    #[test]
    fn history_is_bounded_after_large_output() {
        let (mut session, _) = test_session(std::io::empty());
        session.processor.advance(
            &mut session.term,
            "output line\r\n".repeat(12_000).as_bytes(),
        );
        assert_eq!(session.term.history_size(), SCROLLBACK_LINES);
    }

    #[test]
    fn finite_output_burst_schedules_its_remaining_chunks_without_idle_delay() {
        let (mut session, _) = test_session(std::io::empty());
        let ctx = egui::Context::default();
        session.wake.bind(&ctx);
        for frame in 0..8 {
            let _ = ctx.run_ui(
                egui::RawInput {
                    time: Some(frame as f64 * 2.0),
                    ..Default::default()
                },
                |ui| ui.ctx().request_repaint_after(Duration::from_secs(1)),
            );
        }
        let (tx, rx) = sync_channel(OUTPUT_QUEUE_CHUNKS);
        session.rx = rx;
        for _ in 0..OUTPUT_QUEUE_CHUNKS {
            tx.send(b"line\r\n".to_vec()).unwrap();
        }
        drop(tx);
        let output = ctx.run_ui(
            egui::RawInput {
                time: Some(16.0),
                ..Default::default()
            },
            |ui| {
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                session.pump();
            },
        );
        assert!(
            output.viewport_output[&egui::ViewportId::ROOT].repaint_delay
                <= Duration::from_millis(16)
        );
    }

    #[test]
    fn terminal_text_is_batched_instead_of_one_shape_per_character() {
        let mut app = test_app();
        app.fonts_ready = true;
        app.sessions.push(test_session(std::io::empty()).0);
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
            ..Default::default()
        };
        let _ = ctx.run_ui(input(), |ui| app.show(ui));
        let session = &mut app.sessions[0];
        let line = format!("{}\r\n", "x".repeat(session.cols - 1));
        session
            .processor
            .advance(&mut session.term, line.repeat(50).as_bytes());
        let output = ctx.run_ui(input(), |ui| app.show(ui));
        let shapes = output
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::Shape::Text(_)))
            .count();
        assert!(
            shapes < 150,
            "too many glyph shapes for uniform terminal rows: {shapes}"
        );
    }

    #[test]
    fn batched_terminal_preserves_ansi_colors_and_wide_character_columns() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, "\x1b[31mRED\x1b[0m 界Z".as_bytes());
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            terminal_render::paint(
                ui,
                &session,
                terminal_render::Paint {
                    colors: appearance::Appearance::default().colors(bg(), text_c()),
                    origin: Pos2::ZERO,
                    font: FontId::monospace(14.0),
                    cell: Vec2::new(10.0, 20.0),
                    selection: None,
                    hover: None,
                    rules: &[],
                    search: "",
                    search_case: false,
                    search_regex: false,
                    search_active_line: None,
                },
            );
        });
        let text = |value: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == value => Some(text),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            text("RED").galley.job.sections[0].format.color,
            Color32::from_rgb(255, 107, 122)
        );
        assert_eq!(text("界").pos.x, 40.0);
        assert_eq!(text("Z").pos.x, 60.0);
    }

    #[test]
    fn cached_device_library_refreshes_after_edits() {
        let mut app = test_app();
        let saved = saved_ssh(&app.db, "Router", None);
        assert!(app.devices.is_empty());
        app.refresh_devices();
        assert_eq!(app.devices.len(), 1);
        let mut editor = EditorState::from_saved(&saved);
        editor.name = "Renamed".into();
        assert!(app.save_editor(&editor));
        assert_eq!(app.devices[0].name, "Renamed");
        app.dev_filter = "nothing matches".into();
        app.refilter_devices();
        assert!(app.device_indices.is_empty());
    }

    #[test]
    fn folder_choices_nest_and_devices_move_between_folders() {
        let mut app = test_app();
        let root = app
            .db
            .upsert_folder(&FolderInput {
                id: None,
                parent_id: None,
                name: "SWITCH".into(),
                sort_order: None,
            })
            .unwrap();
        let role = app
            .db
            .upsert_folder(&FolderInput {
                id: None,
                parent_id: Some(root.id.clone()),
                name: "CORE".into(),
                sort_order: None,
            })
            .unwrap();
        app.refresh_folders();
        let choices = app.folder_choices();
        assert_eq!(choices[0], ("No folder".to_string(), None));
        assert_eq!(choices[1].0, "SWITCH");
        assert_eq!(choices[2].0, "  CORE");
        assert_eq!(choices[2].1, Some(role.id.clone()));

        saved_ssh(&app.db, "Router", None);
        app.refresh_devices();
        app.set_device_folder(0, Some(role.id.clone()));
        assert_eq!(app.devices[0].folder_id.as_deref(), Some(role.id.as_str()));
        app.set_device_folder(0, None);
        assert_eq!(app.devices[0].folder_id, None);
    }

    #[test]
    fn folders_show_in_the_sidebar_without_any_devices() {
        let mut app = test_app();
        app.refilter_devices();
        assert!(!app.sidebar_shows_tree());
        app.db
            .upsert_folder(&FolderInput {
                id: None,
                parent_id: None,
                name: "SWITCH".into(),
                sort_order: None,
            })
            .unwrap();
        app.refresh_folders();
        app.refilter_devices();
        assert!(app.sidebar_shows_tree());
        app.dev_filter = "nothing".into();
        app.refilter_devices();
        assert!(!app.sidebar_shows_tree());
    }

    #[test]
    fn custom_commands_can_be_saved_edited_and_deleted() {
        let mut app = test_app();
        app.cl_name = "Show BGP neighbors".into();
        app.cl_content = "show bgp neighbor".into();
        app.cl_tags = "bgp, routing".into();
        assert!(app.save_command_editor());
        assert_eq!(app.commands.len(), 1);
        assert_eq!(app.commands[0].content, "show bgp neighbor");
        assert_eq!(app.commands[0].tags, vec!["bgp", "routing"]);

        let id = app.commands[0].id.clone();
        app.cl_id = Some(id);
        app.cl_content = "show bgp neighbors".into();
        assert!(app.save_command_editor());
        assert_eq!(app.commands.len(), 1);
        assert_eq!(app.commands[0].content, "show bgp neighbors");

        assert!(app.delete_command_editor());
        assert!(app.commands.is_empty());
    }

    #[test]
    fn command_labels_are_truncated_without_splitting_characters() {
        assert_eq!(truncate_label("show version", 34), "show version");
        let long = "Cisco show running-config interface description";
        let label = truncate_label(long, 24);
        assert_eq!(label.chars().count(), 25);
        assert!(label.ends_with('…'));
    }

    #[test]
    fn deleting_a_device_removes_it_and_detaches_open_tabs() {
        let mut app = test_app();
        let saved = saved_ssh(&app.db, "Router", None);
        app.refresh_devices();
        let (mut session, _) = test_session(std::io::empty());
        session.saved_id = Some(saved.id.clone());
        app.sessions.push(session);
        app.device_delete = Some(saved);
        app.delete_confirmed_device();
        assert!(app.devices.is_empty());
        assert!(app.sessions[0].saved_id.is_none());
        assert!(app.toast.is_some());
    }

    #[test]
    fn connect_palette_lists_local_and_filters_saved_devices() {
        let mut app = test_app();
        saved_ssh(&app.db, "Router", None);
        app.refresh_devices();
        let items = app.palette_items("");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].action, ConnectAction::Local);
        assert_eq!(items[1].label, "Router");
        let filtered = app.palette_items("rout");
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].action, ConnectAction::Device(0));
        assert_eq!(filtered[1].action, ConnectAction::Quick);
        let quick = app.palette_items("root@example.com");
        assert!(quick.iter().any(|item| item.action == ConnectAction::Quick));
        let serial = app.palette_items("/dev/ttyUSB0 115200");
        assert_eq!(serial.len(), 1);
        assert!(matches!(
            &serial[0].action,
            ConnectAction::QuickSerial(spec)
                if spec.device == "/dev/ttyUSB0" && spec.baud == 115200
        ));
        let serial = app.palette_items("serial COM3 9600");
        assert!(matches!(
            &serial[0].action,
            ConnectAction::QuickSerial(spec) if spec.device == "COM3"
        ));
        assert!(app.palette_items("no such device").is_empty());

        saved_ssh(&app.db, "PE-KTT-01", None);
        app.refresh_devices();
        for filter in ["pe ktt", "pe-ktt", "PE KTT", "pektt"] {
            let matched = app.palette_items(filter);
            assert_eq!(matched[0].label, "PE-KTT-01", "filter {filter:?}");
            assert!(
                matched
                    .iter()
                    .all(|item| item.label == "PE-KTT-01" || item.action == ConnectAction::Quick),
                "filter {filter:?}"
            );
        }
    }

    #[test]
    fn primary_t_opens_the_connect_palette_for_command_and_control() {
        for modifiers in [egui::Modifiers::COMMAND, egui::Modifiers::CTRL] {
            let mut app = test_app();
            let ctx = egui::Context::default();
            let input = |events| egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(
                input(vec![egui::Event::Key {
                    key: egui::Key::T,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }]),
                |ui| app.show(ui),
            );
            assert!(app.connect_palette.is_some(), "modifiers {modifiers:?}");
            assert!(app.sessions.is_empty());
        }
    }

    #[test]
    fn primary_f_toggles_the_find_bar() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let press_f = || {
            input(vec![egui::Event::Key {
                key: egui::Key::F,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            }])
        };
        let _ = ctx.run_ui(press_f(), |ui| app.show(ui));
        assert!(app.search_open);
        assert!(ctx.memory(|memory| memory.focused().is_some()));
        let _ = ctx.run_ui(press_f(), |ui| app.show(ui));
        assert!(!app.search_open);
    }

    #[test]
    fn highlight_rules_survive_a_settings_reload() {
        let mut app = test_app();
        app.hl_rules
            .push(("custom-keyword".into(), [1, 2, 3], true));
        app.highlight = false;
        app.save_ui_settings();
        let expected = app.hl_rules.clone();
        app.hl_rules.clear();
        app.highlight = true;
        app.load_ui_settings();
        assert_eq!(app.hl_rules, expected);
        assert!(!app.highlight);
    }

    #[test]
    fn device_row_name_and_host_both_activate_the_device() {
        let mut app = test_app();
        saved_ssh(&app.db, "Router", None);
        app.refresh_devices();
        for y in [12.0, 32.0] {
            let ctx = egui::Context::default();
            let input = |events| egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(240.0, 200.0))),
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(input(vec![]), |ui| {
                device_list::show(ui, &app.devices, &app.device_indices, None, &[]);
            });
            assert!(
                output.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text() == "Router" && text.pos.x < 25.0
                )),
                "device names must align with the left row inset"
            );
            let mut selected = None;
            let pos = Pos2::new(40.0, y);
            for pressed in [true, false] {
                let _ = ctx.run_ui(
                    input(vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]),
                    |ui| {
                        if let Some(device_list::Action::Activate(index)) =
                            device_list::show(ui, &app.devices, &app.device_indices, None, &[])
                        {
                            selected = Some(index);
                        }
                    },
                );
            }
            assert_eq!(selected, Some(0), "row click at y={y} was lost");
        }
    }

    #[test]
    fn tab_slide_animation_eases_without_overshooting() {
        let mut x = 0.0;
        for _ in 0..120 {
            let next = animate_tab_x(x, 100.0, 1.0 / 60.0);
            assert!(next >= x && next <= 100.0);
            x = next;
        }
        assert_eq!(x, 100.0);
    }

    #[test]
    fn renaming_a_tab_updates_its_title_and_rejects_empty_names() {
        let mut app = test_app();
        app.sessions.push(test_session(std::io::empty()).0);
        let id = app.sessions[0].id;
        assert!(app.rename_tab(id, "  Core switch  "));
        assert_eq!(app.sessions[0].title, "Core switch");
        assert!(!app.rename_tab(id, "   "));
        assert_eq!(app.sessions[0].title, "Core switch");
        assert!(!app.rename_tab(id + 1, "missing"));
    }

    #[test]
    fn clicking_a_tab_changes_the_active_session() {
        let mut app = test_app();
        app.sessions.push(test_session(std::io::empty()).0);
        app.sessions.push(test_session(std::io::empty()).0);
        app.active = 1;
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = |events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input(vec![]), |ui| app.show(ui));
        let tab_y = metrics().menubar_h + metrics().tabbar_h * 0.5;
        let pos = Pos2::new(35.0, tab_y);
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]),
                |ui| app.show(ui),
            );
        }
        assert_eq!(app.active, 0);
        let moved_id = app.sessions[0].id;
        for events in [
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            vec![egui::Event::PointerMoved(Pos2::new(190.0, tab_y))],
            vec![egui::Event::PointerButton {
                pos: Pos2::new(190.0, tab_y),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ] {
            let _ = ctx.run_ui(input(events), |ui| app.show(ui));
        }
        assert_eq!(
            app.sessions[1].id, moved_id,
            "drag must still reorder the tab"
        );
        assert_eq!(app.sessions[app.active].id, moved_id);
    }

    #[test]
    fn invalid_editor_save_reports_error_without_inserting_device() {
        let mut app = test_app();
        assert!(!app.save_editor(&EditorState::new()));
        assert!(app.flash.contains("Could not save"));
        assert!(app.db.list_sessions().unwrap().is_empty());
    }

    #[test]
    fn workspace_renders_at_minimum_size_with_many_tabs() {
        let mut app = test_app();
        for _ in 0..12 {
            app.sessions.push(test_session(std::io::empty()).0);
        }
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
                    ..Default::default()
                },
                |ui| {
                    app.show(ui);
                    assert!(
                        ui.min_rect().right() <= 761.0,
                        "workspace overflow: {:?}",
                        ui.min_rect()
                    );
                },
            );
        }
    }

    #[test]
    fn workspace_renders_at_narrow_widths() {
        for show_sidebar in [true, false] {
            let mut app = test_app();
            app.sessions.push(test_session(std::io::empty()).0);
            app.show_sidebar = show_sidebar;
            app.fonts_ready = true;
            let ctx = egui::Context::default();
            for _ in 0..2 {
                let _ = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(360.0, 500.0))),
                        ..Default::default()
                    },
                    |ui| {
                        app.show(ui);
                        assert!(
                            ui.min_rect().right() <= 361.0,
                            "narrow workspace overflow with sidebar={show_sidebar}: {:?}",
                            ui.min_rect()
                        );
                    },
                );
            }
        }
    }

    #[test]
    fn scrolled_terminal_paints_history_in_the_viewport() {
        let mut app = test_app();
        app.sessions.push(test_session(std::io::empty()).0);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 500.0))),
            ..Default::default()
        };
        let _ = ctx.run_ui(input(), |ui| app.show(ui));
        let output = format!("SCROLLBACK_MARKER\r\n{}", "later line\r\n".repeat(50));
        let session = &mut app.sessions[0];
        session
            .processor
            .advance(&mut session.term, output.as_bytes());
        session
            .term
            .scroll_display(alacritty_terminal::grid::Scroll::Top);
        let painted = ctx.run_ui(input(), |ui| app.show(ui));
        let text: String = painted
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            text.contains("SCROLLBACK_MARKER"),
            "history was not painted: {text}"
        );
    }

    #[test]
    fn command_line_endings_are_sent_as_single_carriage_returns() {
        let mut app = test_app();
        let (s, writes) = test_session(std::io::empty());
        app.sessions.push(s);
        app.command = "first\r\nsecond\nthird\r".into();
        app.send_command(true);
        assert_eq!(&*writes.lock().unwrap(), b"first\rsecond\rthird\r");
    }

    #[test]
    fn editing_device_preserves_advanced_settings() {
        let mut app = test_app();
        let mut input: SavedSessionInput = serde_json::from_value(serde_json::json!({
            "name": "Router", "host": "127.0.0.1", "protocol": "ssh", "port": 22,
            "identityFile": "/home/example/.ssh/id_ed25519", "proxyJump": "bastion",
            "tags": ["production"], "notes": "keep me", "isFavorite": true,
            "settingsOverride": {"engine": "native", "encoding": "gbk", "backspace": "del", "pager": "custom", "pagerCommand": "screen 0"}
        })).unwrap();
        input.sort_order = Some(7);
        let saved = app.db.upsert_session(&input).unwrap();
        let mut editor = EditorState::from_saved(&saved);
        editor.name = "Renamed".into();
        app.save_editor(&editor);
        let actual = app.db.get_session(&saved.id).unwrap();
        assert_eq!(actual.name, "Renamed");
        assert_eq!(actual.identity_file, saved.identity_file);
        assert_eq!(actual.proxy_jump, saved.proxy_jump);
        assert_eq!(actual.tags, saved.tags);
        assert_eq!(actual.notes, saved.notes);
        assert!(actual.is_favorite);
        assert_eq!(actual.sort_order, 7);
        assert_eq!(actual.settings_override, saved.settings_override);
    }

    #[test]
    fn runner_keeps_original_target_after_tab_switch() {
        let mut app = test_app();
        let (a, wa) = test_session(std::io::empty());
        let (b, wb) = test_session(std::io::empty());
        app.sessions.extend([a, b]);
        let _ = app.run_script_on_active("sleep 0\nsendline show version");
        app.active = 1;
        app.tick_runner();
        assert_eq!(&*wa.lock().unwrap(), b"show version\r");
        assert!(wb.lock().unwrap().is_empty());
    }

    #[test]
    fn runbook_run_uses_active_session_and_reports_status() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        let message = app.run_script_on_active("sendline show version");
        assert!(message.starts_with("Running on"), "{message}");
        app.tick_runner();
        assert_eq!(&*writes.lock().unwrap(), b"show version\r");
        assert!(!app.stop_runner(), "runner should already be finished");
    }

    #[test]
    fn runbook_run_explains_missing_session_and_empty_script() {
        let mut app = test_app();
        assert!(app
            .run_script_on_active("sendline show version")
            .contains("No active session"));
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        let message = app.run_script_on_active("  # nothing to do\n");
        assert!(message.contains("empty"), "{message}");
        assert!(writes.lock().unwrap().is_empty());
    }

    #[test]
    fn runbook_stop_cancels_the_active_script() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        assert!(app
            .run_script_on_active("waitfor NEVER 10000\nsendline show version")
            .starts_with("Running on"));
        assert!(app.stop_runner());
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        assert!(app.runners.is_empty());
    }

    #[test]
    fn runner_timeout_does_not_send_next_command() {
        let mut app = test_app();
        let (s, writes) = test_session(std::io::empty());
        app.sessions.push(s);
        let _ = app.run_script_on_active("waitfor NEVER 0\nsendline configure terminal");
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        assert!(app.runners.is_empty());
        assert!(app.flash.contains("timeout"));
    }

    #[test]
    fn invalid_wait_pattern_rejects_entire_script_before_sending() {
        let mut app = test_app();
        let (s, writes) = test_session(std::io::empty());
        app.sessions.push(s);
        let _ = app.run_script_on_active("sendline dangerous\nwaitfor [ 0");
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        assert!(app.runners.is_empty());
        assert!(app.flash.contains("regex"));
    }

    #[test]
    fn runner_keeps_target_when_tabs_are_reordered() {
        let mut app = test_app();
        let (a, wa) = test_session(std::io::empty());
        let (b, wb) = test_session(std::io::empty());
        app.sessions.extend([a, b]);
        let _ = app.run_script_on_active("sendline show version");
        app.move_tab(0, 1);
        app.active = 0;
        app.tick_runner();
        assert_eq!(&*wa.lock().unwrap(), b"show version\r");
        assert!(wb.lock().unwrap().is_empty());
    }

    #[test]
    fn runner_stops_when_its_target_is_closed() {
        let mut app = test_app();
        let (a, _) = test_session(std::io::empty());
        let (b, wb) = test_session(std::io::empty());
        app.sessions.extend([a, b]);
        let _ = app.run_script_on_active("sendline configure terminal");
        app.sessions.remove(0);
        app.tick_runner();
        assert!(wb.lock().unwrap().is_empty());
        assert!(app.runners.is_empty());
        assert!(app.flash.contains("closed"));
    }

    #[test]
    fn hidden_sessions_receive_output_and_detect_exit_without_rendering() {
        let mut app = test_app();
        let (hidden, _) = test_session(std::io::Cursor::new(b"hidden output\r\n"));
        let (visible, _) = test_session(std::io::empty());
        app.sessions.extend([hidden, visible]);
        app.active = 1;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !app.sessions[0].term_text().contains("hidden output") {
            app.pump_sessions();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        app.sessions[0].provider.kill().unwrap();
        app.pump_sessions();
        assert!(app.sessions[0].exited);
    }

    fn saved_ssh(db: &Database, name: &str, settings: Option<serde_json::Value>) -> SavedSession {
        db.upsert_session(&SavedSessionInput {
            id: None,
            folder_id: None,
            name: name.into(),
            host: "127.0.0.1".into(),
            port: 9,
            protocol: "ssh".into(),
            username: None,
            ssh_alias: None,
            identity_file: None,
            proxy_jump: None,
            tags: vec![],
            description: None,
            notes: None,
            settings_override: settings,
            credential_ref: None,
            is_favorite: false,
            sort_order: None,
        })
        .unwrap()
    }

    fn poll_until_connections_finish(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !app.pending_connections.is_empty() || !app.queued_connections.is_empty() {
            app.poll_connections();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn failed_connection_cannot_run_login_actions_on_existing_session() {
        let mut app = test_app();
        let saved = saved_ssh(
            &app.db,
            "failed",
            Some(serde_json::json!({
                "loginScript": "sendline dangerous"
            })),
        );
        let (existing, writes) = test_session(std::io::empty());
        app.sessions.push(existing);
        app.pending_connections.push(connections::Pending {
            request: connections::Request {
                title: "failed".into(),
                origin: Origin::Local,
                saved: Some(saved),
                secret: None,
                approved_host_key_fp: None,
                target: None,
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            task: background::Task::spawn(|| Err("network denied".into())).unwrap(),
        });
        poll_until_connections_finish(&mut app);
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        assert_eq!(app.sessions.len(), 1);
        assert!(app.flash.contains("network denied"));
    }

    #[test]
    fn abandoned_reconnect_cleans_up_new_provider() {
        let mut app = test_app();
        let (old, _) = test_session(std::io::empty());
        let target = old.id;
        app.sessions.push(old);
        let alive = Arc::new(AtomicBool::new(true));
        let provider = TestProvider {
            reader: Mutex::new(Some(Box::new(std::io::empty()))),
            writes: Arc::new(Mutex::new(Vec::new())),
            alive: alive.clone(),
        };
        app.pending_connections.push(connections::Pending {
            request: connections::Request {
                title: "reconnect".into(),
                origin: Origin::Local,
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: Some(target),
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            task: background::Task::spawn(move || {
                Ok(connections::OpenedProvider(Some(Box::new(provider)), None))
            })
            .unwrap(),
        });
        app.sessions.clear();
        poll_until_connections_finish(&mut app);
        assert!(app.sessions.is_empty());
        assert!(!alive.load(Ordering::SeqCst));
    }

    #[test]
    fn stale_sftp_result_is_not_displayed_in_another_directory() {
        let mut app = test_app();
        let saved = saved_ssh(&app.db, "files", None);
        app.refresh_devices();
        app.sftp_pending = Some(remote_files::Pending {
            device_id: saved.id,
            path: "/old".into(),
            task: background::Task::spawn(|| {
                Ok(vec![SftpEntry {
                    name: "old file".into(),
                    path: "/old/old file".into(),
                    is_dir: false,
                    is_link: false,
                    size: 1,
                    permissions: "-rw-------".into(),
                    modified: "today".into(),
                }])
            })
            .unwrap(),
        });
        app.sftp_path = "/new".into();
        let deadline = Instant::now() + Duration::from_secs(2);
        while app.sftp_pending.is_some() {
            app.poll_sftp();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(app.sftp_entries.is_empty());
        assert!(app.sftp_location.is_none());
    }

    #[test]
    fn sftp_failure_clears_pending_state_and_reports_error() {
        let mut app = test_app();
        let saved = saved_ssh(&app.db, "files", None);
        app.refresh_devices();
        app.sftp_pending = Some(remote_files::Pending {
            device_id: saved.id,
            path: app.sftp_path.clone(),
            task: background::Task::spawn(|| Err("permission denied".into())).unwrap(),
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while app.sftp_pending.is_some() {
            app.poll_sftp();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(app.sftp_msg.contains("permission denied"));
    }

    struct RejectResizeOnce(Arc<AtomicUsize>);
    impl ConnectionProvider for RejectResizeOnce {
        fn write(&self, _: &[u8]) -> opsterm_core::error::AppResult<()> {
            Ok(())
        }
        fn resize(&self, _: TerminalDimensions) -> opsterm_core::error::AppResult<()> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(opsterm_core::error::AppError::Validation(
                    "queue full".into(),
                ))
            } else {
                Ok(())
            }
        }
        fn kill(&self) -> opsterm_core::error::AppResult<()> {
            Ok(())
        }
        fn take_reader(&self) -> opsterm_core::error::AppResult<Box<dyn Read + Send>> {
            Ok(Box::new(std::io::empty()))
        }
        fn is_alive(&self) -> bool {
            true
        }
    }

    #[test]
    fn rejected_resize_is_retried_on_the_next_frame() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut session = Session::new(
            "resize".into(),
            Box::new(RejectResizeOnce(calls.clone())),
            80,
            24,
            None,
            Origin::Local,
        );
        session.resize(120, 40);
        session.resize(120, 40);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "final size was not retried after backpressure"
        );
        assert_eq!((session.cols, session.rows), (120, 40));
    }

    #[test]
    fn regression_agent_image_paste_key_reaches_the_terminal() {
        assert_eq!(
            key_to_bytes(egui::Key::V, egui::Modifiers::CTRL, TermMode::default()),
            Some(vec![0x16])
        );
    }

    #[test]
    fn arrows_follow_application_cursor_mode() {
        let (mut session, _) = test_session(std::io::empty());
        assert_eq!(
            session.key_bytes(egui::Key::ArrowUp, egui::Modifiers::NONE),
            Some(b"\x1b[A".to_vec())
        );
        // ncurses/ncdu send DECSET ?1h, after which arrows must be SS3.
        session
            .processor
            .advance(&mut session.term, b"\x1b[?1h\x1b[?1049h");
        assert!(session.term.mode().contains(TermMode::APP_CURSOR));
        assert_eq!(
            session.key_bytes(egui::Key::ArrowUp, egui::Modifiers::NONE),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            session.key_bytes(egui::Key::ArrowDown, egui::Modifiers::NONE),
            Some(b"\x1bOB".to_vec())
        );
        session.processor.advance(&mut session.term, b"\x1b[?1l");
        assert_eq!(
            session.key_bytes(egui::Key::ArrowDown, egui::Modifiers::NONE),
            Some(b"\x1b[B".to_vec())
        );
    }

    #[test]
    fn modified_and_function_keys_use_xterm_sequences() {
        let mode = TermMode::default();
        assert_eq!(
            key_to_bytes(egui::Key::ArrowLeft, egui::Modifiers::CTRL, mode),
            Some(b"\x1b[1;5D".to_vec())
        );
        assert_eq!(
            key_to_bytes(egui::Key::ArrowUp, egui::Modifiers::ALT, mode),
            Some(b"\x1b[1;3A".to_vec())
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            key_to_bytes(egui::Key::ArrowRight, egui::Modifiers::ALT, mode),
            Some(b"\x1b[1;5C".to_vec())
        );
        assert_eq!(
            key_to_bytes(egui::Key::F1, egui::Modifiers::NONE, mode),
            Some(b"\x1bOP".to_vec())
        );
        assert_eq!(
            key_to_bytes(egui::Key::F5, egui::Modifiers::NONE, mode),
            Some(b"\x1b[15~".to_vec())
        );
        assert_eq!(
            key_to_bytes(egui::Key::Delete, egui::Modifiers::SHIFT, mode),
            Some(b"\x1b[3;2~".to_vec())
        );
    }

    #[test]
    fn editor_control_keys_send_their_expected_bytes() {
        let mode = TermMode::default();
        for (key, byte) in [
            (egui::Key::O, 0x0f),
            (egui::Key::W, 0x17),
            (egui::Key::K, 0x0b),
            (egui::Key::U, 0x15),
            (egui::Key::G, 0x07),
            (egui::Key::Slash, 0x1f),
        ] {
            assert_eq!(
                key_to_bytes(key, egui::Modifiers::CTRL, mode),
                Some(vec![byte]),
                "{key:?}"
            );
        }
        assert_eq!(
            key_to_bytes(
                egui::Key::Num2,
                egui::Modifiers::CTRL.plus(egui::Modifiers::SHIFT),
                mode
            ),
            Some(vec![0x00])
        );
    }

    #[test]
    fn macos_command_key_does_not_send_control_codes() {
        let mode = TermMode::default();
        assert_eq!(
            key_to_bytes(egui::Key::O, egui::Modifiers::COMMAND, mode),
            None
        );
        assert_eq!(
            key_to_bytes(egui::Key::C, egui::Modifiers::COMMAND, mode),
            None
        );
        assert_eq!(
            key_to_bytes(egui::Key::O, egui::Modifiers::CTRL, mode),
            Some(vec![0x0f])
        );
    }

    #[test]
    fn option_key_sends_an_escape_prefix() {
        assert_eq!(
            meta_key_bytes(egui::Key::U, egui::Modifiers::ALT),
            Some(vec![0x1b, b'u'])
        );
        assert_eq!(
            meta_key_bytes(
                egui::Key::U,
                egui::Modifiers::ALT.plus(egui::Modifiers::SHIFT)
            ),
            Some(vec![0x1b, b'U'])
        );
        assert_eq!(
            meta_key_bytes(egui::Key::ArrowUp, egui::Modifiers::ALT),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_command_editing_shortcuts_map_to_readline() {
        let mode = TermMode::default();
        assert_eq!(
            key_to_bytes(egui::Key::ArrowLeft, egui::Modifiers::COMMAND, mode),
            Some(vec![0x01])
        );
        assert_eq!(
            key_to_bytes(egui::Key::ArrowRight, egui::Modifiers::COMMAND, mode),
            Some(vec![0x05])
        );
        let (session, _) = test_session(std::io::empty());
        assert_eq!(
            session.key_bytes(egui::Key::Backspace, egui::Modifiers::COMMAND),
            Some(vec![0x15])
        );
        assert_eq!(
            meta_shortcut_bytes(egui::Key::U, egui::Modifiers::ALT),
            Some(vec![0x1b, b'u'])
        );
        assert_eq!(
            meta_shortcut_bytes(egui::Key::U, egui::Modifiers::NONE),
            None
        );
    }

    #[test]
    fn device_attribute_queries_are_routed_back_to_the_pty() {
        let (session, writes) = test_session(std::io::empty());
        let mut app = test_app();
        app.sessions.push(session);
        let ctx = egui::Context::default();
        let session = &mut app.sessions[0];
        session
            .processor
            .advance(&mut session.term, b"\x1b[c\x1b[5n");
        app.handle_session_events(&ctx);
        let written = writes.lock().unwrap().clone();
        assert!(written.starts_with(b"\x1b[?6c"));
        assert!(written.ends_with(b"\x1b[0n"));
    }

    #[test]
    fn regression_close_shortcut_keeps_live_session_until_confirmed() {
        let mut app = test_app();
        let (session, _) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let modifiers = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
            modifiers,
            events: vec![egui::Event::Key {
                key: egui::Key::W,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| app.show(ui));
        assert_eq!(
            app.sessions.len(),
            1,
            "live session closed before confirmation"
        );
    }

    fn close_test_frame(
        app: &mut App,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        native_close: bool,
    ) -> egui::FullOutput {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
            events,
            ..Default::default()
        };
        if native_close {
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
        }
        ctx.run_ui(input, |ui| app.show(ui))
    }
    fn close_test_key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn regression_native_close_enter_does_not_submit_background_composer() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        app.composer_open = true;
        app.command = "must stay in editor".into();
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], false);
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("command-editor")));
        close_test_frame(&mut app, &ctx, vec![], false);
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::NONE)],
            true,
        );
        assert!(
            writes.lock().unwrap().is_empty(),
            "native close leaked Enter to the command composer"
        );
        assert_eq!(app.command, "must stay in editor");
        assert_eq!(app.sessions.len(), 1);
    }

    #[test]
    fn close_confirmation_keeps_target_identity_after_tab_reorder() {
        let mut app = test_app();
        let (first, _) = test_session(std::io::empty());
        let first_id = first.id;
        let (second, _) = test_session(std::io::empty());
        let second_id = second.id;
        app.sessions.extend([first, second]);
        app.fonts_ready = true;
        app.request_close_tab(0);
        app.move_tab(0, 1);
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], false);
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::CTRL)],
            false,
        );
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].id, second_id);
        assert_ne!(app.sessions[0].id, first_id);
    }

    #[test]
    fn native_close_is_cancelled_until_explicit_confirmation() {
        let mut app = test_app();
        let (session, _) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let output = close_test_frame(&mut app, &ctx, vec![], true);
        assert!(output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose));
        assert!(!app.allow_close);
        assert_eq!(app.sessions.len(), 1);
        let output = close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::CTRL)],
            false,
        );
        assert!(app.allow_close);
        assert!(output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::Close));
    }

    #[test]
    fn cancelling_native_close_restores_terminal_focus_without_a_click() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.terminal_focus = Some(session.id);
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], false);
        let original = ctx.memory(|memory| memory.focused());
        assert!(original.is_some());
        close_test_frame(&mut app, &ctx, vec![], true);
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Escape, egui::Modifiers::NONE)],
            false,
        );
        // The next native input frame must already be ready for typing.
        close_test_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Text("typed after cancel".into())],
            false,
        );
        assert_eq!(&*writes.lock().unwrap(), b"typed after cancel");
        assert_eq!(ctx.memory(|memory| memory.focused()), original);
    }

    #[test]
    fn native_close_enter_cancel_is_not_reopened_by_layout_replay() {
        let mut app = test_app();
        let (session, _) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], true);
        // Cancel already has focus; a repeated native close arrives with Enter.
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::NONE)],
            true,
        );
        assert!(
            !app.close_confirmation.active(),
            "the same native close event reopened a cancelled dialog"
        );
        assert!(!app.allow_close);
        assert_eq!(app.sessions.len(), 1);
    }

    #[test]
    fn disconnected_tab_closes_without_confirmation() {
        let mut app = test_app();
        let (mut session, _) = test_session(std::io::empty());
        session.exited = true;
        app.sessions.push(session);
        app.request_close_tab(0);
        assert!(app.sessions.is_empty());
        assert!(!app.close_confirmation.active());
        assert!(app.close_input_blocked);
    }

    struct IdleProvider(TestProvider);
    impl ConnectionProvider for IdleProvider {
        fn write(&self, bytes: &[u8]) -> opsterm_core::error::AppResult<()> {
            self.0.write(bytes)
        }
        fn resize(&self, dims: TerminalDimensions) -> opsterm_core::error::AppResult<()> {
            self.0.resize(dims)
        }
        fn kill(&self) -> opsterm_core::error::AppResult<()> {
            self.0.kill()
        }
        fn take_reader(&self) -> opsterm_core::error::AppResult<Box<dyn Read + Send>> {
            self.0.take_reader()
        }
        fn is_alive(&self) -> bool {
            self.0.is_alive()
        }
        fn has_running_command(&self) -> bool {
            false
        }
    }

    fn idle_test_session() -> Session {
        Session::new(
            "idle".into(),
            Box::new(IdleProvider(TestProvider {
                reader: Mutex::new(Some(Box::new(std::io::empty()))),
                writes: Arc::new(Mutex::new(Vec::new())),
                alive: Arc::new(AtomicBool::new(true)),
            })),
            80,
            24,
            None,
            Origin::Local,
        )
    }

    #[test]
    fn idle_local_tab_closes_immediately_but_active_remote_still_prompts() {
        let mut app = test_app();
        app.sessions.push(idle_test_session());
        app.request_close_tab(0);
        assert!(app.sessions.is_empty());
        assert!(!app.close_confirmation.active());
        let mut remote = idle_test_session();
        remote.origin = Origin::Telnet(TelnetSpec {
            host: "127.0.0.1".into(),
            port: 23,
            username: None,
            term: None,
            password: None,
        });
        app.sessions.push(remote);
        app.request_close_tab(0);
        assert_eq!(app.sessions.len(), 1);
        assert!(app.close_confirmation.active());
    }

    #[test]
    fn native_close_ignores_idle_dead_and_opening_tabs() {
        let mut app = test_app();
        app.sessions.push(idle_test_session());
        let (mut dead, _) = test_session(std::io::empty());
        dead.exited = true;
        app.sessions.push(dead);
        let (mut opening, _) = test_session(std::io::empty());
        opening.opening = true;
        app.sessions.push(opening);
        app.fonts_ready = true;
        let output = close_test_frame(&mut app, &egui::Context::default(), vec![], true);
        assert!(!output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose));
        assert!(!app.close_confirmation.active());
    }

    #[test]
    fn immediate_idle_native_close_blocks_background_enter() {
        let mut app = test_app();
        let _release = hold_connection_workers(&mut app);
        app.sessions.push(idle_test_session());
        app.fonts_ready = true;
        app.quick = "ops@127.0.0.1:1".into();
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], false);
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("quick-connect")));
        close_test_frame(&mut app, &ctx, vec![], false);
        let output = close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::NONE)],
            true,
        );
        assert!(!output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose));
        assert!(!app.close_confirmation.active());
        assert!(app.queued_connections.is_empty());
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.quick, "ops@127.0.0.1:1");
    }

    #[test]
    fn window_close_counts_only_sessions_at_risk() {
        let mut app = test_app();
        app.sessions.push(idle_test_session());
        let (busy, _) = test_session(std::io::empty());
        app.sessions.push(busy);
        assert_eq!(app.risky_session_count(), 1);
    }

    #[test]
    fn opening_placeholder_closes_without_confirmation() {
        let mut app = test_app();
        let (mut session, _) = test_session(std::io::empty());
        session.opening = true;
        app.sessions.push(session);
        app.request_close_tab(0);
        assert!(app.sessions.is_empty());
        assert!(!app.close_confirmation.active());
    }

    #[test]
    fn regression_native_close_enter_does_not_launch_quick_connect() {
        let mut app = test_app();
        let _release = hold_connection_workers(&mut app);
        let (session, _) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        app.quick = "ops@127.0.0.1:1".into();
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], false);
        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("quick-connect")));
        close_test_frame(&mut app, &ctx, vec![], false);
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::NONE)],
            true,
        );
        assert_eq!(
            app.sessions.len(),
            1,
            "native-close Enter opened a background connection"
        );
        assert_eq!(app.quick, "ops@127.0.0.1:1");
        assert!(app.queued_connections.is_empty());
    }

    #[test]
    fn regression_close_all_requires_showing_the_new_prompt_before_confirming() {
        let mut app = test_app();
        let (first, _) = test_session(std::io::empty());
        let (second, _) = test_session(std::io::empty());
        app.sessions.extend([first, second]);
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        app.request_close_tab(0);
        close_test_frame(&mut app, &ctx, vec![], false);
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Enter, egui::Modifiers::CTRL)],
            true,
        );
        assert!(
            !app.allow_close,
            "a close-one confirmation was reused to approve closing all tabs"
        );
        assert!(app.close_confirmation.active());
        assert_eq!(app.sessions.len(), 2);
    }

    #[test]
    fn cancelling_tab_close_restores_previously_focused_editor() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        app.fonts_ready = true;
        app.quick = "saved text".into();
        let ctx = egui::Context::default();
        close_test_frame(&mut app, &ctx, vec![], false);
        let editor = egui::Id::new("quick-connect");
        ctx.memory_mut(|memory| memory.request_focus(editor));
        close_test_frame(&mut app, &ctx, vec![], false);
        app.request_close_tab(0);
        close_test_frame(&mut app, &ctx, vec![], false);
        close_test_frame(
            &mut app,
            &ctx,
            vec![close_test_key(egui::Key::Escape, egui::Modifiers::NONE)],
            false,
        );
        close_test_frame(&mut app, &ctx, vec![], false);
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(editor));
        close_test_frame(
            &mut app,
            &ctx,
            vec![egui::Event::Text(" suffix".into())],
            false,
        );
        assert_eq!(app.quick, "saved text suffix");
        assert!(writes.lock().unwrap().is_empty());
    }

    struct BurstReader(Arc<AtomicUsize>);
    impl Read for BurstReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.fetch_add(1, Ordering::SeqCst) >= 512 {
                return Ok(0);
            }
            buf.fill(b'x');
            Ok(buf.len())
        }
    }

    #[test]
    fn undrained_output_backpressures_reader() {
        let reads = Arc::new(AtomicUsize::new(0));
        let (s, _) = test_session(BurstReader(reads.clone()));
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline && reads.load(Ordering::SeqCst) < 512 {
            std::thread::sleep(Duration::from_millis(2));
        }
        let read_count = reads.load(Ordering::SeqCst);
        drop(s);
        assert!(
            read_count <= 33,
            "unbounded read-ahead: {read_count} chunks"
        );
    }

    #[test]
    fn workspace_keeps_saved_ssh_device_reference() {
        let mut app = test_app();
        let input = SavedSessionInput {
            id: None,
            folder_id: None,
            name: "loopback".into(),
            host: "127.0.0.1".into(),
            port: 9,
            protocol: "ssh".into(),
            username: None,
            ssh_alias: None,
            identity_file: None,
            proxy_jump: None,
            tags: vec![],
            description: None,
            notes: None,
            settings_override: None,
            credential_ref: None,
            is_favorite: false,
            sort_order: None,
        };
        let saved = app.db.upsert_session(&input).unwrap();
        app.open_saved(&saved);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !app.pending_connections.is_empty() || !app.queued_connections.is_empty() {
            app.poll_connections();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        app.ws_name = "test workspace".into();
        app.save_workspace();
        let all = app.db.list_workspaces().unwrap();
        assert_eq!(all[0].layout["devices"], serde_json::json!([saved.id]));
        for s in &app.sessions {
            let _ = s.provider.kill();
        }
    }

    #[test]
    fn workspace_restore_retains_requests_beyond_active_worker_limit() {
        let mut app = test_app();
        // Fill slots with controlled jobs; do not open sockets.
        for _ in 0..16 {
            app.pending_connections.push(connections::Pending {
                request: connections::Request {
                    title: "pending".into(),
                    origin: Origin::Local,
                    saved: None,
                    secret: None,
                    approved_host_key_fp: None,
                    target: None,
                    dims: TerminalDimensions { cols: 80, rows: 24 },
                },
                task: background::Task::spawn(|| Err("test failure".into())).unwrap(),
            });
        }
        let saved = saved_ssh(&app.db, "workspace device", None);
        app.restore_workspace(&serde_json::json!({ "devices": vec![saved.id; 20] }));
        assert_eq!(
            app.pending_connections.len() + app.queued_connections.len(),
            36,
            "no saved device request may be dropped"
        );
    }

    #[test]
    fn normalize_path_collapses_slashes() {
        assert_eq!(normalize_path("//home//ubuntu/"), "/home/ubuntu");
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path(""), "/");
        assert_eq!(normalize_path("/a/b/c"), "/a/b/c");
    }

    #[test]
    fn subnet_calc_basic() {
        let s = subnet_calc("192.168.1.10", 24).unwrap();
        assert!(s.contains("192.168.1.0/24"));
        assert!(s.contains("255.255.255.0"));
        assert!(s.contains("192.168.1.255"));
        assert!(s.contains("192.168.1.1 - 192.168.1.254"));
    }

    #[test]
    fn subnet_calc_edge_cases() {
        assert!(subnet_calc("not-an-ip", 24).is_none());
        assert!(subnet_calc("10.0.0.1", 33).is_none());
        assert!(subnet_calc("10.0.0.1", 32).is_some());
        assert!(subnet_calc("0.0.0.0", 0).is_some());
    }

    #[test]
    fn expect_parses_commands() {
        let steps =
            parse_expect("sendline hello\nwaitfor [#>]\\s*$ 5000\nsleep 100\n# comment\nsend x");
        assert_eq!(steps.len(), 4);
        match &steps[0] {
            Step::Send(d, enter) => {
                assert_eq!(d, "hello");
                assert!(*enter);
            }
            _ => panic!("expected send"),
        }
        match &steps[1] {
            Step::WaitFor(pat, ms) => {
                assert_eq!(pat, "[#>]\\s*$");
                assert_eq!(*ms, 5000);
            }
            _ => panic!("expected waitfor"),
        }
        match &steps[2] {
            Step::Sleep(ms) => assert_eq!(*ms, 100),
            _ => panic!("expected sleep"),
        }
        match &steps[3] {
            Step::Send(d, enter) => {
                assert_eq!(d, "x");
                assert!(!*enter);
            }
            _ => panic!("expected send"),
        }
    }

    #[test]
    fn highlight_finds_keywords() {
        let rules = vec![("down".to_string(), [224, 108, 117], true)];
        let marks = line_highlights("Gi0/1 is down", &rules);
        assert_eq!(marks.len(), 1);
        let (start, end, _) = marks[0];
        assert_eq!(&"Gi0/1 is down"[start..=end], "down");
    }

    #[test]
    fn highlight_respects_disabled_rule() {
        let rules = vec![("down".to_string(), [1, 2, 3], false)];
        assert!(line_highlights("down down", &rules).is_empty());
    }

    #[test]
    fn serial_spec_defaults() {
        let saved = SavedSessionInput {
            id: Some("x".into()),
            folder_id: None,
            name: "s".into(),
            host: "/dev/ttyUSB0".into(),
            port: 0,
            protocol: "serial".into(),
            username: None,
            ssh_alias: None,
            identity_file: None,
            proxy_jump: None,
            tags: vec![],
            description: None,
            notes: None,
            settings_override: None,
            credential_ref: None,
            is_favorite: false,
            sort_order: None,
        };
        let db = Database::open_in_memory().unwrap();
        let saved = db.upsert_session(&saved).unwrap();
        let spec = serial_spec_from_saved(&saved);
        assert_eq!(spec.device, "/dev/ttyUSB0");
        assert_eq!(spec.baud, 9600);
        assert_eq!(spec.data_bits, 8);
        assert_eq!(spec.parity, "none");
    }

    struct StartupGateProvider {
        writes: Arc<Mutex<Vec<u8>>>,
        pending: Arc<AtomicBool>,
        barrier: Arc<AtomicU64>,
    }
    impl ConnectionProvider for StartupGateProvider {
        fn write(&self, data: &[u8]) -> opsterm_core::error::AppResult<()> {
            self.writes.lock().unwrap().extend_from_slice(data);
            Ok(())
        }
        fn resize(&self, _: TerminalDimensions) -> opsterm_core::error::AppResult<()> {
            Ok(())
        }
        fn kill(&self) -> opsterm_core::error::AppResult<()> {
            Ok(())
        }
        fn take_reader(&self) -> opsterm_core::error::AppResult<Box<dyn Read + Send>> {
            Ok(Box::new(std::io::empty()))
        }
        fn is_alive(&self) -> bool {
            true
        }
        fn is_authenticating(&self) -> bool {
            self.pending.load(Ordering::Acquire)
        }
        fn authentication_output_barrier(&self) -> Option<u64> {
            match self.barrier.load(Ordering::Acquire) {
                0 => None,
                value => Some(value),
            }
        }
    }

    #[test]
    fn regression_pager_rejects_rendered_pre_auth_banner_behind_output_barrier() {
        let mut app = test_app();
        let writes = Arc::new(Mutex::new(Vec::new()));
        let pending = Arc::new(AtomicBool::new(true));
        let barrier = Arc::new(AtomicU64::new(0));
        let provider = StartupGateProvider {
            writes: writes.clone(),
            pending: pending.clone(),
            barrier: barrier.clone(),
        };
        let mut session = Session::new(
            "Huawei".into(),
            Box::new(provider),
            80,
            24,
            None,
            Origin::Local,
        );
        let target = session.id;
        session.processor.advance(&mut session.term, b"<BR-APJI> ");
        app.sessions.push(session);
        let saved = saved_ssh(
            &app.db,
            "Huawei",
            Some(serde_json::json!({"pager":"huawei"})),
        );
        app.apply_pager(&saved, target);
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        // The transport finished its answers, but UI output is still behind it.
        barrier.store(64, Ordering::Release);
        pending.store(false, Ordering::Release);
        app.tick_runner();
        assert!(
            writes.lock().unwrap().is_empty(),
            "stale banner must not release pager while credential output is queued"
        );
        let session = &mut app.sessions[0];
        session
            .processor
            .advance(&mut session.term, b"\r\nPassword : ");
        session.output_bytes = 64;
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        let session = &mut app.sessions[0];
        session
            .processor
            .advance(&mut session.term, b"\r\n<BR-APJI> ");
        session.output_bytes += 13;
        app.tick_runner();
        assert_eq!(&*writes.lock().unwrap(), b"screen-length 0 temporary\r");
    }

    #[test]
    fn regression_invalid_saved_startup_script_cancels_pending_pager() {
        for script in [
            "waitfor [ 100".to_owned(),
            "sendline display version\n".repeat(1025),
        ] {
            let mut app = test_app();
            let (mut session, writes) = test_session(std::io::empty());
            session.processor.advance(&mut session.term, b"<BR-APJI> ");
            let target = session.id;
            app.sessions.push(session);
            let saved = saved_ssh(
                &app.db,
                "Huawei",
                Some(serde_json::json!({"pager":"huawei"})),
            );
            app.apply_pager(&saved, target);
            app.start_runner_for(target, &script);
            app.tick_runner();
            assert!(
                writes.lock().unwrap().is_empty(),
                "invalid startup script must cancel automatic pager actions"
            );
        }
    }

    #[test]
    fn regression_pager_waits_for_authenticated_cli_instead_of_elapsed_time() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        let target = session.id;
        app.sessions.push(session);
        let saved = saved_ssh(
            &app.db,
            "Huawei",
            Some(serde_json::json!({"pager":"huawei"})),
        );
        app.apply_pager(&saved, target);
        let session = &mut app.sessions[0];
        session.processor.advance(&mut session.term, b"Username: ");
        std::thread::sleep(Duration::from_millis(1700));
        app.tick_runner();
        assert!(
            writes.lock().unwrap().is_empty(),
            "pager must not be sent into a login prompt even after 1.5 seconds"
        );
        let session = &mut app.sessions[0];
        session
            .processor
            .advance(&mut session.term, b"\r\nPassword: ");
        app.tick_runner();
        assert!(writes.lock().unwrap().is_empty());
        let session = &mut app.sessions[0];
        session
            .processor
            .advance(&mut session.term, b"\r\n<BR-APJI> ");
        app.tick_runner();
        assert_eq!(&*writes.lock().unwrap(), b"screen-length 0 temporary\r");
        app.tick_runner();
        assert_eq!(
            &*writes.lock().unwrap(),
            b"screen-length 0 temporary\r",
            "pager is one-shot"
        );
    }

    #[test]
    fn regression_blank_saved_username_uses_credential_username() {
        let mut app = test_app();
        let _release = hold_connection_workers(&mut app);
        app.db
            .upsert_credential("fixture-credential", Some("fixture-user"), "password", &[])
            .unwrap();
        let mut saved = saved_ssh(&app.db, "Huawei", None);
        saved.protocol = "telnet".into();
        saved.username = Some(String::new());
        saved.credential_ref = Some("fixture-credential".into());
        app.open_saved(&saved);
        let request = &app.queued_connections.back().expect("queued").request;
        assert!(
            matches!(&request.origin, Origin::Telnet(spec) if spec.username.as_deref() == Some("fixture-user")),
            "empty saved username must not hide the credential username"
        );
        app.open_saved(&saved);
        assert_eq!(
            app.sessions.len(),
            1,
            "second device click must reuse the opening tab"
        );
        assert_eq!(app.queued_connections.len(), 1);
    }

    #[test]
    fn pager_presets_map_correctly() {
        let ov = Some(serde_json::json!({ "pager": "huawei" }));
        assert_eq!(
            pager_command(&ov).as_deref(),
            Some("screen-length 0 temporary")
        );
        let ov = Some(serde_json::json!({ "pager": "custom", "pagerCommand": "foo bar" }));
        assert_eq!(pager_command(&ov).as_deref(), Some("foo bar"));
        assert!(pager_command(&None).is_none());
    }

    #[test]
    fn ctrl_k_opens_command_palette_and_filters_actions() {
        let mut app = test_app();
        app.fonts_ready = true;
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
            modifiers: egui::Modifiers::CTRL,
            events: vec![egui::Event::Key {
                key: egui::Key::K,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| app.show(ui));
        assert!(app.command_palette.is_some());
        let matches = app.command_palette_entries("iso net");
        assert!(matches.iter().any(|e| matches!(
            e.action,
            command_palette::PaletteAction::OpenToolbox(net_tools::ToolTab::IsoNet)
        )));
    }

    #[test]
    fn favorites_and_protocol_filters_narrow_device_list() {
        let mut app = test_app();
        let ssh = saved_ssh(&app.db, "PE-JKT-01", None);
        let mut tel_input: SavedSessionInput = serde_json::from_value(serde_json::json!({
            "name": "SW-LAB-01", "host": "10.0.0.2", "protocol": "telnet", "port": 23
        }))
        .unwrap();
        tel_input.is_favorite = true;
        let _tel = app.db.upsert_session(&tel_input).unwrap();
        app.refresh_devices();
        assert_eq!(app.device_indices.len(), 2);

        app.protocol_filter = ProtocolFilter::Telnet;
        app.refilter_devices();
        assert_eq!(app.device_indices.len(), 1);
        assert_eq!(app.devices[app.device_indices[0]].name, "SW-LAB-01");

        app.protocol_filter = ProtocolFilter::All;
        app.sidebar_tab = SidebarTab::Favorites;
        app.refilter_devices();
        assert_eq!(app.device_indices.len(), 1);
        assert_eq!(app.devices[app.device_indices[0]].name, "SW-LAB-01");

        let ssh_idx = app.devices.iter().position(|d| d.id == ssh.id).unwrap();
        app.toggle_favorite(ssh_idx);
        app.refilter_devices();
        assert_eq!(app.device_indices.len(), 2);
    }

    #[test]
    fn search_match_lines_supports_case_and_regex() {
        let (mut session, _writes) = test_session(std::io::empty());
        session.processor.advance(
            &mut session.term,
            b"BGP peer 10.0.0.1 Established\r\nbgp peer 10.0.0.2 Idle\r\n",
        );
        let insensitive = session.search_match_lines("bgp", false, false);
        assert_eq!(insensitive.len(), 2);
        let sensitive = session.search_match_lines("BGP", true, false);
        assert_eq!(sensitive.len(), 1);
        let regex_hits = session.search_match_lines(r"10\.0\.0\.[12]", false, true);
        assert_eq!(regex_hits.len(), 2);
    }

    #[test]
    fn command_template_prompt_and_high_risk_confirmation() {
        let mut app = test_app();
        let (session, writes) = test_session(std::io::empty());
        app.sessions.push(session);
        let templated = Command {
            id: "1".into(),
            group_id: None,
            name: "Ping peer".into(),
            content: "ping {{ip}} count {{n}}".into(),
            vendor_profile: None,
            execute_mode: "send".into(),
            risk_level: "low".into(),
            variables: serde_json::json!({}),
            tags: vec![],
            created_at: String::new(),
            updated_at: String::new(),
        };
        app.trigger_saved_command(&templated);
        assert!(app.template_prompt.is_some());
        assert_eq!(
            app.template_prompt.as_ref().unwrap().variables,
            vec!["ip", "n"]
        );

        let risky = Command {
            id: "2".into(),
            group_id: None,
            name: "Reload router".into(),
            content: "request system reboot".into(),
            vendor_profile: None,
            execute_mode: "send".into(),
            risk_level: "high".into(),
            variables: serde_json::json!({}),
            tags: vec![],
            created_at: String::new(),
            updated_at: String::new(),
        };
        app.trigger_saved_command(&risky);
        assert!(app.risk_confirm.is_some());
        assert!(writes.lock().unwrap().is_empty());
    }

    #[test]
    fn ui_density_survives_settings_save_and_reload() {
        // Read the persisted record directly: reloading through
        // `load_ui_settings` would flip the process-wide density and race
        // with layout tests running in parallel.
        let mut app = test_app();
        app.ui_settings.density = UiDensity::Standard;
        app.ui_settings.theme = theme_name(app.theme_idx).into();
        let _ = app.db.save_named_setting("ui.egui", &app.ui_settings);
        let loaded = app
            .db
            .load_named_setting::<UiSettings>("ui.egui")
            .unwrap()
            .unwrap();
        assert_eq!(loaded.density, UiDensity::Standard);
    }

    #[test]
    fn composer_history_cycles_without_panicking() {
        let mut app = test_app();
        app.push_command_history("show bgp summary");
        app.push_command_history("show isis adjacency");
        app.navigate_command_history(true);
        assert_eq!(app.command, "show isis adjacency");
        app.navigate_command_history(true);
        assert_eq!(app.command, "show bgp summary");
        app.navigate_command_history(false);
        assert_eq!(app.command, "show isis adjacency");
        app.navigate_command_history(false);
        assert!(app.command.is_empty());
    }

    #[test]
    fn sync_input_mirrors_keystrokes_to_selected_sessions() {
        let mut app = test_app();
        let (mut a, wa) = test_session(std::io::empty());
        let (mut b, wb) = test_session(std::io::empty());
        let (mut c, wc) = test_session(std::io::empty());
        a.broadcast_selected = true;
        b.broadcast_selected = true;
        c.broadcast_selected = false;
        app.sessions.extend([a, b, c]);
        app.active = 0;

        app.sync_input = false;
        app.write_terminal_input(0, b"a");
        assert_eq!(*wa.lock().unwrap(), b"a");
        assert!(wb.lock().unwrap().is_empty());

        app.sync_input = true;
        app.write_terminal_input(0, b"show ver\r");
        assert_eq!(*wa.lock().unwrap(), b"ashow ver\r");
        assert_eq!(*wb.lock().unwrap(), b"show ver\r");
        assert!(wc.lock().unwrap().is_empty());
    }

    #[test]
    fn tab_color_auto_detects_environment_tags() {
        assert_eq!(TabColor::from_tags(&["prod".into()]), TabColor::Red);
        assert_eq!(TabColor::from_tags(&["core".into()]), TabColor::Blue);
        assert_eq!(TabColor::from_tags(&["lab".into()]), TabColor::Green);
        assert_eq!(TabColor::from_tags(&["staging".into()]), TabColor::Amber);
        assert_eq!(TabColor::from_tags(&["edge".into()]), TabColor::Purple);
        assert_eq!(TabColor::from_tags(&["misc".into()]), TabColor::None);
    }

    #[test]
    fn folder_connect_all_opens_nested_devices_and_optionally_grid() {
        let mut app = test_app();
        let root = app
            .db
            .upsert_folder(&FolderInput {
                id: None,
                parent_id: None,
                name: "Jakarta".into(),
                sort_order: None,
            })
            .unwrap();
        let sub = app
            .db
            .upsert_folder(&FolderInput {
                id: None,
                parent_id: Some(root.id.clone()),
                name: "Core".into(),
                sort_order: None,
            })
            .unwrap();
        for (name, fid) in [("PE-01", root.id.clone()), ("PE-02", sub.id.clone())] {
            let input: SavedSessionInput = serde_json::from_value(serde_json::json!({
                "name": name, "host": "10.0.0.1", "protocol": "ssh", "port": 22, "folderId": fid
            }))
            .unwrap();
            app.db.upsert_session(&input).unwrap();
        }
        app.refresh_folders();
        app.refresh_devices();
        app.connect_folder(&root.id, true);
        assert_eq!(app.sessions.len(), 2);
        assert!(app.grid);
    }

    #[test]
    fn extract_network_target_parses_ipv4_ipv6_cidr_and_hostnames() {
        assert_eq!(
            extract_network_target("10.255.0.1/30,"),
            Some(("10.255.0.1".into(), Some(30), false))
        );
        assert_eq!(
            extract_network_target("2001:db8::1/64"),
            Some(("2001:db8::1".into(), Some(64), true))
        );
        assert_eq!(
            extract_network_target("pe-jkt-01.core.net"),
            Some(("pe-jkt-01.core.net".into(), None, false))
        );
        assert!(extract_network_target("just-a-word").is_none());
    }

    #[test]
    fn multiline_paste_detection_ignores_single_line() {
        assert!(!is_multiline_paste("show bgp summary\n"));
        assert!(!is_multiline_paste("single line"));
        assert!(is_multiline_paste(
            "configure\nset system host-name pe-01\n"
        ));
    }

    #[test]
    fn rich_workspace_saves_and_restores_layout_mode_and_ratio() {
        let mut app = test_app();
        app.split = true;
        app.split_dir = SplitDirection::Horizontal;
        app.split_ratio = 0.65;
        app.ws_name = "Core Split".into();
        app.save_workspace();
        let saved = app
            .workspaces
            .first()
            .expect("saved workspace")
            .layout
            .clone();
        app.split = false;
        app.split_ratio = 0.5;
        app.restore_workspace(&saved);
        assert!(app.split);
        assert_eq!(app.split_dir, SplitDirection::Horizontal);
        assert!((app.split_ratio - 0.65).abs() < 0.01);
    }

    #[test]
    fn unread_activity_tracks_background_output_and_clears_on_focus() {
        let mut app = test_app();
        let (a, _) = test_session(std::io::empty());
        let (mut b, _) = test_session(std::io::empty());
        b.unread_activity = true;
        app.sessions.extend([a, b]);
        app.active = 0;
        assert!(app.sessions[1].unread_activity);
        app.focus_tab(1);
        assert_eq!(app.active, 1);
        assert!(!app.sessions[1].unread_activity);
    }

    fn text_rects(out: &egui::FullOutput, needle: &str) -> Vec<Rect> {
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().contains(needle) => {
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn regression_split_terminal_text_never_paints_over_pane_header() {
        let mut app = test_app();
        app.fonts_ready = true;
        let (a, _) = test_session(std::io::empty());
        let (mut b, _) = test_session(std::io::empty());
        b.processor.advance(&mut b.term, b"JUNOS-BANNER-LINE\r\n");
        app.sessions.extend([a, b]);
        app.split = true;
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0))),
            ..Default::default()
        };
        let _ = ctx.run_ui(input(), |ui| app.show(ui));
        let out = ctx.run_ui(input(), |ui| app.show(ui));
        let swap = text_rects(&out, "Swap");
        let banner = text_rects(&out, "JUNOS-BANNER-LINE");
        assert!(!swap.is_empty(), "split header controls must render");
        assert!(!banner.is_empty(), "terminal text must render");
        assert!(
            banner[0].top() >= swap[0].bottom(),
            "terminal row {:?} overlaps the pane header {:?}",
            banner[0],
            swap[0]
        );
    }

    #[test]
    fn regression_clicking_the_second_split_pane_does_not_swap_panes() {
        let mut app = test_app();
        for _ in 0..3 {
            app.sessions.push(test_session(std::io::empty()).0);
        }
        let ids: Vec<u64> = app.sessions.iter().map(|s| s.id).collect();
        app.split = true;
        app.active = 0;
        assert_eq!(app.resolve_split_panes(), Some((0, 1)));
        // Focusing the right pane must keep the layout where it is.
        app.focus_tab(1);
        assert_eq!(app.resolve_split_panes(), Some((0, 1)));
        app.focus_tab(0);
        assert_eq!(app.resolve_split_panes(), Some((0, 1)));
        // A hidden tab picked from the tab bar replaces the first pane only.
        app.focus_tab(2);
        assert_eq!(app.resolve_split_panes(), Some((2, 1)));
        // Explicit swap and pane assignment are honoured.
        app.apply_pane_actions(vec![PaneAction::Swap]);
        assert_eq!(app.resolve_split_panes(), Some((1, 2)));
        app.apply_pane_actions(vec![PaneAction::Assign(PaneKind::SplitSecondary, 0)]);
        assert_eq!(app.split_panes, Some((ids[1], ids[0])));
        // Panes follow their sessions when tabs are reordered.
        app.move_tab(0, 2);
        let (first, second) = app.resolve_split_panes().unwrap();
        assert_eq!(app.sessions[first].id, ids[1]);
        assert_eq!(app.sessions[second].id, ids[0]);
    }

    #[test]
    fn grid_and_split_rects_fill_the_area_without_overlap() {
        let area = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(900.0, 600.0));
        for count in 1..=6 {
            let rects = grid_rects(area, count, PANE_GAP);
            assert_eq!(rects.len(), count);
            for (i, a) in rects.iter().enumerate() {
                assert!(area.expand(0.5).contains_rect(*a), "{count}: {a:?} escapes");
                for b in rects.iter().skip(i + 1) {
                    assert!(
                        a.intersect(*b).area() <= 0.0 || !a.intersects(*b),
                        "{count}: {a:?} overlaps {b:?}"
                    );
                }
            }
        }
        // Three panes: no empty cell, last row stretches full width.
        let three = grid_rects(area, 3, PANE_GAP);
        assert!((three[2].width() - area.width()).abs() < 1.0);
        for dir in [SplitDirection::Vertical, SplitDirection::Horizontal] {
            let (a, d, b) = split_rects(area, dir, 0.5, 6.0);
            assert!(!a.intersects(b));
            assert!(area.expand(0.5).contains_rect(a) && area.expand(0.5).contains_rect(b));
            assert!(d.width() > 0.0 && d.height() > 0.0);
        }
    }

    #[test]
    fn regression_hover_does_not_highlight_blank_cells() {
        let (mut session, _) = test_session(std::io::empty());
        session
            .processor
            .advance(&mut session.term, b"show route\r\n");
        assert!(session.hover_word(0, 0).is_some());
        assert_eq!(session.hover_word(0, 4), None, "space between words");
        assert_eq!(session.hover_word(5, 10), None, "empty row");
    }

    /// Every non-ASCII symbol in UI code must exist in the fonts bundled with
    /// the binary (egui's defaults, always appended as a fallback), otherwise it
    /// renders as an empty box ("tofu") wherever no extra system font covers
    /// it. System fonts are deliberately excluded so the result is identical on
    /// every machine and CI runner.
    #[test]
    fn regression_ui_symbols_have_glyphs_in_the_bundled_font() {
        let ctx = egui::Context::default();
        ctx.set_fonts(egui::FontDefinitions::default());
        for _ in 0..2 {
            let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        }
        let sources = [
            ("main.rs", include_str!("main.rs")),
            ("device_list.rs", include_str!("device_list.rs")),
            ("ui_kit.rs", include_str!("ui_kit.rs")),
            ("appearance.rs", include_str!("appearance.rs")),
            (
                "close_confirmation.rs",
                include_str!("close_confirmation.rs"),
            ),
            ("command_input.rs", include_str!("command_input.rs")),
            ("command_palette.rs", include_str!("command_palette.rs")),
            ("net_tools.rs", include_str!("net_tools.rs")),
            ("noc_diff.rs", include_str!("noc_diff.rs")),
            ("cli_intel.rs", include_str!("cli_intel.rs")),
            ("ssh_trust.rs", include_str!("ssh_trust.rs")),
            ("netbox_sync.rs", include_str!("netbox_sync.rs")),
            ("batch_audit.rs", include_str!("batch_audit.rs")),
            ("remote_files.rs", include_str!("remote_files.rs")),
            ("update.rs", include_str!("update.rs")),
        ];
        let mut missing = Vec::new();
        ctx.fonts_mut(|fonts| {
            for (name, source) in sources {
                let code = source.split("#[cfg(test)]\nmod tests").next().unwrap();
                for (line_no, line) in code.lines().enumerate() {
                    let line = line.split("//").next().unwrap_or("");
                    for ch in line.chars().filter(|c| !c.is_ascii()) {
                        if !fonts.has_glyph(&FontId::proportional(13.0), ch) {
                            missing.push(format!("{name}:{} {ch:?}", line_no + 1));
                        }
                    }
                }
            }
        });
        assert!(missing.is_empty(), "symbols without a glyph: {missing:?}");
    }

    #[test]
    fn split_and_grid_fall_back_when_only_one_tab_is_open() {
        let mut app = test_app();
        app.fonts_ready = true;
        app.sessions.push(test_session(std::io::empty()).0);
        app.split = true;
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
                ..Default::default()
            },
            |ui| app.show(ui),
        );
        assert!(!app.split && !app.grid);
    }

    #[test]
    fn snapshot_diff_captures_last_command_block_and_diffs() {
        let mut app = test_app();
        let (mut sess, _) = test_session(std::io::empty());
        sess.processor.advance(
            &mut sess.term,
            b"aryo@BR-APJII> show bgp summary\r\n10.0.0.1  65001  Established\r\naryo@BR-APJII> ",
        );
        app.sessions.push(sess);
        app.capture_snapshot_from_active(true);
        assert_eq!(app.diff_window.snapshots.len(), 1);
        assert!(app.diff_window.snapshots[0]
            .content
            .contains("10.0.0.1  65001  Established"));

        {
            let s = &mut app.sessions[0];
            s.processor.advance(
                &mut s.term,
                b"show bgp summary\r\n10.0.0.1  65001  Active\r\naryo@BR-APJII> ",
            );
        }
        app.capture_snapshot_from_active(true);
        assert_eq!(app.diff_window.snapshots.len(), 2);
        let diff = noc_diff::compute_diff(
            &app.diff_window.snapshots[0].content,
            &app.diff_window.snapshots[1].content,
            true,
        );
        assert_eq!(diff.changed, 1);
    }

    #[test]
    fn live_alert_trigger_flags_session_and_records_timestamps() {
        let mut app = test_app();
        let (s1, _) = test_session(std::io::empty());
        let (s2, _) = test_session(std::io::Cursor::new(
            b"Dec 17 09:50:00 BR-IDC rpd: BGP_IO_ERROR peer 10.1.255.2\r\n".to_vec(),
        ));
        app.sessions.push(s1);
        app.sessions.push(s2);
        app.active = 0;
        std::thread::sleep(Duration::from_millis(30));
        app.pump_sessions();
        app.pump_sessions();
        assert_eq!(app.sessions[1].alert_hit.as_deref(), Some("BGP_IO_ERROR"));
        assert!(app.sessions[1].timestamp_for_line(0).is_some());
        assert!(app.sessions[1]
            .scrollback_with_timestamps()
            .contains("BGP_IO_ERROR"));
    }

    #[test]
    fn ssh_config_and_netbox_sync_populate_folders_and_devices() {
        let mut app = test_app();
        let cfg = "Host br-apjii\n  HostName 43.252.157.251\n  User aryo\n";
        let entries = opsterm_core::host_trust::parse_ssh_config(cfg);
        app.import_ssh_config_entries(entries);
        assert_eq!(app.devices.len(), 1);
        assert_eq!(app.devices[0].host, "43.252.157.251");

        let nb_items = vec![netbox_sync::NetboxDevicePreview {
            name: "PE-CYBER".into(),
            host: "10.21.10.254".into(),
            folder_name: "MPLS ROUTER".into(),
            vendor_pager: "juniper",
            vendor_backspace: "del",
            tags: vec!["netbox".into(), "mpls".into()],
            notes: "Synced from NetBox".into(),
        }];
        app.sync_netbox_devices(nb_items, Some("aryo".into()), None);
        assert_eq!(app.devices.len(), 2);
        assert!(app.folders.iter().any(|f| f.name == "MPLS ROUTER"));
    }

    #[test]
    fn hint_mode_scans_screen_tokens_without_leaking_keys_to_pty() {
        let mut app = test_app();
        let (mut sess, writes) = test_session(std::io::empty());
        sess.processor
            .advance(&mut sess.term, b"Peer 10.24.111.1 on xe-0/0/1.0\r\n");
        app.sessions.push(sess);
        app.open_hint_mode();
        let state = app.hint_mode.as_ref().expect("hint mode opened");
        assert_eq!(state.targets.len(), 2);
        let first_code = state.targets[0].code.clone();

        let ctx = egui::Context::default();
        let _ = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Text(first_code)],
                ..Default::default()
            },
            |ui| app.show(ui),
        );
        assert!(
            writes.lock().unwrap().is_empty(),
            "hint letters must not reach PTY"
        );
        assert!(app
            .hint_mode
            .as_ref()
            .and_then(|h| h.picked.as_ref())
            .is_some_and(|p| p.text == "10.24.111.1"));
    }

    #[test]
    fn smoke_native_update_coordinates_hit_help_and_update_buttons() {
        let mut app = test_app();
        let ctx = egui::Context::default();
        app.install_selected_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0));
        let run_frame = |app: &mut App, events: Vec<egui::Event>| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| app.show(ui),
            )
        };
        let find_text = |out: &egui::FullOutput, needle: &str| -> Option<Rect> {
            out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == needle => {
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            })
        };
        let _ = run_frame(&mut app, vec![]);
        let out = run_frame(&mut app, vec![]);
        let help_rect = find_text(&out, "Help").expect("Help menu");

        // Click Help to open menu
        let hp = help_rect.center();
        for pressed in [true, false] {
            let _ = run_frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(hp),
                    egui::Event::PointerButton {
                        pos: hp,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let out_menu = run_frame(&mut app, vec![]);
        let check_rect = find_text(&out_menu, "Check for updates…").expect("Check for updates");

        // Now show Software update window in both `known` and `unknown` states
        let sample_avail = update::Available {
            version: semver::Version::parse("0.1.25").unwrap(),
            notes: String::new(),
            asset_key: "linux-x86_64".into(),
            asset: update::Asset {
                url: "file:///tmp/x".into(),
                size: 12_000_000,
                sha256: "0".repeat(64),
                signature: "sig".into(),
            },
            rebuilt: true,
            installed_path: None,
        };
        app.updater.show = true;
        app.updater.message = "Update already installed. Restart OpsTerm to use it.".into();
        app.updater.available = Some(sample_avail.clone());
        app.updater.installed = Some(std::path::PathBuf::from("/tmp/opsterm-known"));
        let _ = run_frame(&mut app, vec![]);
        let out_known = run_frame(&mut app, vec![]);
        let restart_rect = find_text(&out_known, "Restart now").expect("Restart now");

        app.updater.installed = None;
        app.updater.message = "Update v0.1.25 is available.".into();
        let _ = run_frame(&mut app, vec![]);
        let out_unknown = run_frame(&mut app, vec![]);
        let install_rect = find_text(&out_unknown, "Install update").expect("Install update");
        assert!(help_rect.expand(6.0).contains(Pos2::new(326.0, 17.0)));
        assert!(check_rect.expand(6.0).contains(Pos2::new(372.0, 48.0)));
        assert!(restart_rect.expand(6.0).contains(Pos2::new(68.0, 215.0)));
        assert!(install_rect.expand(6.0).contains(Pos2::new(68.0, 232.0)));
    }

    #[test]
    fn smoke_close_tab_coordinate_closes_first_tab() {
        let mut app = test_app();
        let mut first = idle_test_session();
        first.title = "Local Shell".into();
        let mut second = idle_test_session();
        second.title = "second".into();
        app.sessions.push(first);
        app.sessions.push(second);

        let ctx = egui::Context::default();
        app.install_selected_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0));
        let run_frame = |app: &mut App, events: Vec<egui::Event>| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| app.show(ui),
            )
        };
        let _ = run_frame(&mut app, vec![]);
        let _ = run_frame(&mut app, vec![]);
        let close_pos = Pos2::new(124.0, 50.0);
        for pressed in [true, false] {
            let _ = run_frame(
                &mut app,
                vec![
                    egui::Event::PointerMoved(close_pos),
                    egui::Event::PointerButton {
                        pos: close_pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let _ = run_frame(&mut app, vec![]);
        assert_eq!(app.sessions.len(), 1);
        assert_eq!(app.sessions[0].title, "second");
    }

    #[test]
    fn floating_find_bar_renders_top_right_in_single_split_and_grid_without_pty_resize() {
        let mut app = test_app();
        app.sessions.push(test_session(std::io::empty()).0);
        app.sessions.push(test_session(std::io::empty()).0);
        app.active = 1;

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1180.0, 760.0));
        let run_frame = |app: &mut App| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| app.show(ui),
            )
        };
        fn find_shape_text(shape: &egui::Shape, needle: &str) -> Option<Pos2> {
            match shape {
                egui::Shape::Text(t) if t.galley.text() == needle => Some(t.pos),
                egui::Shape::Vec(inner) => inner.iter().find_map(|s| find_shape_text(s, needle)),
                _ => None,
            }
        }
        let has_find_pill = |out: &egui::FullOutput| -> Option<Pos2> {
            out.shapes
                .iter()
                .find_map(|s| find_shape_text(&s.shape, "Aa"))
        };

        let _ = run_frame(&mut app);
        let _ = run_frame(&mut app);
        let before_dims = (app.sessions[1].cols, app.sessions[1].rows);
        assert!(before_dims.0 > 20 && before_dims.1 > 5);

        app.toggle_find_bar();
        assert!(app.search_open);
        let _ = run_frame(&mut app);
        let out_single = run_frame(&mut app);
        assert_eq!(
            (app.sessions[1].cols, app.sessions[1].rows),
            before_dims,
            "floating Find bar must not trigger PTY resize"
        );
        let pos_single = has_find_pill(&out_single).expect("Find bar visible in Single mode");
        assert!(
            pos_single.x > 700.0,
            "Find bar must float on the right, got {pos_single:?}"
        );

        app.split = true;
        let out_split = run_frame(&mut app);
        assert!(
            has_find_pill(&out_split).is_some(),
            "Find bar visible in Split mode"
        );

        app.split = false;
        app.grid = true;
        let out_grid = run_frame(&mut app);
        assert!(
            has_find_pill(&out_grid).is_some(),
            "Find bar visible in Grid mode"
        );
    }

    #[test]
    fn ssh_host_key_pty_exit_and_interactive_prompt_are_handled_automatically() {
        let mut app = test_app();
        let dead_alive = Arc::new(AtomicBool::new(false));
        let provider = TestProvider {
            reader: Mutex::new(Some(Box::new(std::io::Cursor::new(
                b"Host key verification failed.\r\n".to_vec(),
            )))),
            writes: Arc::new(Mutex::new(Vec::new())),
            alive: dead_alive,
        };
        let ssh_spec = SshSpec {
            host: "127.0.0.1".into(),
            port: 1,
            username: Some("admin".into()),
            identity_file: None,
            proxy_jump: None,
            name: Some("BR-TEST".into()),
            term: None,
            connect_timeout: Some(1),
            server_alive_interval: None,
            x11_forwarding: false,
            forward_agent: false,
            compression: false,
            certificate_file: None,
            pkcs11_provider: None,
            engine: None,
            legacy_crypto: false,
            password: None,
        };
        let sess = Session::new(
            "BR-TEST".into(),
            Box::new(provider),
            80,
            24,
            None,
            Origin::Ssh(ssh_spec.clone()),
        );
        app.sessions.push(sess);
        std::thread::sleep(Duration::from_millis(30));
        app.pump_sessions();
        assert!(
            app.host_key_prompt.is_some(),
            "exited SSH PTY with Host key verification failed must auto-open trust modal"
        );

        // Verify interactive prompt detection & one-shot approved SHA256 reply.
        let (mut interactive, writes) = test_session(std::io::Cursor::new(
            b"The authenticity of host '10.24.10.1' can't be established.\r\nED25519 key fingerprint is SHA256:abcDEF123_-xyz.\r\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ".to_vec(),
        ));
        interactive.origin = Origin::Ssh(ssh_spec);
        interactive.pending_interactive_fp = Some("SHA256:abcDEF123_-xyz".into());
        app.sessions.clear();
        app.sessions.push(interactive);
        std::thread::sleep(Duration::from_millis(30));
        app.pump_sessions();
        let sent = String::from_utf8_lossy(&writes.lock().unwrap()).into_owned();
        assert_eq!(sent, "SHA256:abcDEF123_-xyz\r");
        assert!(app.sessions[0].pending_interactive_fp.is_none());
    }

    #[test]
    fn offline_session_freezes_elapsed_timer() {
        let (mut sess, _) = test_session(std::io::empty());
        let start = Instant::now() - Duration::from_secs(90);
        sess.connected_at = start;
        sess.ended_at = Some(start + Duration::from_secs(14));
        assert_eq!(sess.elapsed_secs(), 14);
    }

    #[test]
    fn reconnect_preserves_scrollback_output_and_injects_divider() {
        let mut app = test_app();
        let (mut old, _) = test_session(std::io::empty());
        old.processor.advance(
            &mut old.term,
            b"BGP Peer 10.21.10.1 Established
",
        );
        old.output_bytes = 33;
        old.reconnect_tracker.attempt = 2;
        let target_id = old.id;
        app.sessions.push(old);

        let provider = TestProvider {
            reader: Mutex::new(Some(Box::new(std::io::empty()))),
            writes: Arc::new(Mutex::new(Vec::new())),
            alive: Arc::new(AtomicBool::new(true)),
        };
        app.pending_connections.push(connections::Pending {
            request: connections::Request {
                title: "PE-CYBER".into(),
                origin: Origin::Local,
                saved: None,
                secret: None,
                approved_host_key_fp: None,
                target: Some(target_id),
                dims: TerminalDimensions { cols: 80, rows: 24 },
            },
            task: background::Task::spawn(move || {
                Ok(connections::OpenedProvider(Some(Box::new(provider)), None))
            })
            .unwrap(),
        });
        poll_until_connections_finish(&mut app);
        let preserved = app.sessions[0].full_scrollback_text();
        assert!(preserved.contains("BGP Peer 10.21.10.1 Established"));
        assert!(preserved.contains("Session reconnected (auto-retry #2)"));
    }

    #[test]
    fn legacy_crypto_auto_fallback_persists_override_and_updates_session_spec() {
        let mut app = test_app();
        let _blockers = hold_connection_workers(&mut app);
        let saved = saved_ssh(&app.db, "OLD-CISCO", None);
        app.refresh_devices();

        let (mut sess, _) = test_session(std::io::empty());
        sess.saved_id = Some(saved.id.clone());
        sess.origin = Origin::Ssh(app.ssh_spec_for_saved(&saved));
        sess.exited = true;
        app.sessions.push(sess);

        app.enable_legacy_crypto_and_retry(0);
        let Origin::Ssh(ref updated_spec) = app.sessions[0].origin else {
            panic!("expected SSH origin");
        };
        assert!(updated_spec.legacy_crypto);
        let reloaded = app.db.get_session(&saved.id).unwrap();
        assert_eq!(
            reloaded
                .settings_override
                .as_ref()
                .and_then(|o| o.get("legacyCrypto"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn crash_recovery_snapshot_saves_and_restores_layout_without_secrets() {
        let mut app = test_app();
        let _blockers = hold_connection_workers(&mut app);
        let d1 = saved_ssh(&app.db, "PE-01", None);
        let d2 = saved_ssh(&app.db, "PE-02", None);
        app.refresh_devices();

        let (mut s1, _) = test_session(std::io::empty());
        s1.saved_id = Some(d1.id.clone());
        s1.title = "PE-01".into();
        let (mut s2, _) = test_session(std::io::empty());
        s2.saved_id = Some(d2.id.clone());
        s2.title = "PE-02".into();
        app.sessions.push(s1);
        app.sessions.push(s2);
        app.split = true;
        app.split_dir = SplitDirection::Horizontal;
        app.split_ratio = 0.62;
        app.sync_crash_recovery_snapshot();

        let loaded = app
            .db
            .load_named_setting::<session_stability::CrashRecoverySnapshot>(
                session_stability::CRASH_RECOVERY_SETTING_KEY,
            )
            .unwrap()
            .expect("snapshot saved");
        assert_eq!(loaded.tabs.len(), 2);
        assert_eq!(loaded.layout, "split_h");

        app.sessions.clear();
        app.split = false;
        app.queued_connections.clear();
        app.recoverable_snapshot = Some(loaded);
        app.restore_crash_recovery_snapshot();
        assert_eq!(app.sessions.len(), 2);
        assert!(app.split);
        assert_eq!(app.split_dir, SplitDirection::Horizontal);
    }

    #[test]
    fn stuck_mouse_and_focus_modes_auto_clear_on_alt_screen_exit_idle_shell_and_echo() {
        // 1. Leaving ALT_SCREEN without disabling mouse/focus clears them automatically.
        let (mut sess, _) = test_session(std::io::empty());
        sess.processor.advance(
            &mut sess.term,
            b"\x1b[?1049h\x1b[?1000h\x1b[?1003h\x1b[?1006h\x1b[?1004h",
        );
        sess.reconcile_pointer_modes(true);
        assert!(sess.term.mode().intersects(TermMode::MOUSE_MODE));
        assert!(sess.term.mode().contains(TermMode::FOCUS_IN_OUT));

        sess.processor.advance(&mut sess.term, b"\x1b[?1049l");
        sess.reconcile_pointer_modes(true);
        assert!(!sess.term.mode().intersects(TermMode::MOUSE_MODE));
        assert!(!sess.term.mode().contains(TermMode::FOCUS_IN_OUT));

        // 2. Idle local shell prompt clears stuck inline-TUI mouse/focus modes.
        let mut idle = idle_test_session();
        idle.processor
            .advance(&mut idle.term, b"\x1b[?1003h\x1b[?1006h\x1b[?1004h");
        assert!(idle.term.mode().intersects(TermMode::MOUSE_MODE));
        idle.reconcile_pointer_modes(true);
        assert!(!idle.term.mode().intersects(TermMode::MOUSE_MODE));
        assert!(!idle.term.mode().contains(TermMode::FOCUS_IN_OUT));

        // 3. Remote SSH echoed `^[[<35;10;10M` right after a mouse report auto-disables stuck mode.
        let (mut remote, _) = test_session(std::io::Cursor::new(b"^[[<35;10;10M".to_vec()));
        remote
            .processor
            .advance(&mut remote.term, b"\x1b[?1003h\x1b[?1006h\x1b[?1004h");
        remote.last_mouse_or_focus_sent = Some(Instant::now());
        std::thread::sleep(Duration::from_millis(30));
        let _ = remote.pump_with_alerts(&[], false);
        assert!(!remote.term.mode().intersects(TermMode::MOUSE_MODE));
        assert!(!remote.term.mode().contains(TermMode::FOCUS_IN_OUT));
    }
}
