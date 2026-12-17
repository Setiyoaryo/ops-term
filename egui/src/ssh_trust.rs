//! UI for SSH Host-Key Fingerprint Trust Modal, Known-Hosts Manager,
//! `~/.ssh/config` one-click importer, and Bastion/ProxyJump hop helpers.

use crate::background::Task;
use crate::ui_kit::{
    accent, border, card, danger, danger_ghost_button, dialog_footer, empty_state, form_grid,
    muted, ok, panel, pill, primary_button, section_header, text_c, tint, warn, CompactButton,
};
use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
use opsterm_core::domain::{SavedSession, SshSpec};
use opsterm_core::host_trust::{self, KnownHostEntry, ProbedHostKey, SshConfigEntry, TrustStatus};
use std::time::Duration;

/// Format a saved SSH device into a validated `ProxyJump` hop `[user@]host[:port]`.
pub fn format_bastion_hop(device: &SavedSession) -> String {
    let user_prefix = device
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| format!("{u}@"))
        .unwrap_or_default();
    let clean_host = device.host.trim();
    if device.port == 22 || device.port == 0 {
        format!("{user_prefix}{clean_host}")
    } else if clean_host.contains(':') && !clean_host.starts_with('[') {
        format!("{user_prefix}[{clean_host}]:{}", device.port)
    } else {
        format!("{user_prefix}{clean_host}:{}", device.port)
    }
}

/// Append `hop` to an existing comma-separated `ProxyJump` chain if not already present.
pub fn append_bastion_hop(existing: &str, hop: &str) -> String {
    let trimmed = existing.trim().trim_end_matches(',').trim();
    if trimmed.is_empty() {
        return hop.to_string();
    }
    if trimmed
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case(hop))
    {
        return trimmed.to_string();
    }
    format!("{trimmed},{hop}")
}

pub enum TrustModalAction {
    TrustedAndRetry {
        reconnect_session_id: Option<u64>,
        approved_fingerprint: Option<String>,
    },
}

pub struct HostKeyPromptState {
    pub host: String,
    pub port: u16,
    pub spec: Option<SshSpec>,
    pub reconnect_session_id: Option<u64>,
    pub probing: Option<Task<Result<ProbedHostKey, String>>>,
    pub probed: Option<ProbedHostKey>,
    pub error: Option<String>,
}

impl HostKeyPromptState {
    pub fn start(host: String, port: u16, reconnect_session_id: Option<u64>) -> Self {
        let h = host.clone();
        let kh_path = host_trust::default_known_hosts_path();
        let probing = Task::spawn(move || {
            host_trust::probe_host_key(&h, port, &kh_path, Duration::from_secs(10))
                .map_err(|e| e.to_string())
        })
        .ok();
        Self {
            host,
            port,
            spec: None,
            reconnect_session_id,
            probing,
            probed: None,
            error: None,
        }
    }

