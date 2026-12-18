//! Parallel Multi-Router Audit / Batch Runner.
//!
//! Runs a read-only CLI command across an entire Folder, `#tag`, or all saved SSH
//! devices concurrently (bounded worker pool, audited `build_ssh_exec_argv` +
//! `askpass`, per-host deadline) and renders a live NOC Matrix Table with full
//! per-router output inspection plus 1-click Markdown / CSV report export.

use crate::sp_intel::{count_sp_anomalies, find_intent, SP_INTENTS};
use crate::ui_kit::{
    accent, border, card, danger, empty_state, form_grid, muted, ok, panel, pill, primary_button,
    section_header, status_pill, text_c, warn, CompactButton,
};
use eframe::egui::{self, Align, CornerRadius, FontId, Layout, Margin, RichText, Stroke, Vec2};
use opsterm_core::domain::{Command as SavedCommand, Folder, SavedSession, SshSpec};
use opsterm_core::security;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuditMode {
    #[default]
    RawCommand,
    ByIntent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BatchScope {
    #[default]
    Folder,
    Tag,
    AllSsh,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostRunState {
    Queued,
    Running,
    Success { duration_ms: u64 },
    Failed { duration_ms: u64, exit_code: i32 },
}

#[derive(Clone, Debug)]
pub struct BatchRow {
    pub device_name: String,
    pub host: String,
    pub vendor_badge: String,
    pub command_used: String,
    pub state: HostRunState,
    pub anomalies: usize,
    pub output: String,
}

impl BatchRow {
    pub fn summary_line(&self) -> String {
        self.output
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| {
                if l.chars().count() > 72 {
                    format!("{}…", l.chars().take(72).collect::<String>())
                } else {
                    l.to_string()
                }
            })
            .unwrap_or_else(|| "—".into())
    }
}

pub struct BatchTargetInput {
    pub device_name: String,
    pub vendor_badge: String,
    pub command_override: Option<String>,
    pub skip_reason: Option<String>,
    pub spec: SshSpec,
    pub credential_ref: Option<String>,
    pub secret: Option<String>,
}

struct WorkerUpdate {
    index: usize,
    state: HostRunState,
    output: String,
}

struct AskpassGuard(Option<std::path::PathBuf>);
impl Drop for AskpassGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub(crate) fn execute_ssh_command_bounded(
    mut spec: SshSpec,
    credential_ref: Option<String>,
    secret: Option<String>,
    remote_command: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> (HostRunState, String) {
    let started = Instant::now();
    if cancel.load(Ordering::Acquire) {
        return (
            HostRunState::Failed {
                duration_ms: 0,
                exit_code: -1,
            },
            "Cancelled".into(),
        );
    }
    let resolved = secret.or_else(|| {
        credential_ref
            .as_deref()
            .and_then(|r| opsterm_core::credential::resolve(r).ok())
    });
    if let Some(pw) = resolved {
        spec.password = Some(pw);
    }
    let argv = match security::build_ssh_exec_argv(&spec, remote_command) {
        Ok(a) => a,
        Err(e) => {
            return (
                HostRunState::Failed {
                    duration_ms: started.elapsed().as_millis() as u64,
                    exit_code: -1,
                },
                e.to_string(),
            );
        }
    };

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _askpass = AskpassGuard(opsterm_core::askpass::apply_askpass(
        &mut cmd,
        spec.password.as_deref(),
    ));

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return (
                HostRunState::Failed {
                    duration_ms: started.elapsed().as_millis() as u64,
                    exit_code: -1,
                },
                format!("Spawn error: {e}"),
            );
        }
    };

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = r.take(512 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = r.take(128 * 1024).read_to_end(&mut buf);
        }
        buf
    });

    let exit_status = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return (
                HostRunState::Failed {
                    duration_ms: started.elapsed().as_millis() as u64,
                    exit_code: -1,
                },
                "Cancelled by operator".into(),
            );
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("Timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => break Err(format!("Wait error: {e}")),
        }
    };

    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    let mut combined = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let err_text = String::from_utf8_lossy(&stderr_bytes);
    if !err_text.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(err_text.trim_end());
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    match exit_status {
        Ok(status) if status.success() => (HostRunState::Success { duration_ms }, combined),
        Ok(status) => (
            HostRunState::Failed {
                duration_ms,
                exit_code: status.code().unwrap_or(1),
            },
            if combined.trim().is_empty() {
                format!("Exited with status {}", status.code().unwrap_or(1))
            } else {
                combined
            },
        ),
        Err(timeout_msg) => (
            HostRunState::Failed {
                duration_ms,
                exit_code: -2,
            },
            if combined.trim().is_empty() {
                timeout_msg
            } else {
                format!("{combined}\n[{timeout_msg}]")
            },
        ),
    }
}

