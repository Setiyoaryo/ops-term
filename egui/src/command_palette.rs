//! Universal Command Palette (Ctrl+K) actions and `{{variable}}` command templates.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteAction {
    NewLocal,
    OpenConnectPalette,
    NewDevice,
    ToggleSidebar,
    ToggleSplitVertical,
    ToggleSplitHorizontal,
    ToggleGrid,
    ToggleComposer,
    ToggleScratchpad,
    ToggleFind,
    ToggleHighlight,
    ToggleLogging,
    ToggleSyncInput,
    ReconnectAllOffline,
    CloseAllIdle,
    OpenToolbox(crate::net_tools::ToolTab),
    OpenSftp,
    OpenTunnels,
    OpenRunbooks,
    OpenCommandLibrary,
    OpenLogsViewer,
    OpenSessions,
    OpenWorkspaces,
    OpenCredentials,
    OpenSettings,
    OpenHighlightRules,
    ExportOutput,
    ExportCsv,
    ExportBackup,
    RestoreBackup,
    SwitchTheme(usize),
    ToggleDensity,
    OpenSnapshotDiff,
    SnapshotLastCommand,
    CopyLastCommandOutput,
    JumpPrevPrompt,
    JumpNextPrompt,
    TriggerHintMode,
    ToggleTimestamps,
    ToggleSmartCli,
    ToggleLiveAlerts,
    OpenBatchAudit,
    OpenSpTriage,
    AnalyzeActiveTabLogs,
    RunSpIntent(String),
    OpenKnownHosts,
    OpenSshConfigImport,
    OpenNetboxSync,
    ToggleButtonBar,
    OpenActiveTabSftp,
    RestoreLastSession,
    ResetTerminalModes,
    FocusTab(usize),
    ConnectDevice(usize),
    RunCommand(usize),
}

#[derive(Clone, Debug)]
pub struct PaletteEntry {
    pub category: &'static str,
    pub title: String,
    pub detail: String,
    pub shortcut: &'static str,
    pub action: PaletteAction,
}

#[derive(Clone, Debug)]
pub struct CommandPaletteState {
    pub query: String,
    pub selected: usize,
    pub focus: bool,
    pub vendor_override: Option<crate::sp_intel::SpVendor>,
}

impl CommandPaletteState {
    pub fn open() -> Self {
        Self {
            query: String::new(),
            selected: 0,
            focus: true,
            vendor_override: None,
        }
    }
}

/// Extract unique `{{variable}}` names from a command template, preserving first-seen order.
pub fn extract_variables(template: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let raw = after[..end].trim();
        if !raw.is_empty()
            && raw
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            && !vars.iter().any(|existing| existing == raw)
        {
            vars.push(raw.to_string());
        }
        rest = &after[end + 2..];
    }
    vars
}

/// Render a command template by substituting every `{{name}}` with the provided value.
pub fn render_template(template: &str, values: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = after[..end].trim();
        if let Some(val) = values.get(name) {
            out.push_str(val);
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// Fuzzy-ish subsequence + substring matcher score (higher = better match).
pub fn match_score(haystack: &str, needle: &str) -> Option<i32> {
    let n = needle.trim().to_ascii_lowercase();
    if n.is_empty() {
        return Some(100);
    }
    let h = haystack.to_ascii_lowercase();
    if h == n {
        return Some(500);
    }
    if h.starts_with(&n) {
        return Some(400);
    }
    if let Some(pos) = h.find(&n) {
        return Some(300 - (pos as i32).min(150));
    }
    // Check all whitespace-separated words appear in haystack.
    let words: Vec<&str> = n.split_whitespace().collect();
    if words.len() > 1 && words.iter().all(|w| h.contains(w)) {
        return Some(250);
    }
    // Subsequence match.
    let mut chars = n.chars().filter(|c| !c.is_whitespace());
    let mut current = chars.next()?;
    let mut matched = 0;
    for ch in h.chars() {
        if ch == current {
            matched += 1;
            match chars.next() {
                Some(next) => current = next,
                None => return Some(120 + matched),
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_renders_command_variables() {
        let tpl = "show bgp summary | match {{peer_ip}} ; ping {{peer_ip}} count {{count}}";
        assert_eq!(extract_variables(tpl), vec!["peer_ip", "count"]);
        let mut vals = BTreeMap::new();
        vals.insert("peer_ip".into(), "10.0.0.1".into());
        vals.insert("count".into(), "5".into());
        assert_eq!(
            render_template(tpl, &vals),
            "show bgp summary | match 10.0.0.1 ; ping 10.0.0.1 count 5"
        );
    }

    #[test]
    fn match_score_ranks_prefix_above_subsequence() {
        let a = match_score("Subnet calculator", "sub").unwrap();
        let b = match_score("Status bar", "sub").unwrap();
        assert!(a > b);
        assert!(match_score("Local shell", "zzz").is_none());
    }
}