    pub fn start_for_spec(spec: SshSpec, reconnect_session_id: Option<u64>) -> Self {
        let host = spec.host.clone();
        let port = spec.port;
        let spec_clone = spec.clone();
        let kh_path = host_trust::default_known_hosts_path();
        let probing = Task::spawn(move || {
            host_trust::probe_host_key_for_spec(&spec_clone, &kh_path, Duration::from_secs(10))
                .map_err(|e| e.to_string())
        })
        .ok();
        Self {
            host,
            port,
            spec: Some(spec),
            reconnect_session_id,
            probing,
            probed: None,
            error: None,
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(task) = self.probing.take() {
            task.bind(ctx);
            match task.poll() {
                Ok(None) => self.probing = Some(task),
                Ok(Some(Ok(probed))) => self.probed = Some(probed),
                Ok(Some(Err(err))) | Err(err) => self.error = Some(err),
            }
        }
    }
}

pub struct KnownHostsManagerState {
    pub open: bool,
    pub entries: Vec<KnownHostEntry>,
    pub filter: String,
    pub probe_host: String,
    pub probe_port: u16,
    pub msg: String,
}

impl Default for KnownHostsManagerState {
    fn default() -> Self {
        Self {
            open: false,
            entries: Vec::new(),
            filter: String::new(),
            probe_host: String::new(),
            probe_port: 22,
            msg: String::new(),
        }
    }
}

impl KnownHostsManagerState {
    pub fn reload(&mut self) {
        let path = host_trust::default_known_hosts_path();
        match host_trust::load_known_hosts(&path) {
            Ok(list) => {
                self.entries = list;
            }
            Err(e) => {
                self.msg = e.to_string();
            }
        }
    }
}

pub fn show_host_key_modal(
    ctx: &egui::Context,
    slot: &mut Option<HostKeyPromptState>,
) -> Option<TrustModalAction> {
    let mut state = slot.take()?;
    state.poll(ctx);
    let mut keep_open = !ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut action = None;

    egui::Window::new("SSH Host-Key Verification")
        .collapsible(false)
        .resizable(false)
        .constrain_to(ctx.content_rect())
        .default_width(500.0)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}:{}", state.host, state.port))
                        .monospace()
                        .strong()
                        .color(text_c()),
                );
                if let Some(probed) = &state.probed {
                    match &probed.status {
                        TrustStatus::Trusted => pill(ui, "TRUSTED", ok()),
                        TrustStatus::Unknown => pill(ui, "NEW HOST KEY", warn()),
                        TrustStatus::Changed { .. } => pill(ui, "KEY CHANGED!", danger()),
                    }
                }
            });
            ui.add_space(6.0);

            if state.probing.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Fetching server host key & SHA-256 fingerprint…");
                });
            } else if let Some(err) = &state.error {
                ui.colored_label(danger(), err);
            } else if let Some(probed) = &state.probed {
                match &probed.status {
                    TrustStatus::Changed { conflicting_lines } => {
                        egui::Frame::NONE
                            .fill(tint(danger(), 28))
                            .stroke(Stroke::new(1.0, danger()))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED")
                                        .strong()
                                        .color(danger()),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "The key presented by {}:{} conflicts with ~/.ssh/known_hosts line(s) {:?}. Only replace it if this router/server was intentionally reinstalled or rebuilt (e.g. lab/GNS3).",
                                        probed.host, probed.port, conflicting_lines
                                    ))
                                    .small()
                                    .color(text_c()),
                                );
                            });
                    }
                    TrustStatus::Unknown => {
                        ui.label(
                            RichText::new(
                                "Verify this fingerprint with the device administrator before trusting and saving it to ~/.ssh/known_hosts:",
                            )
                            .small()
                            .color(muted()),
                        );
                    }
                    TrustStatus::Trusted => {
                        ui.label(
                            RichText::new(
                                "This server's host key matches ~/.ssh/known_hosts.",
                            )
                            .small()
                            .color(ok()),
                        );
                    }
                }
                ui.add_space(6.0);
                egui::Frame::NONE
                    .fill(card())
                    .stroke(Stroke::new(1.0, border()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        form_grid("hk-fingerprint-grid", ui, |ui| {
                            ui.label(RichText::new("Algorithm").small().color(muted()));
                            ui.label(RichText::new(&probed.algorithm).monospace().color(accent()));
                            ui.end_row();

                            ui.label(RichText::new("SHA-256").small().color(muted()));
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&probed.fingerprint_sha256)
                                        .monospace()
                                        .strong()
                                        .color(text_c()),
                                );
                                if ui.compact("Copy").clicked() {
                                    ctx.copy_text(probed.fingerprint_sha256.clone());
                                }
                            });
                            ui.end_row();
                        });
                    });
            }

            let mut trust_now: Option<(ProbedHostKey, Vec<usize>)> = None;
            let mut reprobe = false;
            let probing_busy = state.probing.is_some();
            let reconnect_id = state.reconnect_session_id;
            let probed_snap = state.probed.clone();
            dialog_footer(
                ui,
                |ui| {
                    if !probing_busy && ui.compact("Re-probe").clicked() {
                        reprobe = true;
                    }
                },
                |ui| {
                    if ui.button("Cancel").clicked() {
                        keep_open = false;
                    }
                    if let Some(probed) = &probed_snap {
                        match &probed.status {
                            TrustStatus::Unknown => {
                                let label = if reconnect_id.is_some() {
                                    "Trust & Reconnect"
                                } else {
                                    "Trust & Save to known_hosts"
                                };
                                if ui.add(primary_button(label)).clicked() {
                                    trust_now = Some((probed.clone(), Vec::new()));
                                }
                            }
                            TrustStatus::Changed { conflicting_lines } => {
                                if ui
                                    .add(danger_ghost_button("Replace Old Key & Trust"))
                                    .clicked()
                                {
                                    trust_now = Some((probed.clone(), conflicting_lines.clone()));
                                }
                            }
                            TrustStatus::Trusted => {
                                if reconnect_id.is_some()
                                    && ui.add(primary_button("Reconnect")).clicked()
                                {
                                    action = Some(TrustModalAction::TrustedAndRetry {
                                        reconnect_session_id: reconnect_id,
                                        approved_fingerprint: None,
                                    });
                                    keep_open = false;
                                }
                            }
                        }
                    }
                },
            );
            if reprobe {
                state = match state.spec.clone() {
                    Some(sp) => HostKeyPromptState::start_for_spec(sp, reconnect_id),
                    None => HostKeyPromptState::start(state.host.clone(), state.port, reconnect_id),
                };
            }

            if let Some((probed, replace_lines)) = trust_now {
                let kh = host_trust::default_known_hosts_path();
                let write_res = if !probed.public_key_openssh.trim().is_empty() {
                    host_trust::trust_host_key(
                        &kh,
                        &probed.host,
                        probed.port,
                        &probed.public_key_openssh,
                        &replace_lines,
                    )
                } else if !replace_lines.is_empty() {
                    host_trust::remove_known_host_lines(&kh, &replace_lines).map(|_| ())
                } else {
                    Ok(())
                };
                match write_res {
                    Ok(()) => {
                        let approved_fp = opsterm_core::askpass::validate_sha256_fingerprint(
                            &probed.fingerprint_sha256,
                        )
                        .map(str::to_string);
                        action = Some(TrustModalAction::TrustedAndRetry {
                            reconnect_session_id: state.reconnect_session_id,
                            approved_fingerprint: approved_fp,
                        });
                        keep_open = false;
                    }
                    Err(e) => {
                        state.error = Some(e.to_string());
                    }
                }
            }
        });

    if keep_open {
        *slot = Some(state);
    }
    action
}

