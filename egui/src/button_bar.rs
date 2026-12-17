//! Context-Aware Quick Macro Button Bar (modernized SecureCRT Button Bar).
//!
//! Automatically detects the active session's network OS / vendor profile
//! (Juniper Junos, Huawei VRP, Cisco IOS/IOS-XR, MikroTik RouterOS, Linux, or
//! user-defined Command Library snippets) and renders a compact 1-click macro
//! strip above the terminal or Command Composer.

use crate::ui_kit::{accent, bar_frame, border, card, danger, info, muted, ok, pill, text_c, warn};
use eframe::egui::{self, Align, CornerRadius, FontId, RichText, Stroke, Vec2};
use opsterm_core::domain::{Command as SavedCommand, SavedSession};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedVendor {
    Juniper,
    Huawei,
    CiscoXr,
    CiscoIos,
    Mikrotik,
    Linux,
    Generic,
}

impl DetectedVendor {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Juniper => "JUNOS",
            Self::Huawei => "HUAWEI",
            Self::CiscoXr => "IOS-XR",
            Self::CiscoIos => "CISCO",
            Self::Mikrotik => "ROUTEROS",
            Self::Linux => "LINUX",
            Self::Generic => "MACROS",
        }
    }

    pub fn matches_profile_str(self, profile: &str) -> bool {
        let p = profile.to_ascii_lowercase();
        match self {
            Self::Juniper => p.contains("juniper") || p.contains("junos"),
            Self::Huawei => p.contains("huawei") || p.contains("vrp"),
            Self::CiscoXr => p.contains("xr") || p.contains("cisco"),
            Self::CiscoIos => p.contains("cisco") || p.contains("ios") || p.contains("nxos"),
            Self::Mikrotik => p.contains("mikrotik") || p.contains("routeros"),
            Self::Linux => p.contains("linux") || p.contains("ubuntu") || p.contains("debian"),
            Self::Generic => true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuickMacroItem {
    pub label: String,
    pub command: String,
    pub risk_level: String,
    pub default_insert_only: bool,
    pub saved_command: Option<SavedCommand>,
}

pub enum ButtonBarAction {
    TriggerCommand {
        item: Box<QuickMacroItem>,
        insert_to_composer: bool,
    },
    OpenCommandLibrary,
}

/// Infer vendor from saved device settings, tags, tab title, and live prompt line.
pub fn detect_vendor(
    is_local: bool,
    tab_title: &str,
    saved: Option<&SavedSession>,
    prompt_hint: &str,
) -> DetectedVendor {
    if is_local {
        return DetectedVendor::Linux;
    }
    if let Some(dev) = saved {
        if let Some(pager) = dev
            .settings_override
            .as_ref()
            .and_then(|o| o.get("pager"))
            .and_then(|v| v.as_str())
        {
            match pager.to_ascii_lowercase().as_str() {
                "juniper" => return DetectedVendor::Juniper,
                "huawei" => return DetectedVendor::Huawei,
                "cisco" => {
                    if prompt_hint.contains("RP/")
                        || dev.tags.iter().any(|t| t.eq_ignore_ascii_case("xr"))
                    {
                        return DetectedVendor::CiscoXr;
                    }
                    return DetectedVendor::CiscoIos;
                }
                "mikrotik" => return DetectedVendor::Mikrotik,
                _ => {}
            }
        }
        for tag in &dev.tags {
            let t = tag.to_ascii_lowercase();
            if t.contains("junos") || t.contains("juniper") {
                return DetectedVendor::Juniper;
            }
            if t.contains("huawei") || t.contains("vrp") {
                return DetectedVendor::Huawei;
            }
            if t.contains("iosxr") || t == "xr" {
                return DetectedVendor::CiscoXr;
            }
            if t.contains("cisco") || t.contains("ios") || t.contains("nxos") {
                return DetectedVendor::CiscoIos;
            }
            if t.contains("mikrotik") || t.contains("routeros") {
                return DetectedVendor::Mikrotik;
            }
            if t.contains("linux")
                || t.contains("ubuntu")
                || t.contains("debian")
                || t.contains("server")
            {
                return DetectedVendor::Linux;
            }
        }
    }

    let p = prompt_hint.trim();
    if p.starts_with("RP/") && (p.ends_with('#') || p.contains('#')) {
        return DetectedVendor::CiscoXr;
    }
    if p.starts_with('<') && p.ends_with('>') {
        return DetectedVendor::Huawei;
    }
    if p.starts_with('[') && p.contains('@') && p.ends_with('>') {
        return DetectedVendor::Mikrotik;
    }
    if p.contains('@') && p.ends_with('>') && !p.contains('$') {
        return DetectedVendor::Juniper;
    }
    if p.contains('@') && (p.ends_with('$') || p.contains(":~")) {
        return DetectedVendor::Linux;
    }

    let title_l = tab_title.to_ascii_lowercase();
    if title_l.contains("junos") || title_l.contains("juniper") {
        DetectedVendor::Juniper
    } else if title_l.contains("huawei") {
        DetectedVendor::Huawei
    } else if title_l.contains("mikrotik") {
        DetectedVendor::Mikrotik
    } else if title_l.contains("cisco") {
        DetectedVendor::CiscoIos
    } else if title_l.contains("ubuntu") || title_l.contains("vps") || title_l.contains("server") {
        DetectedVendor::Linux
    } else {
        DetectedVendor::Generic
    }
}

fn builtin_presets(vendor: DetectedVendor) -> &'static [(&'static str, &'static str)] {
    match vendor {
        DetectedVendor::Juniper => &[
            ("BGP Sum", "show bgp summary"),
            ("OSPF Nei", "show ospf neighbor"),
            ("Intf Ter", "show interfaces terse"),
            ("Intf Desc", "show interfaces descriptions"),
            ("Route Sum", "show route summary"),
            ("Alarms", "show system alarms"),
            ("Log Tail", "show log messages | last 30"),
        ],
        DetectedVendor::Huawei => &[
            ("BGP Peer", "display bgp peer"),
            ("OSPF Peer", "display ospf peer brief"),
            ("Intf Brief", "display ip interface brief"),
            ("Intf Desc", "display interface description"),
            ("Alarms", "display alarm active"),
            ("Logbuf", "display logbuffer | last 30"),
        ],
        DetectedVendor::CiscoXr => &[
            ("BGP Sum", "show bgp ipv4 unicast summary"),
            ("ISIS Nei", "show isis neighbors"),
            ("OSPF Nei", "show ospf neighbor"),
            ("Intf Br", "show ipv4 interface brief"),
            ("Alarms", "show alarms brief system active"),
            ("Log Tail", "show logging | utility tail -n 30"),
        ],
        DetectedVendor::CiscoIos => &[
            ("BGP Sum", "show ip bgp summary"),
            ("OSPF Nei", "show ip ospf neighbor"),
            ("IP Intf Br", "show ip interface brief"),
            ("Intf Status", "show interfaces status"),
            ("CDP Nei", "show cdp neighbors"),
            ("Log Tail", "show logging | last 30"),
        ],
        DetectedVendor::Mikrotik => &[
            ("BGP Session", "/routing/bgp/session/print"),
            ("OSPF Nei", "/routing/ospf/neighbor/print"),
            ("IP Addr", "/ip/address/print"),
            ("Intf", "/interface/print brief"),
            ("Routes", "/ip/route/print where active"),
            ("Logs", "/log/print without-paging"),
        ],
        DetectedVendor::Linux => &[
            ("IP Addr", "ip -br addr"),
            ("IP Route", "ip route"),
            ("Sockets", "ss -tulpen"),
            ("Disk & Mem", "df -h && free -h"),
            ("Failed Svc", "systemctl --failed --no-pager"),
        ],
        DetectedVendor::Generic => &[
            ("Whoami / Ver", "show version"),
            ("Interfaces", "show ip interface brief"),
            ("BGP Sum", "show bgp summary"),
        ],
    }
}

/// Build up to 10 context-aware macros: saved Command Library items matching the
/// detected vendor first, supplemented by built-in read-only NOC presets.
pub fn resolve_macros(
    vendor: DetectedVendor,
    saved_commands: &[SavedCommand],
) -> Vec<QuickMacroItem> {
    let mut items = Vec::new();
    for cmd in saved_commands {
        let matches = match cmd.vendor_profile.as_deref().map(str::trim) {
            None | Some("") => true,
            Some(vp) => vendor == DetectedVendor::Generic || vendor.matches_profile_str(vp),
        };
        if matches {
            let short = short_macro_label(&cmd.name);
            items.push(QuickMacroItem {
                label: short,
                command: cmd.content.clone(),
                risk_level: cmd.risk_level.clone(),
                default_insert_only: cmd.execute_mode == "insert",
                saved_command: Some(cmd.clone()),
            });
            if items.len() >= 10 {
                return items;
            }
        }
    }
    for &(label, command) in builtin_presets(vendor) {
        if items.len() >= 10 {
            break;
        }
        if !items
            .iter()
            .any(|existing| existing.command.eq_ignore_ascii_case(command))
        {
            items.push(QuickMacroItem {
                label: label.to_string(),
                command: command.to_string(),
                risk_level: "low".to_string(),
                default_insert_only: false,
                saved_command: None,
            });
        }
    }
    items
}

fn short_macro_label(name: &str) -> String {
    let stripped = name
        .split_once(':')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(name.trim());
    if stripped.chars().count() > 18 {
        format!("{}…", stripped.chars().take(17).collect::<String>())
    } else {
        stripped.to_string()
    }
}

pub fn show_quick_button_bar(
    ui: &mut egui::Ui,
    vendor: DetectedVendor,
    macros: &[QuickMacroItem],
    sync_active: bool,
) -> Option<ButtonBarAction> {
    let mut action = None;
    egui::Panel::bottom("quick_macro_bar")
        .exact_size(27.0)
        .frame(bar_frame())
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("quick-macro-scroll")
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.set_height(25.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let badge_col = match vendor {
                            DetectedVendor::Juniper => info(),
                            DetectedVendor::Huawei => danger(),
                            DetectedVendor::CiscoXr | DetectedVendor::CiscoIos => accent(),
                            DetectedVendor::Mikrotik => warn(),
                            DetectedVendor::Linux => ok(),
                            DetectedVendor::Generic => muted(),
                        };
                        pill(ui, vendor.badge(), badge_col);

                        for item in macros {
                            let stroke_col = match item.risk_level.as_str() {
                                "high" => danger(),
                                "medium" => warn(),
                                _ => border(),
                            };
                            let btn = egui::Button::new(
                                RichText::new(&item.label)
                                    .font(FontId::proportional(11.5))
                                    .color(text_c()),
                            )
                            .fill(card())
                            .stroke(Stroke::new(0.9, stroke_col))
                            .corner_radius(CornerRadius::same(5))
                            .min_size(Vec2::new(0.0, 20.0));

                            let tip = if sync_active {
                                format!(
                                    "{}\nClick: broadcast to synced sessions · Shift+Click / Right-Click: edit in Composer",
                                    item.command
                                )
                            } else {
                                format!(
                                    "{}\nClick: {} · Shift+Click / Right-Click: edit in Composer",
                                    item.command,
                                    if item.default_insert_only {
                                        "insert in Composer"
                                    } else {
                                        "run immediately"
                                    }
                                )
                            };
                            let resp = ui.add(btn).on_hover_text(tip);
                            if resp.secondary_clicked() {
                                action = Some(ButtonBarAction::TriggerCommand {
                                    item: Box::new(item.clone()),
                                    insert_to_composer: true,
                                });
                            } else if resp.clicked() {
                                let shift = ui.input(|i| i.modifiers.shift);
                                action = Some(ButtonBarAction::TriggerCommand {
                                    item: Box::new(item.clone()),
                                    insert_to_composer: shift || item.default_insert_only,
                                });
                            }
                        }

                        let manage_btn = egui::Button::new(
                            RichText::new("+ Macro")
                                .font(FontId::proportional(11.0))
                                .color(muted()),
                        )
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(Stroke::new(0.8, border()))
                        .corner_radius(CornerRadius::same(5))
                        .min_size(Vec2::new(0.0, 20.0));
                        if ui
                            .add(manage_btn)
                            .on_hover_text("Customize macros in Command Library")
                            .clicked()
                        {
                            action = Some(ButtonBarAction::OpenCommandLibrary);
                        }
                        ui.allocate_space(Vec2::new(4.0, 1.0));
                    });
                });
            let _ = Align::Center;
        });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_juniper_huawei_cisco_xr_and_linux_contexts() {
        assert_eq!(
            detect_vendor(false, "PE-CYBER", None, "aryo@PE-CYBER> "),
            DetectedVendor::Juniper
        );
        assert_eq!(
            detect_vendor(false, "PE-IDC", None, "RP/0/RSP0/CPU0:PE-IDC#"),
            DetectedVendor::CiscoXr
        );
        assert_eq!(
            detect_vendor(false, "BR-IDC", None, "<BR-IDC-HW>"),
            DetectedVendor::Huawei
        );
        assert_eq!(
            detect_vendor(false, "RT-MKT", None, "[admin@MikroTik] >"),
            DetectedVendor::Mikrotik
        );
        assert_eq!(
            detect_vendor(true, "Local Shell", None, ""),
            DetectedVendor::Linux
        );

        let macros = resolve_macros(DetectedVendor::Juniper, &[]);
        assert!(macros.iter().any(|m| m.command == "show bgp summary"));
    }
}