pub fn export_markdown_matrix(command: &str, rows: &[BatchRow]) -> String {
    let ok_count = rows
        .iter()
        .filter(|r| matches!(r.state, HostRunState::Success { .. }))
        .count();
    let fail_count = rows
        .iter()
        .filter(|r| matches!(r.state, HostRunState::Failed { .. }))
        .count();
    let mut out = String::new();
    out.push_str("# OpsTerm Parallel Multi-Router Audit Report\n\n");
    out.push_str(&format!("- **Command**: `{command}`\n"));
    out.push_str(&format!(
        "- **Targets**: {} total · {} OK · {} Failed\n\n",
        rows.len(),
        ok_count,
        fail_count
    ));
    out.push_str("| Device | Host | Status | Duration | Lines | Summary |\n");
    out.push_str("|---|---|---|---|---|---|\n");
    for row in rows {
        let (st, dur) = match row.state {
            HostRunState::Queued => ("QUEUED".to_string(), "—".to_string()),
            HostRunState::Running => ("RUNNING".to_string(), "…".to_string()),
            HostRunState::Success { duration_ms } => ("OK".to_string(), format!("{duration_ms}ms")),
            HostRunState::Failed {
                duration_ms,
                exit_code,
            } => (format!("FAIL({exit_code})"), format!("{duration_ms}ms")),
        };
        let line_count = row.output.lines().count();
        let summary = row.summary_line().replace('|', "\\|");
        out.push_str(&format!(
            "| {} | `{}` | {} | {} | {} | {} |\n",
            row.device_name, row.host, st, dur, line_count, summary
        ));
    }
    out.push('\n');
    for row in rows {
        out.push_str(&format!(
            "## {} (`{}`)\n\n```text\n{}\n```\n\n",
            row.device_name,
            row.host,
            row.output.trim_end()
        ));
    }
    out
}

pub fn export_csv_matrix(rows: &[BatchRow]) -> String {
    let esc = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut out = String::from("device,host,status,duration_ms,lines,first_line\n");
    for r in rows {
        let (st, dur) = match r.state {
            HostRunState::Queued => ("queued", 0),
            HostRunState::Running => ("running", 0),
            HostRunState::Success { duration_ms } => ("ok", duration_ms),
            HostRunState::Failed { duration_ms, .. } => ("failed", duration_ms),
        };
        out.push_str(&format!(
            "{},{},{},{},{},{}\n",
            esc(&r.device_name),
            esc(&r.host),
            st,
            dur,
            r.output.lines().count(),
            esc(&r.summary_line()),
        ));
    }
    out
}

pub struct BatchAuditState {
    pub open: bool,
    pub mode: AuditMode,
    pub selected_intent_id: String,
    pub scope: BatchScope,
    pub selected_folder_id: Option<String>,
    pub tag_query: String,
    pub command: String,
    pub junos_no_more: bool,
    pub concurrency: usize,
    pub timeout_secs: u64,
    pub rows: Vec<BatchRow>,
    pub selected_row: usize,
    pub output_filter: String,
    rx: Option<Receiver<WorkerUpdate>>,
    cancel: Arc<AtomicBool>,
}

