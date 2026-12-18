//! Smart Log Analyzer / Syslog Demystifier for OpsTerm.
//!
//! Turns noisy router/server session logs, active terminal scrollback, or pasted
//! syslog dumps into a readable incident view with:
//! - Severity filter pills (`CRIT/ERR`, `WARN`, `PROTO`, `INFO`)
//! - Protocol category filter (`BGP`, `BFD`, `OSPF`, `IS-IS`, `MPLS/SR`, `L2VPN`, `IFACE/OPTICS`, `AUTH`)
//! - Smart deduplication / collapsing of repeated flaps (`×47  first → last`)
//! - Instant Incident Summary strip (counts, top flapping IPs/interfaces, plain-language explanations)
//! - Include / exclude filter (substring or regex) + 1-click Markdown summary copy

use crate::cli_intel::strip_ansi_bytes;
use crate::ui_kit::{
    accent, border, card, danger, info, muted, panel, pill, status_pill, text_c, tint, warn,
    CompactButton,
};
use eframe::egui::{self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke};
use regex::Regex;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogSeverity {
    Error,
    Warn,
    Protocol,
    Info,
}

impl LogSeverity {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Error => "ERR",
            Self::Warn => "WARN",
            Self::Protocol => "PROTO",
            Self::Info => "INFO",
        }
    }

    pub fn color(self) -> Color32 {
        match self {
            Self::Error => danger(),
            Self::Warn => warn(),
            Self::Protocol => info(),
            Self::Info => muted(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LogCategory {
    Bgp,
    Bfd,
    Ospf,
    Isis,
    MplsSr,
    L2vpn,
    L3vpn,
    IfaceOptics,
    AuthSsh,
    System,
}

impl LogCategory {
    pub const ALL: [(Self, &'static str); 9] = [
        (Self::Bgp, "BGP"),
        (Self::Bfd, "BFD"),
        (Self::Ospf, "OSPF"),
        (Self::Isis, "IS-IS"),
        (Self::MplsSr, "MPLS/SR"),
        (Self::L2vpn, "L2VPN"),
        (Self::L3vpn, "L3VPN"),
        (Self::IfaceOptics, "IFACE/OPTICS"),
        (Self::AuthSsh, "AUTH/SSH"),
    ];

    pub fn badge(self) -> &'static str {
        match self {
            Self::Bgp => "BGP",
            Self::Bfd => "BFD",
            Self::Ospf => "OSPF",
            Self::Isis => "ISIS",
            Self::MplsSr => "MPLS",
            Self::L2vpn => "L2VPN",
            Self::L3vpn => "L3VPN",
            Self::IfaceOptics => "IFACE",
            Self::AuthSsh => "AUTH",
            Self::System => "SYS",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogSourceTab {
    #[default]
    Files,
    ActiveTab,
    Paste,
}

#[derive(Clone, Debug)]
pub struct AnalyzedLine {
    pub line_no: usize,
    pub clean: String,
    pub severity: LogSeverity,
    pub category: LogCategory,
    pub first_ts: Option<String>,
    pub last_ts: Option<String>,
    pub count: usize,
    pub hint: Option<&'static str>,
}

#[derive(Clone, Debug, Default)]
pub struct IncidentInsight {
    pub title: &'static str,
    pub explanation: &'static str,
    pub count: usize,
    pub is_error: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LogAnalysis {
    pub total_lines: usize,
    pub errors: usize,
    pub warns: usize,
    pub protocol_events: usize,
    pub dedup_saved: usize,
    pub lines: Vec<AnalyzedLine>,
    pub top_entities: Vec<(String, usize)>,
    pub insights: Vec<IncidentInsight>,
}

struct AnalyzerRegexes {
    ts_prefix: Regex,
    entity: Regex,
    error: Regex,
    warn: Regex,
}

fn analyzer_regexes() -> &'static AnalyzerRegexes {
    static RE: OnceLock<AnalyzerRegexes> = OnceLock::new();
    RE.get_or_init(|| AnalyzerRegexes {
        ts_prefix: Regex::new(
            r"^(?:\[)?(?:\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?|(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+\d{1,2}\s+\d{2}:\d{2}:\d{2}(?:\.\d+)?|\d{2}:\d{2}:\d{2}(?:\.\d+)?)(?:\])?\s*[:*-]?\s*",
        )
        .expect("ts prefix"),
        entity: Regex::new(
            r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}|(?:xe-|et-|ge-|fe-|ae|ce|po|Hu|FH|Fo|Te|BE|100GE|40GE|10GE|XGE|Eth-Trunk|Vlanif|Gi|Eth)\d+(?:[/:.-]\d+)*)\b",
        )
        .expect("entity regex"),
        error: Regex::new(
            r"(?i)(?:%[A-Z0-9_-]+-[0-3]-|\b(?:crit(?:ical)?|emerg(?:ency)?|alert|fatal|error|err-disabled|failed|failure|bgp_io_error|hold timer expired|notification|bfd_session_down|bfd[-_ ]?down|ospf_nbr_down|ldp_nbr_down|vc-dn|mtu mismatch|crc|fcs|down|unreachable|timed out|connection refused|authentication failed|host key verification|remote host identification|prefix[- ]limit|cease|panic)\b)",
        )
        .expect("error regex"),
        warn: Regex::new(
            r"(?i)(?:%[A-Z0-9_-]+-4-|\b(?:warn(?:ing)?|flap(?:ping)?|adjchange|link-3-updown|exstart|exchange|2-?way|init|active|idle|dampen(?:ed|ing)|suppress(?:ed)?|retrying|degraded|threshold|rx power|tx power|high temp|loss of signal|los|reset)\b)",
        )
        .expect("warn regex"),
    })
}

const INSIGHT_RULES: &[(&str, &str, &str, bool)] = &[
    (
        "hold timer expired",
        "BGP Hold Timer Expired",
        "Peer stopped sending BGP keepalives. Check underlay reachability, MTU, CPU, or packet loss.",
        true,
    ),
    (
        "prefix-limit",
        "BGP Prefix-Limit Exceeded",
        "Peer advertised more prefixes than the configured maximum. Verify route-policy or raise limit.",
        true,
    ),
    (
        "bgp_io_error",
        "BGP TCP / IO Error",
        "TCP session dropped or reset by peer (often Hold Timer, MD5 mismatch, or link flap).",
        true,
    ),
    (
        "notification",
        "BGP Notification Sent/Received",
        "Explicit BGP teardown with error code/subcode. Decode in Network Toolbox > Decoder.",
        true,
    ),
    (
        "bfd",
        "BFD Session Event / Flap",
        "Fast failure detection triggered. Usually caused by physical link glitch, micro-burst drops, or timer mismatch.",
        true,
    ),
    (
        "exstart",
        "OSPF Stuck in ExStart/Exchange",
        "Classic IP MTU mismatch or duplicate Router-ID between OSPF neighbors.",
        true,
    ),
    (
        "mtu mismatch",
        "MTU Mismatch Detected",
        "Interface or L2VPN pseudowire MTU differs between local and remote ends.",
        true,
    ),
    (
        "vc-dn",
        "L2VPN Pseudowire Down (VC-Dn)",
        "Check VC-ID, encapsulation, MTU, control-word, and MPLS/SR transport LSP to remote PE.",
        true,
    ),
    (
        "crc",
        "CRC / FCS Frame Errors",
        "Physical layer corruption: check dirty fiber, bad patch cord, or failing SFP/QSFP optic.",
        true,
    ),
    (
        "rx power",
        "Optics Rx Power Alarm",
        "Low/high optical receive level. Inspect fiber attenuation, patch panel, and remote Tx.",
        false,
    ),
    (
        "remote host identification",
        "SSH Host Key Changed",
        "Remote router/server SSH key differs from known_hosts (rebuilt device, IP reuse, or MITM).",
        true,
    ),
    (
        "authentication failed",
        "Authentication Failure",
        "Rejected username/password/key or TACACS+/RADIUS server unreachable.",
        true,
    ),
    (
        "adjchange",
        "IGP Adjacency Change",
        "OSPF/IS-IS neighbor transitioned state. Correlate with BFD and interface up/down events.",
        false,
    ),
    (
        "link-3-updown",
        "Interface Link Up/Down",
        "Physical or logical interface changed line protocol state.",
        false,
    ),
];

fn classify_category(lower: &str) -> LogCategory {
    if lower.contains("bfd") {
        LogCategory::Bfd
    } else if lower.contains("bgp") || lower.contains("rpd[") && lower.contains("peer") {
        LogCategory::Bgp
    } else if lower.contains("ospf") {
        LogCategory::Ospf
    } else if lower.contains("isis") || lower.contains("is-is") || lower.contains("clns") {
        LogCategory::Isis
    } else if lower.contains("l2vpn")
        || lower.contains("l2circuit")
        || lower.contains("l2vc")
        || lower.contains("vpls")
        || lower.contains("evpn")
        || lower.contains("vc-dn")
        || lower.contains("xconnect")
    {
        LogCategory::L2vpn
    } else if lower.contains("l3vpn") || lower.contains("vpnv4") || lower.contains("vrf") {
        LogCategory::L3vpn
    } else if lower.contains("mpls")
        || lower.contains("ldp")
        || lower.contains("rsvp")
        || lower.contains("segment-routing")
        || lower.contains("srv6")
        || lower.contains("srgb")
    {
        LogCategory::MplsSr
    } else if lower.contains("transceiver")
        || lower.contains("optics")
        || lower.contains("sfp")
        || lower.contains("qsfp")
        || lower.contains("crc")
        || lower.contains("fcs")
        || lower.contains("link-3-updown")
        || lower.contains("interface")
        || lower.contains("rx power")
        || lower.contains("tx power")
        || lower.contains("snmp_trap_link")
    {
        LogCategory::IfaceOptics
    } else if lower.contains("sshd")
        || lower.contains("ssh")
        || lower.contains("authentication")
        || lower.contains("host key")
        || lower.contains("tacacs")
        || lower.contains("radius")
    {
        LogCategory::AuthSsh
    } else {
        LogCategory::System
    }
}

fn match_insight(lower: &str) -> Option<(&'static str, &'static str, bool)> {
    for &(needle, title, explanation, is_err) in INSIGHT_RULES {
        if lower.contains(needle) {
            return Some((title, explanation, is_err));
        }
    }
    None
}

/// Analyze raw log text (ANSI-safe) and optionally collapse repeated lines ignoring timestamps.
pub fn analyze_logs(raw_text: &str, collapse_repeats: bool) -> LogAnalysis {
    let re = analyzer_regexes();
    let stripped = strip_ansi_bytes(raw_text.as_bytes());
    let mut out = LogAnalysis::default();
    let mut entity_counts: HashMap<String, usize> = HashMap::new();
    let mut insight_counts: HashMap<&'static str, (&'static str, usize, bool)> = HashMap::new();
    let mut dedup_index: HashMap<String, usize> = HashMap::new();

    for (idx, line) in stripped.lines().enumerate() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            continue;
        }
        out.total_lines += 1;
        let lower = trimmed.to_ascii_lowercase();
        let category = classify_category(&lower);
        let severity = if lower.contains("down peers: 0") || lower.contains("0 crc") {
            if category == LogCategory::System {
                LogSeverity::Info
            } else {
                LogSeverity::Protocol
            }
        } else if re.error.is_match(trimmed) {
            out.errors += 1;
            LogSeverity::Error
        } else if re.warn.is_match(trimmed) {
            out.warns += 1;
            LogSeverity::Warn
        } else if category != LogCategory::System {
            out.protocol_events += 1;
            LogSeverity::Protocol
        } else {
            LogSeverity::Info
        };

        if matches!(severity, LogSeverity::Error | LogSeverity::Warn) {
            for m in re.entity.find_iter(trimmed) {
                *entity_counts.entry(m.as_str().to_string()).or_insert(0) += 1;
            }
        }

        let insight = if matches!(
            severity,
            LogSeverity::Error | LogSeverity::Warn | LogSeverity::Protocol
        ) {
            match_insight(&lower)
        } else {
            None
        };
        if let Some((title, expl, is_err)) = insight {
            let entry = insight_counts.entry(title).or_insert((expl, 0, is_err));
            entry.1 += 1;
        }

        let (ts, body) = if let Some(m) = re.ts_prefix.find(trimmed) {
            (
                Some(m.as_str().trim().trim_end_matches(':').to_string()),
                trimmed[m.end()..].trim(),
            )
        } else {
            (None, trimmed.trim())
        };

        if collapse_repeats && !body.is_empty() {
            if let Some(&existing_idx) = dedup_index.get(body) {
                let existing = &mut out.lines[existing_idx];
                existing.count += 1;
                if ts.is_some() {
                    existing.last_ts = ts;
                }
                out.dedup_saved += 1;
                continue;
            }
            dedup_index.insert(body.to_string(), out.lines.len());
        }

        out.lines.push(AnalyzedLine {
            line_no: idx + 1,
            clean: trimmed.to_string(),
            severity,
            category,
            first_ts: ts,
            last_ts: None,
            count: 1,
            hint: insight.map(|(_, expl, _)| expl),
        });
    }

    let mut entities: Vec<(String, usize)> = entity_counts.into_iter().collect();
    entities.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entities.truncate(6);
    out.top_entities = entities;

    let mut insights: Vec<IncidentInsight> = insight_counts
        .into_iter()
        .map(|(title, (explanation, count, is_error))| IncidentInsight {
            title,
            explanation,
            count,
            is_error,
        })
        .collect();
    insights.sort_by(|a, b| {
        b.is_error
            .cmp(&a.is_error)
            .then_with(|| b.count.cmp(&a.count))
    });
    insights.truncate(5);
    out.insights = insights;
    out
}

pub fn export_summary_markdown(source_label: &str, analysis: &LogAnalysis) -> String {
    let mut md =
        format!("# OpsTerm Smart Log Incident Summary\n\n- **Source**: `{source_label}`\n");
    md.push_str(&format!(
        "- **Lines**: {} total · {} Errors · {} Warnings · {} Protocol ({} duplicate lines collapsed)\n\n",
        analysis.total_lines,
        analysis.errors,
        analysis.warns,
        analysis.protocol_events,
        analysis.dedup_saved
    ));
    if !analysis.top_entities.is_empty() {
        md.push_str("## Top Affected Peers / Interfaces\n");
        for (ent, cnt) in &analysis.top_entities {
            md.push_str(&format!("- `{ent}` — {cnt} error/warn hits\n"));
        }
        md.push('\n');
    }
    if !analysis.insights.is_empty() {
        md.push_str("## Detected Root-Cause Hints\n");
        for ins in &analysis.insights {
            md.push_str(&format!(
                "- **{}** (×{}): {}\n",
                ins.title, ins.count, ins.explanation
            ));
        }
        md.push('\n');
    }
    md.push_str("## Key Error & Warning Events\n```text\n");
    let mut shown = 0usize;
    for l in &analysis.lines {
        if matches!(l.severity, LogSeverity::Error | LogSeverity::Warn) {
            if l.count > 1 {
                md.push_str(&format!("[×{}] {}\n", l.count, l.clean));
            } else {
                md.push_str(&format!("{}\n", l.clean));
            }
            shown += 1;
            if shown >= 40 {
                break;
            }
        }
    }
    md.push_str("```\n");
    md
}

#[derive(Clone, Debug)]
pub struct LogAnalyzerState {
    pub source_tab: LogSourceTab,
    pub paste_text: String,
    pub active_tab_text: String,
    pub active_tab_label: String,
    pub sev_error: bool,
    pub sev_warn: bool,
    pub sev_proto: bool,
    pub sev_info: bool,
    pub cat_filter: Option<LogCategory>,
    pub collapse_repeats: bool,
    pub show_line_numbers: bool,
    pub include_query: String,
    pub exclude_query: String,
    pub use_regex: bool,
    cached_key: (u64, bool),
    pub analysis: LogAnalysis,
}

impl Default for LogAnalyzerState {
    fn default() -> Self {
        Self {
            source_tab: LogSourceTab::Files,
            paste_text: String::new(),
            active_tab_text: String::new(),
            active_tab_label: String::new(),
            sev_error: true,
            sev_warn: true,
            sev_proto: true,
            sev_info: true,
            cat_filter: None,
            collapse_repeats: true,
            show_line_numbers: false,
            include_query: String::new(),
            exclude_query: String::new(),
            use_regex: false,
            cached_key: (0, false),
            analysis: LogAnalysis::default(),
        }
    }
}

pub enum LogAnalyzerAction {
    CopyText(String),
    SaveNote(String),
}

fn quick_hash(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.len().hash(&mut h);
    text.hash(&mut h);
    h.finish()
}

impl LogAnalyzerState {
    pub fn ensure_analyzed(&mut self, raw_text: &str) {
        let key = (quick_hash(raw_text), self.collapse_repeats);
        if self.cached_key != key {
            self.analysis = analyze_logs(raw_text, self.collapse_repeats);
            self.cached_key = key;
        }
    }

    pub fn focus_problems_only(&mut self) {
        self.sev_error = true;
        self.sev_warn = true;
        self.sev_proto = false;
        self.sev_info = false;
    }

    pub fn show_all(&mut self) {
        self.sev_error = true;
        self.sev_warn = true;
        self.sev_proto = true;
        self.sev_info = true;
        self.cat_filter = None;
    }

    pub fn show_pane(
        &mut self,
        ui: &mut egui::Ui,
        raw_text: &str,
        source_label: &str,
    ) -> Option<LogAnalyzerAction> {
        self.ensure_analyzed(raw_text);
        let mut action = None;

        // 1. Summary & severity filter bar
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let all_on = self.sev_error
                && self.sev_warn
                && self.sev_proto
                && self.sev_info
                && self.cat_filter.is_none();
            if status_pill(
                ui,
                &format!("ALL ({})", self.analysis.total_lines),
                all_on,
                accent(),
                "Show all log lines",
            )
            .clicked()
            {
                self.show_all();
            }
            if status_pill(
                ui,
                &format!("ERR ({})", self.analysis.errors),
                self.sev_error,
                danger(),
                "Toggle critical/error lines",
            )
            .clicked()
            {
                self.sev_error = !self.sev_error;
            }
            if status_pill(
                ui,
                &format!("WARN ({})", self.analysis.warns),
                self.sev_warn,
                warn(),
                "Toggle warning/flap lines",
            )
            .clicked()
            {
                self.sev_warn = !self.sev_warn;
            }
            if status_pill(
                ui,
                &format!("PROTO ({})", self.analysis.protocol_events),
                self.sev_proto,
                info(),
                "Toggle BGP/BFD/OSPF/IS-IS/MPLS/L2VPN lines",
            )
            .clicked()
            {
                self.sev_proto = !self.sev_proto;
            }
            if status_pill(
                ui,
                "INFO",
                self.sev_info,
                muted(),
                "Toggle normal info lines",
            )
            .clicked()
            {
                self.sev_info = !self.sev_info;
            }
            if ui
                .compact("Problems only")
                .on_hover_text("Hide INFO and normal PROTO lines, focus only on ERR + WARN")
                .clicked()
            {
                self.focus_problems_only();
            }
            let dedup_lbl = if self.collapse_repeats && self.analysis.dedup_saved > 0 {
                format!("Collapse repeats (-{})", self.analysis.dedup_saved)
            } else {
                "Collapse repeats".to_string()
            };
            ui.checkbox(&mut self.collapse_repeats, dedup_lbl);
            ui.checkbox(&mut self.show_line_numbers, "Line #");
        });

        // 2. Category + Include/Exclude search row
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let cat_lbl = self.cat_filter.map(|c| c.badge()).unwrap_or("All Proto");
            egui::ComboBox::from_id_salt("log-cat-filter")
                .selected_text(cat_lbl)
                .width(96.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.cat_filter, None, "All Proto");
                    for (cat, name) in LogCategory::ALL {
                        ui.selectable_value(&mut self.cat_filter, Some(cat), name);
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut self.include_query)
                    .hint_text("Include (match)…")
                    .desired_width(160.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.exclude_query)
                    .hint_text("Exclude (hide)…")
                    .desired_width(140.0),
            );
            ui.checkbox(&mut self.use_regex, "Regex");
            if ui
                .compact("Copy Summary")
                .on_hover_text("Copy Markdown incident summary for ticket / WhatsApp")
                .clicked()
            {
                action = Some(LogAnalyzerAction::CopyText(export_summary_markdown(
                    source_label,
                    &self.analysis,
                )));
            }
            if ui.compact("To Scratchpad").clicked() {
                action = Some(LogAnalyzerAction::SaveNote(export_summary_markdown(
                    source_label,
                    &self.analysis,
                )));
            }
        });

        // 3. Auto Incident Insights & Top Flapping Entities strip (only when present)
        if !self.analysis.insights.is_empty() || !self.analysis.top_entities.is_empty() {
            egui::Frame::NONE
                .fill(tint(
                    if self.analysis.errors > 0 {
                        danger()
                    } else {
                        warn()
                    },
                    16,
                ))
                .stroke(Stroke::new(
                    0.8,
                    tint(
                        if self.analysis.errors > 0 {
                            danger()
                        } else {
                            warn()
                        },
                        80,
                    ),
                ))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    if !self.analysis.top_entities.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new("Top affected:")
                                    .small()
                                    .strong()
                                    .color(text_c()),
                            );
                            for (ent, cnt) in &self.analysis.top_entities {
                                let label = format!("{ent} ×{cnt}");
                                if ui
                                    .small_button(RichText::new(label).monospace().small())
                                    .on_hover_text("Click to filter logs by this IP/interface")
                                    .clicked()
                                {
                                    self.include_query = ent.clone();
                                    self.use_regex = false;
                                }
                            }
                        });
                    }
                    for ins in self.analysis.insights.iter().take(3) {
                        ui.horizontal_wrapped(|ui| {
                            pill(
                                ui,
                                &format!("{} ×{}", ins.title, ins.count),
                                if ins.is_error { danger() } else { warn() },
                            );
                            ui.label(RichText::new(ins.explanation).small().color(muted()));
                        });
                    }
                });
        }

        // 4. Filtered lines list
        let inc_trim = self.include_query.trim();
        let exc_trim = self.exclude_query.trim();
        let inc_re = if self.use_regex && !inc_trim.is_empty() {
            Regex::new(&format!("(?i){inc_trim}")).ok()
        } else {
            None
        };
        let exc_re = if self.use_regex && !exc_trim.is_empty() {
            Regex::new(&format!("(?i){exc_trim}")).ok()
        } else {
            None
        };
        let inc_low = inc_trim.to_ascii_lowercase();
        let exc_low = exc_trim.to_ascii_lowercase();

        let matched: Vec<&AnalyzedLine> = self
            .analysis
            .lines
            .iter()
            .filter(|l| match l.severity {
                LogSeverity::Error => self.sev_error,
                LogSeverity::Warn => self.sev_warn,
                LogSeverity::Protocol => self.sev_proto,
                LogSeverity::Info => self.sev_info,
            })
            .filter(|l| self.cat_filter.is_none_or(|c| l.category == c))
            .filter(|l| {
                if inc_trim.is_empty() {
                    true
                } else if let Some(ref r) = inc_re {
                    r.is_match(&l.clean)
                } else {
                    l.clean.to_ascii_lowercase().contains(&inc_low)
                }
            })
            .filter(|l| {
                if exc_trim.is_empty() {
                    true
                } else if let Some(ref r) = exc_re {
                    !r.is_match(&l.clean)
                } else {
                    !l.clean.to_ascii_lowercase().contains(&exc_low)
                }
            })
            .collect();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Showing {} of {} lines",
                    matched.len(),
                    self.analysis.lines.len()
                ))
                .small()
                .color(muted()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !matched.is_empty() && ui.compact("Copy Filtered").clicked() {
                    let joined = matched
                        .iter()
                        .map(|l| {
                            if l.count > 1 {
                                format!("[×{}] {}", l.count, l.clean)
                            } else {
                                l.clean.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    action = Some(LogAnalyzerAction::CopyText(joined));
                }
            });
        });

        let avail_h = ui.available_height().max(180.0);
        egui::Frame::NONE
            .fill(card())
            .stroke(Stroke::new(1.0, border()))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt("smart-log-lines-scroll")
                    .max_height(avail_h - 10.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if matched.is_empty() {
                            ui.label(
                                RichText::new("(no matching log lines — try toggling ALL or clearing filters)")
                                    .small()
                                    .color(muted()),
                            );
                            return;
                        }
                        for line in matched.iter().take(1500) {
                            let row_bg = match line.severity {
                                LogSeverity::Error => tint(danger(), 18),
                                LogSeverity::Warn => tint(warn(), 14),
                                _ => panel(),
                            };
                            let frame = if matches!(
                                line.severity,
                                LogSeverity::Error | LogSeverity::Warn
                            ) {
                                egui::Frame::NONE
                                    .fill(row_bg)
                                    .corner_radius(CornerRadius::same(3))
                                    .inner_margin(Margin::symmetric(4, 1))
                            } else {
                                egui::Frame::NONE.inner_margin(Margin::symmetric(4, 1))
                            };
                            let resp = frame.show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if self.show_line_numbers {
                                        ui.label(
                                            RichText::new(format!("{:>4}", line.line_no))
                                                .font(FontId::monospace(11.0))
                                                .color(muted()),
                                        );
                                    }
                                    ui.label(
                                        RichText::new(format!("{:<5}", line.severity.badge()))
                                            .font(FontId::monospace(10.5))
                                            .strong()
                                            .color(line.severity.color()),
                                    );
                                    if line.count > 1 {
                                        let badge = if let (Some(f), Some(last)) =
                                            (&line.first_ts, &line.last_ts)
                                        {
                                            format!("×{} ({f} -> {last})", line.count)
                                        } else {
                                            format!("×{}", line.count)
                                        };
                                        pill(ui, &badge, line.severity.color());
                                    }
                                    ui.label(
                                        RichText::new(&line.clean)
                                            .font(FontId::monospace(11.5))
                                            .color(text_c()),
                                    );
                                });
                            });
                            if let Some(hint) = line.hint {
                                resp.response.on_hover_text(hint);
                            }
                        }
                        if matched.len() > 1500 {
                            ui.label(
                                RichText::new(format!(
                                    "… {} more lines hidden (use Include filter or Copy Filtered)",
                                    matched.len() - 1500
                                ))
                                .small()
                                .color(muted()),
                            );
                        }
                    });
            });

        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_deduplicates_and_extracts_sp_insights() {
        let sample = "\
Dec 17 14:02:11 BR-IDC rpd[123]: BGP_IO_ERROR: peer 10.1.255.2 Hold Timer Expired
Dec 17 14:02:15 BR-IDC rpd[123]: BGP_IO_ERROR: peer 10.1.255.2 Hold Timer Expired
Dec 17 14:02:20 BR-IDC rpd[123]: BGP_IO_ERROR: peer 10.1.255.2 Hold Timer Expired
Dec 17 14:03:01 BR-IDC bfdd[99]: BFD_SESSION_DOWN on xe-0/0/1.0
Dec 17 14:03:05 BR-IDC kernel: normal heartbeat message
";
        let res = analyze_logs(sample, true);
        assert_eq!(res.total_lines, 5);
        assert_eq!(res.errors, 4);
        assert_eq!(res.dedup_saved, 2);
        assert_eq!(res.lines.len(), 3);
        assert_eq!(res.lines[0].count, 3);
        assert!(res
            .top_entities
            .iter()
            .any(|(e, c)| e == "10.1.255.2" && *c == 3));
        assert!(res
            .insights
            .iter()
            .any(|i| i.title == "BGP Hold Timer Expired" && i.count == 3));

        let md = export_summary_markdown("BR-IDC.log", &res);
        assert!(md.contains("BGP Hold Timer Expired"));
        assert!(md.contains("10.1.255.2"));
        assert!(md.contains("×3"));
    }

    #[test]
    fn strips_ansi_and_ignores_zero_down_false_positives() {
        let sample = "\x1b[32mGroups: 2 Peers: 10 Down peers: 0\x1b[0m\n";
        let res = analyze_logs(sample, false);
        assert_eq!(res.errors, 0);
        assert_eq!(res.warns, 0);
    }
}
