//! Smart Network CLI intelligence:
//! 1. Zero-config vendor-aware CLI syntax coloring (BGP/OSPF/interface states, IPs, ASNs, interfaces)
//! 2. Live background alert trigger detection (strips ANSI escapes before scanning)
//! 3. Prompt & Command Block detection (jump prev/next prompt, copy last command output)
//! 4. Keyboard Hint Mode (`Ctrl+Shift+O`) token scanner & home-row hint coder

use crate::ui_kit::Theme;
use eframe::egui::Color32;
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticTone {
    Ok,
    Warn,
    Danger,
    Info,
    Accent,
}

impl SemanticTone {
    pub fn color(self, theme: &Theme) -> Color32 {
        match self {
            Self::Ok => theme.ok,
            Self::Warn => theme.warn,
            Self::Danger => theme.danger,
            Self::Info => theme.info,
            Self::Accent => theme.accent,
        }
    }
}

struct CompiledCliPatterns {
    danger: Regex,
    warn: Regex,
    ok: Regex,
    iface: Regex,
    ipv4: Regex,
    asn: Regex,
    rd_rt: Regex,
    isis_net: Regex,
}

fn cli_patterns() -> &'static CompiledCliPatterns {
    static PATTERNS: OnceLock<CompiledCliPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| CompiledCliPatterns {
        danger: Regex::new(
            r"(?i)\b(?:admin[-_ ]?down|err-disabled|bgp_io_error|bgp_session_state|commit failed|syntax error|unreachable|timed out|connection refused|permission denied|authentication failed|ospf_nbr_down|bfd_session_down|bfd_down|ldp_nbr_down|link-3-updown|vc-dn|mtu mismatch|unusable|no label|crc|fcs|drops|flapping|down|idle|failed|fatal)\b|\b(?:NP|MM|OR|OL|LD|RD|EM)\b",
        )
        .expect("danger regex"),
        warn: Regex::new(
            r"(?i)\b(?:openconfirm|opensent|exstart|exchange|2-?way|loading|adjchange|degraded|retrying|warning|connect|active|init|dampened|suppressed|pop|swap)\b",
        )
        .expect("warn regex"),
        ok: Regex::new(
            r"(?i)\b(?:established|commit complete|operational|reachable|connected|succeeded|healthy|online|forwarding|implicit-null|full|up)\b",
        )
        .expect("ok regex"),
        iface: Regex::new(
            r"\b(?:TenGigabitEthernet|FortyGigE|HundredGigE|FourHundredGigE|TwentyFiveGigE|GigabitEthernet|FastEthernet|XGigabitEthernet|Bundle-Ether|Eth-Trunk|LoopBack|Loopback|Vlanif|Port-Channel|Ethernet|100GE|40GE|25GE|10GE|XGE|GE|sfp-sfpplus|ether|vlan|bond|xe-|et-|ge-|fe-|ae|em|fxp|irb|lo|ce|xe|ge|po|Hu|FH|Fo|Te|Tw|BE|Gi|Fa|Eth|Po|ens|enp|eno|eth|tun|wg)\d+(?:[/:.-]\d+)*\b",
        )
        .expect("iface regex"),
        ipv4: Regex::new(
            r"\b(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}(?:/\d{1,2})?\b",
        )
        .expect("ipv4 regex"),
        asn: Regex::new(r"\bAS\d{1,10}\b").expect("asn regex"),
        rd_rt: Regex::new(r"\b\d{1,10}:\d{1,10}\b").expect("rd_rt regex"),
        isis_net: Regex::new(r"\b49\.[0-9a-fA-F]{4}(?:\.[0-9a-fA-F]{4}){3}\.00\b")
            .expect("isis_net regex"),
    })
}

fn byte_to_char_span(text: &str, byte_start: usize, byte_end: usize) -> Option<(usize, usize)> {
    if byte_end <= byte_start || byte_end > text.len() {
        return None;
    }
    let start = text[..byte_start].chars().count();
    let len = text[byte_start..byte_end].chars().count();
    if len == 0 {
        return None;
    }
    Some((start, start + len - 1))
}

/// Zero-config semantic color spans `(start_col, end_col_inclusive, Color32)` for a terminal row.
pub fn smart_cli_highlights(text: &str, theme: &Theme) -> Vec<(usize, usize, Color32)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let p = cli_patterns();
    let mut out = Vec::new();
    // Order from lowest to highest precedence because terminal_render iterates `.rev()`.
    for (re, tone) in [
        (&p.asn, SemanticTone::Accent),
        (&p.rd_rt, SemanticTone::Info),
        (&p.isis_net, SemanticTone::Info),
        (&p.ipv4, SemanticTone::Info),
        (&p.iface, SemanticTone::Accent),
        (&p.ok, SemanticTone::Ok),
        (&p.warn, SemanticTone::Warn),
        (&p.danger, SemanticTone::Danger),
    ] {
        let color = tone.color(theme);
        for m in re.find_iter(text) {
            if let Some((s, e)) = byte_to_char_span(text, m.start(), m.end()) {
                out.push((s, e, color));
            }
        }
    }
    out
}