impl Default for BatchAuditState {
    fn default() -> Self {
        Self {
            open: false,
            mode: AuditMode::RawCommand,
            selected_intent_id: "bgp.summary".into(),
            scope: BatchScope::Folder,
            selected_folder_id: None,
            tag_query: String::new(),
            command: "show bgp summary".into(),
            junos_no_more: false,
            concurrency: 4,
            timeout_secs: 20,
            rows: Vec::new(),
            selected_row: 0,
            output_filter: String::new(),
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

pub enum BatchUiAction {
    StartRun {
        devices: Vec<SavedSession>,
        effective_command: String,
    },
    StartIntentRun {
        devices: Vec<SavedSession>,
        intent_id: String,
    },
    CopyText(String),
    SaveNote(String),
}

impl BatchAuditState {
    pub fn is_running(&self) -> bool {
        self.rows
            .iter()
            .any(|r| matches!(r.state, HostRunState::Queued | HostRunState::Running))
    }

    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn launch(&mut self, targets: Vec<BatchTargetInput>, effective_command: String) {
        self.cancel.store(true, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.rows = targets
            .iter()
            .map(|t| {
                let cmd_used = t
                    .command_override
                    .clone()
                    .unwrap_or_else(|| effective_command.clone());
                if let Some(reason) = &t.skip_reason {
                    BatchRow {
                        device_name: t.device_name.clone(),
                        host: t.spec.host.clone(),
                        vendor_badge: t.vendor_badge.clone(),
                        command_used: cmd_used,
                        state: HostRunState::Failed {
                            duration_ms: 0,
                            exit_code: -3,
                        },
                        anomalies: 0,
                        output: reason.clone(),
                    }
                } else {
                    BatchRow {
                        device_name: t.device_name.clone(),
                        host: t.spec.host.clone(),
                        vendor_badge: t.vendor_badge.clone(),
                        command_used: cmd_used,
                        state: HostRunState::Queued,
                        anomalies: 0,
                        output: String::new(),
                    }
                }
            })
            .collect();
        self.selected_row = 0;

        let (tx, rx) = channel::<WorkerUpdate>();
        self.rx = Some(rx);
        let queue = Arc::new(Mutex::new(
            targets
                .into_iter()
                .enumerate()
                .filter(|(_, t)| t.skip_reason.is_none())
                .collect::<std::collections::VecDeque<(usize, BatchTargetInput)>>(),
        ));
        let workers = self.concurrency.clamp(1, 8);
        let timeout = Duration::from_secs(self.timeout_secs.clamp(3, 180));

        for _ in 0..workers {
            let q = queue.clone();
            let tx = tx.clone();
            let cmd_str = effective_command.clone();
            let cancel_flag = cancel.clone();
            std::thread::spawn(move || loop {
                if cancel_flag.load(Ordering::Acquire) {
                    break;
                }
                let next = q.lock().ok().and_then(|mut g| g.pop_front());
                let Some((index, item)) = next else {
                    break;
                };
                let _ = tx.send(WorkerUpdate {
                    index,
                    state: HostRunState::Running,
                    output: String::new(),
                });
                let per_target_cmd = item.command_override.as_deref().unwrap_or(&cmd_str);
                let (state, output) = execute_ssh_command_bounded(
                    item.spec,
                    item.credential_ref,
                    item.secret,
                    per_target_cmd,
                    timeout,
                    &cancel_flag,
                );
                let _ = tx.send(WorkerUpdate {
                    index,
                    state,
                    output,
                });
            });
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.rx {
            let mut updated = false;
            while let Ok(msg) = rx.try_recv() {
                if let Some(row) = self.rows.get_mut(msg.index) {
                    row.state = msg.state;
                    if !msg.output.is_empty() || !matches!(row.state, HostRunState::Running) {
                        row.anomalies = count_sp_anomalies(&msg.output);
                        row.output = msg.output;
                    }
                    updated = true;
                }
            }
            if updated || self.is_running() {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }
        if !self.is_running() {
            self.rx = None;
        }
    }

    pub fn matching_devices<'a>(&self, devices: &'a [SavedSession]) -> Vec<&'a SavedSession> {
        devices
            .iter()
            .filter(|d| d.protocol == "ssh" || d.protocol.is_empty())
            .filter(|d| match self.scope {
                BatchScope::Folder => d.folder_id == self.selected_folder_id,
                BatchScope::Tag => {
                    let t = self.tag_query.trim().trim_start_matches('#').to_lowercase();
                    !t.is_empty() && d.tags.iter().any(|tag| tag.to_lowercase().contains(&t))
                }
                BatchScope::AllSsh => true,
            })
            .collect()
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        devices: &[SavedSession],
        folders: &[Folder],
        saved_commands: &[SavedCommand],
    ) -> Option<BatchUiAction> {
        if !self.open {
            return None;
        }
        self.poll(ctx);
        let mut open = self.open;
        let mut action = None;

        if self.selected_folder_id.is_none() {
            if let Some(first_folder) = folders.first() {
                self.selected_folder_id = Some(first_folder.id.clone());
            }
        }

        egui::Window::new("Parallel Multi-Router Batch Audit")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(880.0)
            .default_height(560.0)
            .show(ctx, |ui| {
                section_header(ui, "Target Scope & Command");
                form_grid("batch-audit-form", ui, |ui| {
                    ui.label("Scope");
                    ui.horizontal(|ui| {
                        for (sc, lbl) in [
                            (BatchScope::Folder, "Folder"),
                            (BatchScope::Tag, "#Tag"),
                            (BatchScope::AllSsh, "All SSH Devices"),
                        ] {
                            if status_pill(ui, lbl, self.scope == sc, accent(), "Target group")
                                .clicked()
                            {
                                self.scope = sc;
                            }
                        }
                        match self.scope {
                            BatchScope::Folder => {
                                let cur_name = folders
                                    .iter()
                                    .find(|f| Some(&f.id) == self.selected_folder_id.as_ref())
                                    .map(|f| f.name.as_str())
                                    .unwrap_or("(root / ungrouped)");
                                egui::ComboBox::from_id_salt("batch-folder-pick")
                                    .selected_text(cur_name)
                                    .width(200.0)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.selected_folder_id,
                                            None,
                                            "(root / ungrouped)",
                                        );
                                        for f in folders {
                                            ui.selectable_value(
                                                &mut self.selected_folder_id,
                                                Some(f.id.clone()),
                                                &f.name,
                                            );
                                        }
                                    });
                            }
                            BatchScope::Tag => {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.tag_query)
                                        .hint_text("tag (e.g. prod, border, bgp)")
                                        .desired_width(180.0),
                                );
                            }
                            BatchScope::AllSsh => {}
                        }
                    });
                    ui.end_row();

                    ui.label("Mode");
                    ui.horizontal(|ui| {
                        if status_pill(
                            ui,
                            "Raw CLI Command",
                            self.mode == AuditMode::RawCommand,
                            accent(),
                            "Send the same command to every router",
                        )
                        .clicked()
                        {
                            self.mode = AuditMode::RawCommand;
                        }
                        if status_pill(
                            ui,
                            "Run by SP Intent (Multi-Vendor)",
                            self.mode == AuditMode::ByIntent,
                            accent(),
                            "Auto-translate intent per router vendor (OcNOS, Junos, XR, IOS, Huawei, MikroTik, Arista)",
                        )
                        .clicked()
                        {
                            self.mode = AuditMode::ByIntent;
                        }
                    });
                    ui.end_row();

                    if self.mode == AuditMode::ByIntent {
                        ui.label("SP Intent");
                        let cur_intent = find_intent(&self.selected_intent_id)
                            .map(|i| format!("[{}] {}", i.protocol, i.title))
                            .unwrap_or_else(|| self.selected_intent_id.clone());
                        egui::ComboBox::from_id_salt("batch-intent-pick")
                            .selected_text(cur_intent)
                            .width(420.0)
                            .show_ui(ui, |ui| {
                                for intent in SP_INTENTS {
                                    ui.selectable_value(
                                        &mut self.selected_intent_id,
                                        intent.id.to_string(),
                                        format!("[{}] {}", intent.protocol, intent.title),
                                    );
                                }
                            });
                        ui.end_row();
                    } else {
                        ui.label("Command");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.command)
                                    .hint_text("show bgp summary")
                                    .font(FontId::monospace(12.5))
                                    .desired_width(340.0),
                            );
                            if !saved_commands.is_empty() {
                                ui.menu_button("Presets", |ui| {
                                    for c in saved_commands.iter().take(20) {
                                        if !c.content.contains('\n')
                                            && ui.button(&c.name).clicked()
                                        {
                                            self.command = c.content.clone();
                                            ui.close();
                                        }
                                    }
                                });
                            }
                            ui.checkbox(&mut self.junos_no_more, "| no-more");
                        });
                        ui.end_row();
                    }

