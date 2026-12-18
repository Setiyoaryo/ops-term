//! One-Click SP Triage Pack & PE-A vs PE-B End-to-End Diagnostic Runner.
//!
//! Runs curated read-only multi-vendor playbooks (BGP, IGP/BFD, MPLS/SR, L2VPN,
//! L3VPN) in parallel across 1 or 2 routers — even of different vendors (e.g.
//! Juniper Junos <-> IP Infusion OcNOS / Huawei VRP) — reusing the audited
//! `batch_audit::execute_ssh_command_bounded` (`build_ssh_exec_argv` + `askpass`).
//! Strictly on-demand modal window (`Tools > SP Triage Pack…` / `Ctrl+Shift+N`).

use crate::batch_audit::{execute_ssh_command_bounded, HostRunState};
use crate::button_bar::detect_vendor;
use crate::sp_intel::{count_sp_anomalies, find_intent, SpVendor};
use crate::ui_kit::{
    accent, border, card, danger, empty_state, form_grid, info, ok, panel, pill, primary_button,
    section_header, status_pill, text_c, tint, warn, CompactButton,
};
use eframe::egui::{self, Align, CornerRadius, FontId, Layout, Margin, RichText, Stroke};
use opsterm_core::domain::{SavedSession, SshSpec};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriagePlaybook {
    #[default]
    BgpPeer,
    IgpBfd,
    MplsSr,
    L2vpnE2e,
    L3vpnE2e,
}

impl TriagePlaybook {
    pub const ALL: [(Self, &'static str); 5] = [
        (Self::BgpPeer, "BGP Peer Down/Flap"),
        (Self::IgpBfd, "IGP (OSPF/IS-IS) & BFD"),
        (Self::MplsSr, "MPLS / Segment Routing"),
        (Self::L2vpnE2e, "L2VPN E2E (PE-A vs PE-B)"),
        (Self::L3vpnE2e, "L3VPN E2E (PE-A vs PE-B)"),
    ];

    pub fn label(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(p, _)| *p == self)
            .map(|(_, l)| *l)
            .unwrap_or("Triage")
    }

    pub fn uses_peer_b_default(self) -> bool {
        matches!(self, Self::L2vpnE2e | Self::L3vpnE2e)
    }
}