/// Default NOC live alert trigger keywords.
pub fn default_alert_triggers() -> Vec<String> {
    vec![
        "BGP_IO_ERROR".into(),
        "BGP_SESSION_STATE".into(),
        "COMMIT FAILED".into(),
        "ADJCHANGE".into(),
        "LINK-3-UPDOWN".into(),
        "OSPF_NBR_DOWN".into(),
        "OSPF_ADJ".into(),
        "ISIS_ADJ".into(),
        "BFD_SESSION_DOWN".into(),
        "BFD_DOWN".into(),
        "LDP_NBR_DOWN".into(),
        "L2VPN".into(),
        "OPTICS".into(),
        "CRC".into(),
        "FLAP".into(),
        "REMOTE HOST IDENTIFICATION HAS CHANGED".into(),
    ]
}

/// Strip ANSI CSI / OSC sequences from a raw byte chunk so alert triggers match cleanly.
pub fn strip_ansi_bytes(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if !ch.is_control() || ch == '\n' || ch == '\t' {
            out.push(ch);
        }
    }
    out
}

/// Return the first trigger keyword matched in `raw_bytes` (case-insensitive).
pub fn match_alert_trigger(raw_bytes: &[u8], triggers: &[String]) -> Option<String> {
    if triggers.is_empty() || raw_bytes.is_empty() {
        return None;
    }
    let clean = strip_ansi_bytes(raw_bytes).to_lowercase();
    if clean.trim().is_empty() {
        return None;
    }
    for trig in triggers {
        let t = trig.trim();
        if !t.is_empty() && clean.contains(&t.to_lowercase()) {
            return Some(t.to_string());
        }
    }
    None
}

fn prompt_regex() -> &'static Regex {
    static PROMPT_RE: OnceLock<Regex> = OnceLock::new();
    PROMPT_RE.get_or_init(|| {
        Regex::new(
            r"^(?:\[[^\]]{2,64}\]\s*[>#$%]?\s*(?:.*)?|<[A-Za-z0-9._-]{2,64}>\s*(?:.*)?|(?:RP/\d+/[^\s:]+:[A-Za-z0-9._-]+|[A-Za-z0-9._-]+@[A-Za-z0-9._~/-]+)(?:\([^\)]+\))?[>#$%]\s*(?:.*)?|[A-Za-z0-9._-]{2,48}(?:\([a-z0-9_-]+\))?[>#]\s*\S*.*|(?:->|~|\S+)\s*[#$%>]\s+\S+.*)$",
        )
        .expect("prompt regex")
    })
}

/// Heuristic prompt detector supporting Junos (`user@ROUTER>`), Cisco IOS/XR (`RP/0/...:PE1#`, `Router#`),
/// Huawei VRP (`<HUAWEI>`, `[~HUAWEI]`), MikroTik (`[admin@MikroTik] >`), and Unix shells (`user@host:~$`).
pub fn is_prompt_line(line: &str) -> bool {
    let trimmed = line.trim_end();
    if trimmed.is_empty() || trimmed.starts_with(' ') || trimmed.starts_with('\t') {
        return false;
    }
    // Common modern shell prompts (Starship / Oh-My-Zsh / bash / zsh).
    if trimmed.starts_with("-> ")
        || trimmed.starts_with("\u{279c} ")
        || trimmed.starts_with("\u{276f} ")
        || (trimmed.contains('@')
            && (trimmed.contains("> ")
                || trimmed.contains("# ")
                || trimmed.contains("$ ")
                || trimmed.ends_with('>')
                || trimmed.ends_with('#')
                || trimmed.ends_with('$')))
    {
        return true;
    }
    // Huawei `<ROUTER>` or `[~ROUTER]` / MikroTik `[admin@R1] >`
    if (trimmed.starts_with('<') && trimmed.contains('>'))
        || (trimmed.starts_with('[') && trimmed.contains(']'))
    {
        let first_token = trimmed.split_whitespace().next().unwrap_or("");
        if (first_token.starts_with('<') && first_token.ends_with('>') && first_token.len() >= 4)
            || (trimmed.starts_with('[')
                && trimmed.find(']').is_some_and(|i| (3..=64).contains(&i))
                && !trimmed.starts_with("[0")
                && !trimmed.starts_with("[1")
                && !trimmed.starts_with("[2"))
        {
            return true;
        }
    }
    prompt_regex().is_match(trimmed)
}