                    ui.label("Execution");
                    let matched = self.matching_devices(devices);
                    let running = self.is_running();
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Workers:").small().color(muted()));
                        ui.add(egui::DragValue::new(&mut self.concurrency).range(1..=8));
                        ui.label(RichText::new("Timeout (s):").small().color(muted()));
                        ui.add(egui::DragValue::new(&mut self.timeout_secs).range(3..=180));
                        pill(ui, &format!("{} target(s)", matched.len()), accent());
                        if running {
                            if ui.add(primary_button("Stop Batch")).clicked() {
                                self.stop();
                            }
                        } else if ui
                            .add_enabled(
                                !matched.is_empty()
                                    && (self.mode == AuditMode::ByIntent
                                        || !self.command.trim().is_empty()),
                                primary_button("Run Parallel Audit"),
                            )
                            .clicked()
                        {
                            if self.mode == AuditMode::ByIntent {
                                action = Some(BatchUiAction::StartIntentRun {
                                    devices: matched.into_iter().cloned().collect(),
                                    intent_id: self.selected_intent_id.clone(),
                                });
                            } else {
                                let mut eff = self.command.trim().to_string();
                                if self.junos_no_more && !eff.contains("no-more") {
                                    eff.push_str(" | no-more");
                                }
                                action = Some(BatchUiAction::StartRun {
                                    devices: matched.into_iter().cloned().collect(),
                                    effective_command: eff,
                                });
                            }
                        }
                    });
                    ui.end_row();
                });

                if self.rows.is_empty() {
                    ui.add_space(14.0);
                    empty_state(
                        ui,
                        "No batch audit results yet",
                        "Choose a folder (e.g. BORDER or MPLS ROUTER) and run a read-only check across all routers in parallel.",
                    );
                    return;
                }

                ui.add_space(4.0);
                let ok_cnt = self
                    .rows
                    .iter()
                    .filter(|r| matches!(r.state, HostRunState::Success { .. }))
                    .count();
                let fail_cnt = self
                    .rows
                    .iter()
                    .filter(|r| matches!(r.state, HostRunState::Failed { .. }))
                    .count();
                let anom_cnt = self.rows.iter().filter(|r| r.anomalies > 0).count();
                let done_cnt = ok_cnt + fail_cnt;
                ui.horizontal_wrapped(|ui| {
                    pill(ui, &format!("{done_cnt}/{} done", self.rows.len()), accent());
                    pill(ui, &format!("{ok_cnt} OK"), ok());
                    if anom_cnt > 0 {
                        pill(ui, &format!("{anom_cnt} ANOMALY"), warn());
                    }
                    if fail_cnt > 0 {
                        pill(ui, &format!("{fail_cnt} FAILED"), danger());
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.output_filter)
                            .hint_text("Filter routers / output…")
                            .desired_width(180.0),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.compact("Copy CSV").clicked() {
                            action = Some(BatchUiAction::CopyText(export_csv_matrix(&self.rows)));
                        }
                        if ui.compact("Copy MD Report").clicked() {
                            action = Some(BatchUiAction::CopyText(export_markdown_matrix(
                                &self.command,
                                &self.rows,
                            )));
                        }
                        if ui.compact("To Scratchpad").clicked() {
                            action = Some(BatchUiAction::SaveNote(export_markdown_matrix(
                                &self.command,
                                &self.rows,
                            )));
                        }
                    });
                });
                if self.is_running() {
                    let frac = (done_cnt as f32 / self.rows.len().max(1) as f32).clamp(0.02, 1.0);
                    ui.add(egui::ProgressBar::new(frac).desired_height(5.0));
                }

                let needle = self.output_filter.trim().to_lowercase();
                egui::Frame::NONE
                    .fill(panel())
                    .stroke(Stroke::new(1.0, border()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("batch-matrix-scroll")
                            .max_height(190.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Grid::new("batch-matrix-grid")
                                    .num_columns(5)
                                    .striped(true)
                                    .spacing(Vec2::new(12.0, 4.0))
                                    .show(ui, |ui| {
                                        for h in ["Device", "Host", "Status", "Duration", "First Output / Match"] {
                                            ui.label(RichText::new(h).small().strong().color(muted()));
                                        }
                                        ui.end_row();
                                        let mut order: Vec<usize> = (0..self.rows.len()).collect();
                                        order.sort_by_key(|&i| {
                                            let r = &self.rows[i];
                                            let rank = match r.state {
                                                HostRunState::Failed { .. } => 0,
                                                HostRunState::Success { .. } if r.anomalies > 0 => 1,
                                                HostRunState::Running => 2,
                                                HostRunState::Queued => 3,
                                                HostRunState::Success { .. } => 4,
                                            };
                                            (rank, std::cmp::Reverse(r.anomalies), i)
                                        });
                                        for idx in order {
                                            let row = &self.rows[idx];
                                            if !needle.is_empty()
                                                && !row.device_name.to_lowercase().contains(&needle)
                                                && !row.host.to_lowercase().contains(&needle)
                                                && !row.output.to_lowercase().contains(&needle)
                                            {
                                                continue;
                                            }
                                            let selected = self.selected_row == idx;
                                            let dev_lbl = if row.vendor_badge.is_empty() {
                                                row.device_name.clone()
                                            } else {
                                                format!("{} [{}]", row.device_name, row.vendor_badge)
                                            };
                                            if ui
                                                .selectable_label(selected, dev_lbl)
                                                .on_hover_text(&row.command_used)
                                                .clicked()
                                            {
                                                self.selected_row = idx;
                                            }
                                            ui.label(
                                                RichText::new(&row.host)
                                                    .small()
                                                    .monospace()
                                                    .color(muted()),
                                            );
                                            match &row.state {
                                                HostRunState::Queued => pill(ui, "QUEUED", muted()),
                                                HostRunState::Running => pill(ui, "RUNNING", warn()),
                                                HostRunState::Success { .. } if row.anomalies > 0 => {
                                                    pill(ui, &format!("ANOM ({})", row.anomalies), warn())
                                                }
                                                HostRunState::Success { .. } => pill(ui, "OK", ok()),
                                                HostRunState::Failed { .. } => {
                                                    pill(ui, "FAILED", danger())
                                                }
                                            }
                                            let dur_txt = match &row.state {
                                                HostRunState::Success { duration_ms }
                                                | HostRunState::Failed { duration_ms, .. } => {
                                                    format!("{duration_ms} ms")
                                                }
                                                _ => "—".into(),
                                            };
                                            ui.label(
                                                RichText::new(dur_txt)
                                                    .small()
                                                    .monospace()
                                                    .color(muted()),
                                            );
                                            ui.label(
                                                RichText::new(row.summary_line())
                                                    .small()
                                                    .monospace()
                                                    .color(text_c()),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    });

                self.selected_row = self.selected_row.min(self.rows.len() - 1);
                let sel = &self.rows[self.selected_row];
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    section_header(
                        ui,
                        &format!("Output: {} ({})", sel.device_name, sel.host),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.compact("Copy Host Output").clicked() {
                            action = Some(BatchUiAction::CopyText(sel.output.clone()));
                        }
                    });
                });
                egui::Frame::NONE
                    .fill(card())
                    .stroke(Stroke::new(1.0, border()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("batch-host-output-scroll")
                            .max_height(155.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(if sel.output.is_empty() {
                                        "(waiting for output…)"
                                    } else {
                                        sel.output.as_str()
                                    })
                                    .font(FontId::monospace(12.0))
                                    .color(text_c()),
                                );
                            });
                    });
            });

        self.open = open;
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_markdown_and_csv_audit_reports() {
        let rows = vec![
            BatchRow {
                device_name: "BR-APJII".into(),
                host: "43.252.157.251".into(),
                vendor_badge: "JUNOS".into(),
                command_used: "show bgp summary".into(),
                state: HostRunState::Success { duration_ms: 340 },
                anomalies: 0,
                output: "Groups: 4 Peers: 12 Down peers: 0\n10.0.0.1 Established".into(),
            },
            BatchRow {
                device_name: "BR-IDC".into(),
                host: "10.1.255.2".into(),
                vendor_badge: "HUAWEI".into(),
                command_used: "display bgp peer".into(),
                state: HostRunState::Failed {
                    duration_ms: 5000,
                    exit_code: 255,
                },
                anomalies: 1,
                output: "Connection timed out".into(),
            },
        ];
        let md = export_markdown_matrix("show bgp summary", &rows);
        assert!(md.contains("1 OK · 1 Failed"));
        assert!(md.contains("BR-APJII"));
        let csv = export_csv_matrix(&rows);
        assert!(csv.contains("\"BR-APJII\",\"43.252.157.251\",ok,340,2"));
        assert!(csv.contains("\"BR-IDC\",\"10.1.255.2\",failed,5000,1"));
    }
}