/// Expand a playbook into `(step_title, translated_cli_command)` for a vendor.
pub fn expand_playbook(
    playbook: TriagePlaybook,
    vendor: SpVendor,
    peer_ip: &str,
    vrf_or_vcid: &str,
    iface: &str,
) -> Vec<(String, String)> {
    let peer = peer_ip.trim();
    let vrf_vc = vrf_or_vcid.trim();
    let intf = iface.trim();
    let mut cmds: Vec<(String, String)> = Vec::new();
    let add_intent = |cmds: &mut Vec<(String, String)>, id: &str| {
        if let Some(intent) = find_intent(id) {
            if let Some(cli) = intent.translate(vendor) {
                cmds.push((intent.title.to_string(), cli.to_string()));
            }
        }
    };

    match playbook {
        TriagePlaybook::BgpPeer => {
            add_intent(&mut cmds, "bgp.summary");
            if !peer.is_empty() {
                let cli = match vendor {
                    SpVendor::Juniper => format!("show bgp neighbor {peer}"),
                    SpVendor::Huawei => format!("display bgp peer {peer} verbose"),
                    SpVendor::Mikrotik => {
                        format!("/routing/bgp/session/print where remote.address={peer}")
                    }
                    _ => format!("show bgp neighbors {peer}"),
                };
                cmds.push((format!("BGP Neighbor {peer}"), cli));
                let route_cli = match vendor {
                    SpVendor::Juniper => format!("show route {peer} detail"),
                    SpVendor::Huawei => format!("display ip routing-table {peer}"),
                    SpVendor::CiscoXr => format!("show route {peer}"),
                    SpVendor::Mikrotik => format!("/ip/route/print where dst-address={peer}"),
                    _ => format!("show ip route {peer}"),
                };
                cmds.push((format!("Route to {peer}"), route_cli));
            }
            add_intent(&mut cmds, "bfd.sessions");
            add_intent(&mut cmds, "sys.logs");
        }
        TriagePlaybook::IgpBfd => {
            add_intent(&mut cmds, "isis.neighbors");
            add_intent(&mut cmds, "ospf.neighbors");
            add_intent(&mut cmds, "bfd.sessions");
            if !intf.is_empty() {
                let cli = match vendor {
                    SpVendor::Juniper => format!("show interfaces {intf} extensive"),
                    SpVendor::Huawei => format!("display interface {intf}"),
                    SpVendor::OcNos => format!("show interface {intf}"),
                    SpVendor::Mikrotik => format!("/interface/print stats where name={intf}"),
                    _ => format!("show interfaces {intf}"),
                };
                cmds.push((format!("Interface {intf}"), cli));
            }
            add_intent(&mut cmds, "intf.optics");
        }
        TriagePlaybook::MplsSr => {
            add_intent(&mut cmds, "mpls.ldp.neighbors");
            add_intent(&mut cmds, "sr.prefix_sid");
            add_intent(&mut cmds, "sr.srgb");
            if !peer.is_empty() {
                let cli = match vendor {
                    SpVendor::Juniper => format!("show route table inet.3 {peer}"),
                    SpVendor::Huawei => format!("display mpls lsp | include {peer}"),
                    SpVendor::CiscoXr => format!("show mpls forwarding prefix {peer}/32"),
                    _ => format!("show mpls forwarding-table | include {peer}"),
                };
                cmds.push((format!("MPLS LSP to {peer}"), cli));
            } else {
                add_intent(&mut cmds, "mpls.forwarding");
            }
        }
        TriagePlaybook::L2vpnE2e => {
            add_intent(&mut cmds, "l2vpn.summary");
            if !vrf_vc.is_empty() {
                let cli = match vendor {
                    SpVendor::Juniper => {
                        format!("show l2circuit connections extensive | match {vrf_vc}")
                    }
                    SpVendor::Huawei => format!("display mpls l2vc {vrf_vc} verbose"),
                    SpVendor::OcNos => format!("show mpls l2-circuit | include {vrf_vc}"),
                    SpVendor::CiscoXr => format!("show l2vpn xconnect | include {vrf_vc}"),
                    SpVendor::CiscoIos => format!("show mpls l2transport vc {vrf_vc} detail"),
                    _ => format!("show l2vpn xconnect | include {vrf_vc}"),
                };
                cmds.push((format!("L2VPN VC {vrf_vc}"), cli));
            } else {
                add_intent(&mut cmds, "l2vpn.vpws");
            }
            add_intent(&mut cmds, "mpls.ldp.neighbors");
            if !intf.is_empty() {
                let cli = match vendor {
                    SpVendor::Juniper => format!("show interfaces {intf} terse"),
                    SpVendor::Huawei => format!("display interface {intf}"),
                    SpVendor::OcNos => format!("show interface {intf}"),
                    _ => format!("show interfaces {intf}"),
                };
                cmds.push((format!("AC Interface {intf}"), cli));
            }
        }
        TriagePlaybook::L3vpnE2e => {
            add_intent(&mut cmds, "bgp.summary.vpnv4");
            if !vrf_vc.is_empty() {
                let cli = match vendor {
                    SpVendor::Juniper => format!("show route instance {vrf_vc} detail"),
                    SpVendor::Huawei => format!("display ip vpn-instance verbose {vrf_vc}"),
                    SpVendor::OcNos => format!("show ip vrf detail {vrf_vc}"),
                    SpVendor::CiscoXr => format!("show vrf {vrf_vc} detail"),
                    _ => format!("show vrf detail {vrf_vc}"),
                };
                cmds.push((format!("VRF {vrf_vc} Detail"), cli));
            } else {
                add_intent(&mut cmds, "l3vpn.vrf.detail");
            }
            add_intent(&mut cmds, "l3vpn.vpnv4.routes");
        }
    }
    cmds
}