/// Extract the output of the most recent executed command block from ordered scrollback lines.
/// If the very last prompt is an idle empty prompt (waiting for user input), walks back to the
/// previous prompt that actually produced output!
pub fn extract_last_command_block(lines: &[String]) -> Option<String> {
    let prompt_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| is_prompt_line(line))
        .map(|(idx, _)| idx)
        .collect();
    if prompt_indices.is_empty() {
        let non_empty: Vec<&str> = lines
            .iter()
            .map(String::as_str)
            .filter(|l| !l.trim().is_empty())
            .collect();
        return (!non_empty.is_empty()).then(|| non_empty.join("\n"));
    }

    // Try from the newest prompt backwards until we find a block with non-empty output
    // (or a prompt with a command on it).
    for window_idx in (0..prompt_indices.len()).rev() {
        let start = prompt_indices[window_idx];
        let end = prompt_indices
            .get(window_idx + 1)
            .copied()
            .unwrap_or(lines.len());
        let mut slice: Vec<&str> = lines[start..end].iter().map(String::as_str).collect();
        while slice.last().is_some_and(|l| l.trim().is_empty()) {
            slice.pop();
        }
        // An idle trailing prompt has length 1 and ends right at the prompt marker.
        if slice.len() > 1 {
            return Some(slice.join("\n"));
        }
    }
    let last = *prompt_indices.last()?;
    Some(lines[last..].join("\n").trim_end().to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintKind {
    Ip,
    Interface,
    Url,
    Path,
}

impl HintKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Ip => "IP",
            Self::Interface => "IFACE",
            Self::Url => "URL",
            Self::Path => "PATH",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintTarget {
    pub code: String,
    pub text: String,
    pub kind: HintKind,
    pub screen_row: usize,
    pub col_start: usize,
    pub col_end: usize,
}

#[derive(Clone, Debug, Default)]
pub struct HintModeState {
    pub typed: String,
    pub picked: Option<HintTarget>,
    pub targets: Vec<HintTarget>,
}

const HINT_ALPHABET: &[u8] = b"asdfghjklqwertyuiopzxcvbnm";

fn hint_code(index: usize, total: usize) -> String {
    let base = HINT_ALPHABET.len();
    if total <= base {
        (HINT_ALPHABET[index % base] as char).to_string()
    } else {
        let hi = HINT_ALPHABET[(index / base) % base] as char;
        let lo = HINT_ALPHABET[index % base] as char;
        format!("{hi}{lo}")
    }
}

fn url_and_path_regexes() -> &'static (Regex, Regex) {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    RE.get_or_init(|| {
        (
            Regex::new(r"https?://[^\s<>'\x22\)]+").expect("url regex"),
            Regex::new(r"(?:^|\s)(/[A-Za-z0-9._-]+(?:/[A-Za-z0-9._-]+)+)").expect("path regex"),
        )
    })
}