pub enum KnownHostsUiAction {
    ProbeHost { host: String, port: u16 },
    CopyText(String),
}

pub fn show_known_hosts_manager(
    ctx: &egui::Context,
    state: &mut KnownHostsManagerState,
) -> Option<KnownHostsUiAction> {
    if !state.open {
        return None;
    }
    let mut open = state.open;
    let mut action = None;
    let mut remove_line: Option<usize> = None;

    egui::Window::new("SSH Known-Hosts & Host-Key Manager")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_width(760.0)
        .default_height(460.0)
        .show(ctx, |ui| {
            section_header(ui, "Inspect / Trust Live SSH Host");
            ui.horizontal(|ui| {
                ui.label("Host");
                ui.add(
                    egui::TextEdit::singleline(&mut state.probe_host)
                        .hint_text("10.24.111.1 or pe-cyber.net")
                        .desired_width(220.0),
                );
                ui.label("Port");
                ui.add(egui::DragValue::new(&mut state.probe_port).range(1..=65535));
                if ui
                    .add_enabled(
                        !state.probe_host.trim().is_empty(),
                        primary_button("Probe Fingerprint…"),
                    )
                    .clicked()
                {
                    action = Some(KnownHostsUiAction::ProbeHost {
                        host: state.probe_host.trim().to_string(),
                        port: state.probe_port,
                    });
                }
                if ui.compact("Reload").clicked() {
                    state.reload();
                }
            });

            ui.add_space(4.0);
            section_header(
                ui,
                &format!(
                    "~/.ssh/known_hosts ({} entries)",
                    state.entries.len()
                ),
            );
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut state.filter)
                        .hint_text("Filter host, algorithm, or SHA256 fingerprint…")
                        .desired_width(320.0),
                );
                if !state.msg.is_empty() {
                    ui.label(RichText::new(&state.msg).small().color(muted()));
                }
            });

            let needle = state.filter.trim().to_lowercase();
            let filtered: Vec<&KnownHostEntry> = state
                .entries
                .iter()
                .filter(|e| {
                    needle.is_empty()
                        || e.hosts_pattern.to_lowercase().contains(&needle)
                        || e.algorithm.to_lowercase().contains(&needle)
                        || e.fingerprint_sha256.to_lowercase().contains(&needle)
                })
                .collect();

            egui::Frame::NONE
                .fill(panel())
                .stroke(Stroke::new(1.0, border()))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("known-hosts-scroll")
                        .max_height(300.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if filtered.is_empty() {
                                empty_state(
                                    ui,
                                    "No matching known_hosts entries",
                                    "Use 'Probe Fingerprint…' above to inspect and trust an SSH host key.",
                                );
                                return;
                            }
                            egui::Grid::new("known-hosts-grid")
                                .num_columns(5)
                                .striped(true)
                                .spacing(Vec2::new(10.0, 4.0))
                                .show(ui, |ui| {
                                    for h in ["Line", "Host / Pattern", "Algorithm", "Fingerprint", "Actions"] {
                                        ui.label(RichText::new(h).small().strong().color(muted()));
                                    }
                                    ui.end_row();
                                    for entry in filtered {
                                        ui.label(
                                            RichText::new(format!("#{}", entry.line_number))
                                                .small()
                                                .monospace()
                                                .color(muted()),
                                        );
                                        let host_disp = if entry.hosts_pattern.starts_with("|1|") {
                                            "(hashed host)".to_string()
                                        } else {
                                            entry.hosts_pattern.clone()
                                        };
                                        ui.label(
                                            RichText::new(host_disp).small().monospace().color(text_c()),
                                        );
                                        ui.label(
                                            RichText::new(&entry.algorithm)
                                                .small()
                                                .monospace()
                                                .color(accent()),
                                        );
                                        ui.label(
                                            RichText::new(&entry.fingerprint_sha256)
                                                .small()
                                                .monospace()
                                                .color(muted()),
                                        );
                                        ui.horizontal(|ui| {
                                            if ui.compact("Copy").clicked() {
                                                action = Some(KnownHostsUiAction::CopyText(
                                                    entry.fingerprint_sha256.clone(),
                                                ));
                                            }
                                            if ui
                                                .add(danger_ghost_button("Remove"))
                                                .on_hover_text("Remove this host key from ~/.ssh/known_hosts")
                                                .clicked()
                                            {
                                                remove_line = Some(entry.line_number);
                                            }
                                        });
                                        ui.end_row();
                                    }
                                });
                        });
                });
        });

    if let Some(line_no) = remove_line {
        let kh = host_trust::default_known_hosts_path();
        match host_trust::remove_known_host_lines(&kh, &[line_no]) {
            Ok(_) => {
                state.msg = format!("Removed line #{line_no} from known_hosts.");
                state.reload();
            }
            Err(e) => state.msg = e.to_string(),
        }
    }
    state.open = open;
    action
}