#[derive(Clone, Debug)]
pub struct TriageCommandResult {
    pub label: String,
    pub cli: String,
    pub output: String,
    pub failed: bool,
    pub anomalies: usize,
}

#[derive(Clone, Debug)]
pub struct TriageSideResult {
    pub device_name: String,
    pub host: String,
    pub vendor: SpVendor,
    pub running: bool,
    pub results: Vec<TriageCommandResult>,
}

impl TriageSideResult {
    pub fn total_anomalies(&self) -> usize {
        self.results.iter().map(|r| r.anomalies).sum()
    }
}

pub struct TriageTargetInput {
    pub device_name: String,
    pub spec: SshSpec,
    pub credential_ref: Option<String>,
    pub secret: Option<String>,
    pub vendor: SpVendor,
}

struct TriageUpdate {
    is_side_b: bool,
    step_idx: usize,
    result: TriageCommandResult,
    done: bool,
}

pub enum NocTriageAction {
    StartRun {
        pe_a: Box<SavedSession>,
        vendor_a: SpVendor,
        pe_b: Option<Box<(SavedSession, SpVendor)>>,
    },
    CopyText(String),
    SaveNote(String),
}

pub fn compare_sides(a: &TriageSideResult, b: &TriageSideResult) -> Vec<String> {
    let mut notes = Vec::new();
    let anom_a = a.total_anomalies();
    let anom_b = b.total_anomalies();
    if anom_a > 0 || anom_b > 0 {
        notes.push(format!(
            "Anomaly hits: {} ({}) = {anom_a} · {} ({}) = {anom_b}",
            a.device_name,
            a.vendor.short(),
            b.device_name,
            b.vendor.short()
        ));
    }
    let all_a: String = a
        .results
        .iter()
        .map(|r| r.output.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    let all_b: String = b
        .results
        .iter()
        .map(|r| r.output.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();

    for (kw, desc) in [
        ("mtu mismatch", "MTU mismatch reported"),
        ("vc-dn", "L2VPN VC-Dn (pseudowire down)"),
        ("exstart", "OSPF ExStart state detected"),
        ("idle", "BGP Idle state detected"),
        ("admin-down", "Admin-down state detected"),
        ("no label", "Missing MPLS label"),
    ] {
        let in_a = all_a.contains(kw);
        let in_b = all_b.contains(kw);
        if in_a || in_b {
            let where_str = match (in_a, in_b) {
                (true, true) => "BOTH PE-A & PE-B",
                (true, false) => "PE-A only",
                (false, true) => "PE-B only",
                (false, false) => "",
            };
            notes.push(format!("{desc} ({where_str})"));
        }
    }
    if a.vendor != b.vendor {
        notes.push(format!(
            "Cross-vendor E2E check: {} <-> {} (commands auto-translated)",
            a.vendor.short(),
            b.vendor.short()
        ));
    }
    notes
}

pub fn export_ticket_report(
    playbook: TriagePlaybook,
    side_a: Option<&TriageSideResult>,
    side_b: Option<&TriageSideResult>,
) -> String {
    let mut md = format!("# OpsTerm SP Triage Report — {}\n\n", playbook.label());
    if let (Some(a), Some(b)) = (side_a, side_b) {
        let notes = compare_sides(a, b);
        if !notes.is_empty() {
            md.push_str("## PE-A vs PE-B Highlights\n");
            for n in notes {
                md.push_str(&format!("- {n}\n"));
            }
            md.push('\n');
        }
    }
    for (tag, side_opt) in [("PE-A", side_a), ("PE-B", side_b)] {
        if let Some(side) = side_opt {
            md.push_str(&format!(
                "## {tag}: {} (`{}` · {})\n\n",
                side.device_name,
                side.host,
                side.vendor.label()
            ));
            for r in &side.results {
                let status = if r.failed { "FAIL" } else { "OK" };
                md.push_str(&format!(
                    "### {} — `{}` ({status}, {} anomalies)\n```text\n{}\n```\n\n",
                    r.label,
                    r.cli,
                    r.anomalies,
                    r.output.trim_end()
                ));
            }
        }
    }
    md
}

pub struct NocTriageState {
    pub open: bool,
    pub playbook: TriagePlaybook,
    pub pe_a_idx: usize,
    pub use_pe_b: bool,
    pub pe_b_idx: usize,
    pub vendor_a_override: Option<SpVendor>,
    pub vendor_b_override: Option<SpVendor>,
    pub peer_input: String,
    pub vrf_vc_input: String,
    pub iface_input: String,
    pub timeout_secs: u64,
    pub side_a: Option<TriageSideResult>,
    pub side_b: Option<TriageSideResult>,
    rx: Option<Receiver<TriageUpdate>>,
    cancel: Arc<AtomicBool>,
}

impl Default for NocTriageState {
    fn default() -> Self {
        Self {
            open: false,
            playbook: TriagePlaybook::BgpPeer,
            pe_a_idx: 0,
            use_pe_b: false,
            pe_b_idx: 1,
            vendor_a_override: None,
            vendor_b_override: None,
            peer_input: String::new(),
            vrf_vc_input: String::new(),
            iface_input: String::new(),
            timeout_secs: 20,
            side_a: None,
            side_b: None,
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl NocTriageState {
    pub fn is_running(&self) -> bool {
        self.side_a.as_ref().is_some_and(|s| s.running)
            || self.side_b.as_ref().is_some_and(|s| s.running)
    }

    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn launch(&mut self, target_a: TriageTargetInput, target_b: Option<TriageTargetInput>) {
        self.cancel.store(true, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        let timeout = Duration::from_secs(self.timeout_secs.clamp(5, 120));
        let (tx, rx) = channel::<TriageUpdate>();
        self.rx = Some(rx);

        let spawn_side = |target: TriageTargetInput,
                          is_side_b: bool,
                          tx: std::sync::mpsc::Sender<TriageUpdate>,
                          cancel: Arc<AtomicBool>,
                          playbook: TriagePlaybook,
                          peer: String,
                          vrf_vc: String,
                          iface: String|
         -> TriageSideResult {
            let plan = expand_playbook(playbook, target.vendor, &peer, &vrf_vc, &iface);
            let total = plan.len();
            let initial = TriageSideResult {
                device_name: target.device_name,
                host: target.spec.host.clone(),
                vendor: target.vendor,
                running: total > 0,
                results: plan
                    .iter()
                    .map(|(label, cli)| TriageCommandResult {
                        label: label.clone(),
                        cli: cli.clone(),
                        output: String::new(),
                        failed: false,
                        anomalies: 0,
                    })
                    .collect(),
            };
            if total == 0 {
                return initial;
            }
            std::thread::spawn(move || {
                for (idx, (label, cli)) in plan.into_iter().enumerate() {
                    let (state, output) = execute_ssh_command_bounded(
                        target.spec.clone(),
                        target.credential_ref.clone(),
                        target.secret.clone(),
                        &cli,
                        timeout,
                        &cancel,
                    );
                    let failed = matches!(state, HostRunState::Failed { .. });
                    let anomalies = if failed {
                        count_sp_anomalies(&output).max(1)
                    } else {
                        count_sp_anomalies(&output)
                    };
                    let _ = tx.send(TriageUpdate {
                        is_side_b,
                        step_idx: idx,
                        result: TriageCommandResult {
                            label,
                            cli,
                            output,
                            failed,
                            anomalies,
                        },
                        done: idx + 1 == total || cancel.load(Ordering::Acquire),
                    });
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                }
            });
            initial
        };

        self.side_a = Some(spawn_side(
            target_a,
            false,
            tx.clone(),
            cancel.clone(),
            self.playbook,
            self.peer_input.clone(),
            self.vrf_vc_input.clone(),
            self.iface_input.clone(),
        ));
        self.side_b = target_b.map(|tb| {
            spawn_side(
                tb,
                true,
                tx,
                cancel,
                self.playbook,
                self.peer_input.clone(),
                self.vrf_vc_input.clone(),
                self.iface_input.clone(),
            )
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                let side = if msg.is_side_b {
                    self.side_b.as_mut()
                } else {
                    self.side_a.as_mut()
                };
                if let Some(s) = side {
                    if let Some(slot) = s.results.get_mut(msg.step_idx) {
                        *slot = msg.result;
                    }
                    if msg.done {
                        s.running = false;
                    }
                }
            }
        }
        if self.is_running() {
            ctx.request_repaint_after(Duration::from_millis(90));
        } else {
            self.rx = None;
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        devices: &[SavedSession],
    ) -> Option<NocTriageAction> {
        if !self.open {
            return None;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.open = false;
            return None;
        }
        self.poll(ctx);

        let ssh_devs: Vec<&SavedSession> = devices
            .iter()
            .filter(|d| d.protocol == "ssh" || d.protocol.is_empty())
            .collect();
        let mut open = self.open;
        let mut action = None;

        egui::Window::new("SP Triage Pack (Multi-Vendor & E2E)")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(940.0)
            .default_height(600.0)
            .show(ctx, |ui| {
                section_header(ui, "Playbook & Targets (Read-Only)");
                ui.horizontal_wrapped(|ui| {
                    for (pb, lbl) in TriagePlaybook::ALL {
                        if status_pill(ui, lbl, self.playbook == pb, accent(), "Select playbook")
                            .clicked()
                        {
                            self.playbook = pb;
                            if pb.uses_peer_b_default() && ssh_devs.len() >= 2 {
                                self.use_pe_b = true;
                            }
                        }
                    }
                });
                ui.add_space(4.0);

                if ssh_devs.is_empty() {
                    empty_state(
                        ui,
                        "No saved SSH devices",
                        "Add your routers in the Inventory sidebar to run SP Triage playbooks.",
                    );
                    return;
                }
                self.pe_a_idx = self.pe_a_idx.min(ssh_devs.len() - 1);
                self.pe_b_idx = self.pe_b_idx.min(ssh_devs.len() - 1);

                let auto_vendor = |d: &SavedSession| {
                    SpVendor::from_detected(detect_vendor(false, &d.name, Some(d), ""))
                };
                let dev_a = ssh_devs[self.pe_a_idx];
                let eff_va = self.vendor_a_override.unwrap_or_else(|| auto_vendor(dev_a));
                let dev_b = ssh_devs[self.pe_b_idx];
                let eff_vb = self.vendor_b_override.unwrap_or_else(|| auto_vendor(dev_b));

                form_grid("sp-triage-form", ui, |ui| {
                    ui.label("PE-A Router");
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("triage-pe-a")
                            .selected_text(format!("{} ({})", dev_a.name, dev_a.host))
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                for (i, d) in ssh_devs.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut self.pe_a_idx,
                                        i,
                                        format!("{} ({})", d.name, d.host),
                                    );
                                }
                            });
                        egui::ComboBox::from_id_salt("triage-va")
                            .selected_text(match self.vendor_a_override {
                                Some(v) => v.label().to_string(),
                                None => format!("Auto ({})", auto_vendor(dev_a).short()),
                            })
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.vendor_a_override, None, "Auto");
                                for v in SpVendor::ALL_SELECTABLE {
                                    ui.selectable_value(
                                        &mut self.vendor_a_override,
                                        Some(v),
                                        v.label(),
                                    );
                                }
                            });
                        ui.checkbox(&mut self.use_pe_b, "Compare PE-B (E2E)");
                    });
                    ui.end_row();

                    if self.use_pe_b {
                        ui.label("PE-B Router");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("triage-pe-b")
                                .selected_text(format!("{} ({})", dev_b.name, dev_b.host))
                                .width(240.0)
                                .show_ui(ui, |ui| {
                                    for (i, d) in ssh_devs.iter().enumerate() {
                                        ui.selectable_value(
                                            &mut self.pe_b_idx,
                                            i,
                                            format!("{} ({})", d.name, d.host),
                                        );
                                    }
                                });
                            egui::ComboBox::from_id_salt("triage-vb")
                                .selected_text(match self.vendor_b_override {
                                    Some(v) => v.label().to_string(),
                                    None => format!("Auto ({})", auto_vendor(dev_b).short()),
                                })
                                .width(150.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.vendor_b_override, None, "Auto");
                                    for v in SpVendor::ALL_SELECTABLE {
                                        ui.selectable_value(
                                            &mut self.vendor_b_override,
                                            Some(v),
                                            v.label(),
                                        );
                                    }
                                });
                        });
                        ui.end_row();
                    }

                    ui.label("Parameters");
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.peer_input)
                                .hint_text("Peer IP / Prefix (optional)")
                                .desired_width(165.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.vrf_vc_input)
                                .hint_text("VRF or VC-ID (optional)")
                                .desired_width(150.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.iface_input)
                                .hint_text("Interface (optional)")
                                .desired_width(135.0),
                        );
                        if self.is_running() {
                            if ui.add(primary_button("Stop")).clicked() {
                                self.stop();
                            }
                        } else if ui.add(primary_button("Run Triage Pack")).clicked() {
                            action = Some(NocTriageAction::StartRun {
                                pe_a: Box::new(dev_a.clone()),
                                vendor_a: eff_va,
                                pe_b: self.use_pe_b.then(|| Box::new((dev_b.clone(), eff_vb))),
                            });
                        }
                        if self.side_a.is_some() {
                            if ui.compact("Copy Ticket MD").clicked() {
                                action = Some(NocTriageAction::CopyText(export_ticket_report(
                                    self.playbook,
                                    self.side_a.as_ref(),
                                    self.side_b.as_ref(),
                                )));
                            }
                            if ui.compact("To Scratchpad").clicked() {
                                action = Some(NocTriageAction::SaveNote(export_ticket_report(
                                    self.playbook,
                                    self.side_a.as_ref(),
                                    self.side_b.as_ref(),
                                )));
                            }
                        }
                    });
                    ui.end_row();
                });

                if self.side_a.is_none() {
                    ui.add_space(12.0);
                    empty_state(
                        ui,
                        "Ready to run multi-vendor diagnostics",
                        "Commands are automatically translated for OcNOS, Junos, IOS-XR, IOS-XE, Huawei VRP, MikroTik, and Arista.",
                    );
                    return;
                }

                if let (Some(a), Some(b)) = (&self.side_a, &self.side_b) {
                    let notes = compare_sides(a, b);
                    if !notes.is_empty() {
                        egui::Frame::NONE
                            .fill(tint(info(), 18))
                            .stroke(Stroke::new(0.8, tint(info(), 85)))
                            .corner_radius(CornerRadius::same(5))
                            .inner_margin(Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for n in notes {
                                        pill(ui, &n, accent());
                                    }
                                });
                            });
                        ui.add_space(4.0);
                    }
                }

                let avail_h = ui.available_height().max(220.0);
                let two_cols = self.side_b.is_some();
                if two_cols {
                    ui.columns(2, |cols| {
                        if let Some(a) = &self.side_a {
                            render_side_panel(&mut cols[0], "PE-A", a, avail_h);
                        }
                        if let Some(b) = &self.side_b {
                            render_side_panel(&mut cols[1], "PE-B", b, avail_h);
                        }
                    });
                } else if let Some(a) = &self.side_a {
                    render_side_panel(ui, "PE-A", a, avail_h);
                }
            });

        self.open = open;
        action
    }
}