/// Scan visible terminal screen rows `(screen_row_index, text)` for actionable tokens
/// (IPs/prefixes, network interfaces, URLs, Unix file paths) and assign short keyboard codes.
pub fn scan_visible_hints(rows: &[(usize, String)]) -> Vec<HintTarget> {
    let p = cli_patterns();
    let (url_re, path_re) = url_and_path_regexes();
    let mut raw: Vec<(HintKind, String, usize, usize, usize)> = Vec::new();
    let mut seen_positions: HashSet<(usize, usize)> = HashSet::new();

    for (row_idx, line) in rows {
        for m in url_re.find_iter(line) {
            if let Some((cs, ce)) = byte_to_char_span(line, m.start(), m.end()) {
                if seen_positions.insert((*row_idx, cs)) {
                    raw.push((HintKind::Url, m.as_str().to_string(), *row_idx, cs, ce));
                }
            }
        }
        for m in p.ipv4.find_iter(line) {
            if let Some((cs, ce)) = byte_to_char_span(line, m.start(), m.end()) {
                if seen_positions.insert((*row_idx, cs)) {
                    raw.push((HintKind::Ip, m.as_str().to_string(), *row_idx, cs, ce));
                }
            }
        }
        for m in p.iface.find_iter(line) {
            if let Some((cs, ce)) = byte_to_char_span(line, m.start(), m.end()) {
                if seen_positions.insert((*row_idx, cs)) {
                    raw.push((
                        HintKind::Interface,
                        m.as_str().to_string(),
                        *row_idx,
                        cs,
                        ce,
                    ));
                }
            }
        }
        for cap in path_re.captures_iter(line) {
            if let Some(m) = cap.get(1) {
                if let Some((cs, ce)) = byte_to_char_span(line, m.start(), m.end()) {
                    if seen_positions.insert((*row_idx, cs)) {
                        raw.push((HintKind::Path, m.as_str().to_string(), *row_idx, cs, ce));
                    }
                }
            }
        }
        if raw.len() >= 120 {
            break;
        }
    }

    raw.sort_by_key(|(_, _, r, cs, _)| (*r, *cs));
    let total = raw.len();
    raw.into_iter()
        .enumerate()
        .map(
            |(idx, (kind, text, screen_row, col_start, col_end))| HintTarget {
                code: hint_code(idx, total),
                text,
                kind,
                screen_row,
                col_start,
                col_end,
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_network_states_ips_and_interfaces() {
        let theme = Theme::opencode();
        let line = "xe-0/0/0.0   up   down   inet 10.24.111.1/30   AS65001   Established";
        let spans = smart_cli_highlights(line, &theme);
        assert!(spans.iter().any(|(_, _, c)| *c == theme.accent));
        assert!(spans.iter().any(|(_, _, c)| *c == theme.info));
        assert!(spans.iter().any(|(_, _, c)| *c == theme.ok));
        assert!(spans.iter().any(|(_, _, c)| *c == theme.danger));
    }

    #[test]
    fn strips_ansi_and_detects_alert_triggers() {
        let triggers = default_alert_triggers();
        let bytes = b"\x1b[31mDec 17 09:00:01 BR-IDC rpd[123]: BGP_IO_ERROR: peer 10.1.1.1\x1b[0m";
        assert_eq!(
            match_alert_trigger(bytes, &triggers),
            Some("BGP_IO_ERROR".to_string())
        );
        assert_eq!(
            match_alert_trigger(b"all peers Established", &triggers),
            None
        );
    }

    #[test]
    fn detects_junos_huawei_cisco_and_shell_prompts_and_last_block() {
        assert!(is_prompt_line("aryo@BR-JKTCYBER-01J> show bgp summary"));
        assert!(is_prompt_line("aryo@BR-JKTCYBER-01J> "));
        assert!(is_prompt_line("<HUAWEI-PE01>display bgp peer"));
        assert!(is_prompt_line("[~HUAWEI-PE01]"));
        assert!(is_prompt_line("RP/0/RSP0/CPU0:PE-IDC#show bgp summary"));
        assert!(is_prompt_line("ubuntu@vps:~$ uptime"));
        assert!(!is_prompt_line(
            "  10.0.0.1        65001       120       118   Established"
        ));

        let scrollback = vec![
            "aryo@BR-JKTCYBER-01J> show interfaces terse".to_string(),
            "xe-0/0/0.0              up    up   inet     10.24.10.1/30".to_string(),
            "xe-0/0/1.0              up    down inet     10.24.10.5/30".to_string(),
            "aryo@BR-JKTCYBER-01J> ".to_string(),
        ];
        let block = extract_last_command_block(&scrollback).unwrap();
        assert!(block.contains("show interfaces terse"));
        assert!(block.contains("xe-0/0/1.0"));
        assert!(!block.ends_with("aryo@BR-JKTCYBER-01J>"));
    }

    #[test]
    fn scans_visible_hints_for_ips_interfaces_urls_and_paths() {
        let rows = vec![
            (0, "Peer 10.24.111.1 via xe-0/0/1.0".to_string()),
            (
                1,
                "Docs https://docs.example.com/bgp log /var/log/messages".to_string(),
            ),
        ];
        let hints = scan_visible_hints(&rows);
        assert_eq!(hints.len(), 4);
        assert_eq!(hints[0].kind, HintKind::Ip);
        assert_eq!(hints[0].text, "10.24.111.1");
        assert_eq!(hints[1].kind, HintKind::Interface);
        assert_eq!(hints[1].text, "xe-0/0/1.0");
        assert_eq!(hints[2].kind, HintKind::Url);
        assert_eq!(hints[3].kind, HintKind::Path);
        assert_eq!(hints[3].text, "/var/log/messages");
    }

    #[test]
    fn highlights_ocnos_huawei_xr_interfaces_and_sp_states() {
        let theme = Theme::opencode();
        let line = "ce0/1 100GE1/0/1 FH0/0/0/0 BE10 65001:100 49.0001.0102.5500.0001.00 VC-Dn ExStart Forwarding";
        let spans = smart_cli_highlights(line, &theme);
        assert!(spans.iter().any(|(_, _, c)| *c == theme.danger));
        assert!(spans.iter().any(|(_, _, c)| *c == theme.warn));
        assert!(spans.iter().any(|(_, _, c)| *c == theme.ok));
        assert!(spans.iter().filter(|(_, _, c)| *c == theme.accent).count() >= 4);
    }
}