pub struct SshConfigImportState {
    pub open: bool,
    pub path: String,
    pub preview: Vec<SshConfigEntry>,
    pub loaded: bool,
    pub msg: String,
    pub error: Option<String>,
}

impl Default for SshConfigImportState {
    fn default() -> Self {
        Self {
            open: false,
            path: host_trust::default_ssh_config_path()
                .to_string_lossy()
                .into_owned(),
            preview: Vec::new(),
            loaded: false,
            msg: String::new(),
            error: None,
        }
    }
}

impl SshConfigImportState {
    pub fn scan(&mut self) {
        self.error = None;
        self.msg.clear();
        let path = std::path::Path::new(self.path.trim());
        match std::fs::read_to_string(path) {
            Ok(contents) => {
                self.preview = host_trust::parse_ssh_config(&contents);
                self.loaded = true;
                self.msg = format!(
                    "Found {} valid SSH host alias(es) in {}.",
                    self.preview.len(),
                    path.display()
                );
            }
            Err(e) => {
                self.preview.clear();
                self.loaded = true;
                self.error = Some(format!("Could not read {}: {e}", path.display()));
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<Vec<SshConfigEntry>> {
        if !self.open {
            return None;
        }
        if !self.loaded {
            self.scan();
        }
        let mut open = self.open;
        let mut confirmed = None;

        egui::Window::new("Import from ~/.ssh/config")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(640.0)
            .default_height(420.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Config file");
                    ui.add(egui::TextEdit::singleline(&mut self.path).desired_width(360.0));
                    if ui.compact("Rescan").clicked() {
                        self.scan();
                    }
                });
                if let Some(err) = &self.error {
                    ui.colored_label(danger(), err);
                } else if !self.msg.is_empty() {
                    ui.label(RichText::new(&self.msg).small().color(muted()));
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("ssh-cfg-preview-scroll")
                    .max_height(260.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.preview.is_empty() {
                            empty_state(
                                ui,
                                "No importable SSH hosts found",
                                "Concrete Host stanzas (without * or ? wildcards) in ~/.ssh/config appear here.",
                            );
                            return;
                        }
                        egui::Grid::new("ssh-cfg-preview-grid")
                            .num_columns(4)
                            .striped(true)
                            .spacing(Vec2::new(12.0, 4.0))
                            .show(ui, |ui| {
                                for h in ["Alias", "HostName : Port", "User", "ProxyJump"] {
                                    ui.label(RichText::new(h).small().strong().color(muted()));
                                }
                                ui.end_row();
                                for item in &self.preview {
                                    ui.label(RichText::new(&item.alias).strong().color(text_c()));
                                    ui.label(
                                        RichText::new(format!("{}:{}", item.hostname, item.port))
                                            .monospace()
                                            .small()
                                            .color(accent()),
                                    );
                                    ui.label(
                                        RichText::new(
                                            item.user.as_deref().unwrap_or("—"),
                                        )
                                        .small()
                                        .color(muted()),
                                    );
                                    ui.label(
                                        RichText::new(
                                            item.proxy_jump.as_deref().unwrap_or("—"),
                                        )
                                        .small()
                                        .monospace()
                                        .color(muted()),
                                    );
                                    ui.end_row();
                                }
                            });
                    });

                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.preview.is_empty(),
                            primary_button(&format!("Import {} Host(s)", self.preview.len())),
                        )
                        .clicked()
                    {
                        confirmed = Some(self.preview.clone());
                    }
                });
            });

        if confirmed.is_some() {
            open = false;
        }
        self.open = open;
        confirmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_chains_bastion_hops() {
        let mut dev = SavedSession {
            id: "1".into(),
            folder_id: None,
            name: "Bastion".into(),
            host: "10.0.0.254".into(),
            port: 2222,
            protocol: "ssh".into(),
            username: Some("jump".into()),
            ssh_alias: None,
            identity_file: None,
            proxy_jump: None,
            tags: vec![],
            description: None,
            notes: None,
            settings_override: None,
            credential_ref: None,
            is_favorite: false,
            sort_order: 0,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let hop1 = format_bastion_hop(&dev);
        assert_eq!(hop1, "jump@10.0.0.254:2222");
        dev.port = 22;
        dev.host = "10.0.0.253".into();
        let hop2 = format_bastion_hop(&dev);
        assert_eq!(hop2, "jump@10.0.0.253");

        let chain = append_bastion_hop(&hop1, &hop2);
        assert_eq!(chain, "jump@10.0.0.254:2222,jump@10.0.0.253");
        // Deduplicates repeated hop
        assert_eq!(append_bastion_hop(&chain, &hop2), chain);
    }
}