fn render_side_panel(ui: &mut egui::Ui, tag: &str, side: &TriageSideResult, max_h: f32) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{tag}: {}", side.device_name))
                .strong()
                .color(text_c()),
        );
        pill(ui, side.vendor.short(), accent());
        if side.running {
            pill(ui, "RUNNING…", warn());
        } else {
            let anom = side.total_anomalies();
            if anom > 0 {
                pill(ui, &format!("{anom} anomaly"), danger());
            } else {
                pill(ui, "CLEAN", ok());
            }
        }
    });
    egui::Frame::NONE
        .fill(panel())
        .stroke(Stroke::new(1.0, border()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 6))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(format!("triage-scroll-{tag}"))
                .max_height(max_h - 36.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (idx, r) in side.results.iter().enumerate() {
                        let header = format!("{}  [{}]", r.label, r.cli);
                        egui::CollapsingHeader::new(RichText::new(header).small().strong())
                            .id_salt(format!("triage-{tag}-{idx}"))
                            .default_open(r.anomalies > 0 || r.failed || idx == 0)
                            .show(ui, |ui| {
                                ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                                    egui::Frame::NONE
                                        .fill(card())
                                        .corner_radius(CornerRadius::same(4))
                                        .inner_margin(Margin::symmetric(6, 4))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            let body = if r.output.is_empty() {
                                                "(waiting…)"
                                            } else {
                                                r.output.as_str()
                                            };
                                            ui.label(
                                                RichText::new(body)
                                                    .font(FontId::monospace(11.0))
                                                    .color(if r.failed {
                                                        danger()
                                                    } else {
                                                        text_c()
                                                    }),
                                            );
                                        });
                                });
                            });
                    }
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_cross_vendor_l2vpn_playbook() {
        let j = expand_playbook(
            TriagePlaybook::L2vpnE2e,
            SpVendor::Juniper,
            "",
            "1001",
            "xe-0/0/1.10",
        );
        let o = expand_playbook(
            TriagePlaybook::L2vpnE2e,
            SpVendor::OcNos,
            "",
            "1001",
            "ce0/1",
        );
        assert!(j.iter().any(|(_, c)| c.contains("l2circuit")));
        assert!(o.iter().any(|(_, c)| c.contains("l2-circuit")));
    }

    #[test]
    fn compares_two_sides_and_formats_ticket_markdown() {
        let a = TriageSideResult {
            device_name: "PE-JKT-1".into(),
            host: "10.0.0.1".into(),
            vendor: SpVendor::Juniper,
            running: false,
            results: vec![TriageCommandResult {
                label: "L2VPN".into(),
                cli: "show l2circuit connections".into(),
                output: "xe-0/0/1.10  MM  MTU mismatch".into(),
                failed: false,
                anomalies: 1,
            }],
        };
        let b = TriageSideResult {
            device_name: "PE-SBY-2".into(),
            host: "10.0.0.2".into(),
            vendor: SpVendor::OcNos,
            running: false,
            results: vec![TriageCommandResult {
                label: "L2VPN".into(),
                cli: "show mpls l2-circuit".into(),
                output: "ce0/1  VC-Dn".into(),
                failed: false,
                anomalies: 1,
            }],
        };
        let notes = compare_sides(&a, &b);
        assert!(notes.iter().any(|n| n.contains("MTU mismatch")));
        assert!(notes.iter().any(|n| n.contains("Cross-vendor")));
        let md = export_ticket_report(TriagePlaybook::L2vpnE2e, Some(&a), Some(&b));
        assert!(md.contains("PE-JKT-1"));
        assert!(md.contains("PE-SBY-2"));
    }
}
