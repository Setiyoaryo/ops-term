//! Read-only NetBox Dynamic Inventory Sync.
//!
//! Security posture (`CONTRIBUTING.md`):
//! - API token is stored exclusively in OS keyring / OpsTerm Vault under
//!   `netbox-api-token` — never in SQLite, settings JSON, logs, or argv.
//! - Uses a trusted absolute `curl` binary with structured argv (`-K -`), passing
//!   the `Authorization: Token ...` header over stdin so the token never appears
//!   in process arguments (`ps` / `/proc/<pid>/cmdline`) or environment variables.
//! - Every imported hostname/IP and username is validated through `opsterm_core::security`.

use crate::background::Task;
use crate::ui_kit::{
    accent, border, danger, empty_state, form_grid, muted, ok, panel, pill, primary_button,
    section_header, text_c, CompactButton,
};
use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Stroke, Vec2};
use opsterm_core::security::{validate_host, validate_username};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use url::Url;

pub const NETBOX_TOKEN_CREDENTIAL_NAME: &str = "netbox-api-token";

const CURL_CANDIDATES: &[&str] = &[
    "/usr/bin/curl",
    "/usr/local/bin/curl",
    "/opt/homebrew/bin/curl",
    "/bin/curl",
    r"C:\Windows\System32\curl.exe",
];

fn resolve_curl_binary() -> Result<String, String> {
    for candidate in CURL_CANDIDATES {
        if Path::new(candidate).is_file() {
            return Ok((*candidate).to_string());
        }
    }
    Err("System curl binary not found in trusted system paths.".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetboxDevicePreview {
    pub name: String,
    pub host: String,
    pub folder_name: String,
    pub vendor_pager: &'static str,
    pub vendor_backspace: &'static str,
    pub tags: Vec<String>,
    pub notes: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetboxGroupBy {
    #[default]
    Role,
    Site,
}

/// Validate the NetBox base URL and build the `/api/dcim/devices/` endpoint URL.
pub fn build_netbox_devices_url(
    base_url: &str,
    allow_http_private: bool,
    site_filter: &str,
    role_filter: &str,
    tag_filter: &str,
    limit: usize,
) -> Result<String, String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("NetBox URL is required.".into());
    }
    let mut parsed = Url::parse(trimmed).map_err(|e| format!("Invalid NetBox URL: {e}"))?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http_private => {}
        "http" => {
            return Err(
                "HTTPS is required by default. Enable 'Allow HTTP (private LAN/VPN)' only for internal NetBox servers."
                    .into(),
            );
        }
        other => return Err(format!("Unsupported URL scheme '{other}'.")),
    }
    let base_path = parsed.path().trim_end_matches('/');
    parsed.set_path(&format!("{base_path}/api/dcim/devices/"));
    {
        let mut qp = parsed.query_pairs_mut();
        qp.append_pair("status", "active");
        qp.append_pair("has_primary_ip", "true");
        qp.append_pair("limit", &limit.clamp(1, 1000).to_string());
        if !site_filter.trim().is_empty() {
            qp.append_pair("site", site_filter.trim());
        }
        if !role_filter.trim().is_empty() {
            qp.append_pair("role", role_filter.trim());
        }
        if !tag_filter.trim().is_empty() {
            qp.append_pair("tag", tag_filter.trim());
        }
    }
    Ok(parsed.into())
}

/// Map NetBox platform/manufacturer slug or name to OpsTerm `(pager, backspace)` defaults.
pub fn infer_vendor_profile(platform: &str) -> (&'static str, &'static str) {
    let lower = platform.to_ascii_lowercase();
    if lower.contains("junos") || lower.contains("juniper") {
        ("juniper", "del")
    } else if lower.contains("huawei") || lower.contains("vrp") {
        ("huawei", "bs")
    } else if lower.contains("ios")
        || lower.contains("nxos")
        || lower.contains("nx-os")
        || lower.contains("cisco")
    {
        ("cisco", "bs")
    } else if lower.contains("routeros") || lower.contains("mikrotik") {
        ("mikrotik", "del")
    } else {
        ("none", "del")
    }
}

/// Parse NetBox `/api/dcim/devices/` JSON payload into validated `NetboxDevicePreview` records.
pub fn parse_netbox_devices_json(
    json_body: &str,
    group_by: NetboxGroupBy,
) -> Result<Vec<NetboxDevicePreview>, String> {
    let root: serde_json::Value = serde_json::from_str(json_body)
        .map_err(|e| format!("Invalid NetBox JSON response: {e}"))?;
    if let Some(detail) = root.get("detail").and_then(|v| v.as_str()) {
        return Err(format!("NetBox API error: {detail}"));
    }
    let Some(results) = root.get("results").and_then(|v| v.as_array()) else {
        return Err("NetBox response does not contain a 'results' array.".into());
    };

    let mut out = Vec::new();
    for item in results {
        let raw_name = item
            .get("name")
            .and_then(|v| v.as_str())
            .or_else(|| item.get("display").and_then(|v| v.as_str()))
            .unwrap_or("")
            .trim();
        if raw_name.is_empty() {
            continue;
        }
        let raw_ip = item
            .get("primary_ip4")
            .and_then(|o| o.get("address"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                item.get("primary_ip")
                    .and_then(|o| o.get("address"))
                    .and_then(|v| v.as_str())
            })
            .or_else(|| {
                item.get("primary_ip6")
                    .and_then(|o| o.get("address"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        let ip_only = raw_ip.split('/').next().unwrap_or("").trim();
        let Ok(host) = validate_host(ip_only) else {
            continue;
        };

        let site = item
            .get("site")
            .and_then(|o| o.get("name").or_else(|| o.get("slug")))
            .and_then(|v| v.as_str())
            .unwrap_or("NetBox");
        let role = item
            .get("role")
            .or_else(|| item.get("device_role"))
            .and_then(|o| o.get("name").or_else(|| o.get("slug")))
            .and_then(|v| v.as_str())
            .unwrap_or("NetBox");
        let platform = item
            .get("platform")
            .and_then(|o| o.get("slug").or_else(|| o.get("name")))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let (vendor_pager, vendor_backspace) = infer_vendor_profile(platform);

        let folder_name = match group_by {
            NetboxGroupBy::Role => role.trim().to_uppercase(),
            NetboxGroupBy::Site => site.trim().to_uppercase(),
        };

        let mut tags = vec!["netbox".to_string()];
        if !site.trim().is_empty() {
            tags.push(site.trim().to_lowercase().replace(' ', "-"));
        }
        if !role.trim().is_empty() {
            tags.push(role.trim().to_lowercase().replace(' ', "-"));
        }
        if let Some(arr) = item.get("tags").and_then(|v| v.as_array()) {
            for t in arr {
                if let Some(slug) = t
                    .get("slug")
                    .or_else(|| t.get("name"))
                    .and_then(|v| v.as_str())
                {
                    let clean = slug.trim().to_lowercase();
                    if !clean.is_empty() && !tags.contains(&clean) {
                        tags.push(clean);
                    }
                }
            }
        }

        let serial = item
            .get("serial")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let notes = if serial.is_empty() {
            format!("Synced from NetBox · site={site} · role={role}")
        } else {
            format!("Synced from NetBox · site={site} · role={role} · SN={serial}")
        };

        out.push(NetboxDevicePreview {
            name: raw_name.to_string(),
            host,
            folder_name,
            vendor_pager,
            vendor_backspace,
            tags,
            notes,
        });
    }
    Ok(out)
}

/// Fetch NetBox devices over HTTP(S) passing the API token exclusively via curl stdin config (`-K -`).
pub fn fetch_netbox_devices(
    endpoint_url: &str,
    api_token: &str,
    group_by: NetboxGroupBy,
) -> Result<Vec<NetboxDevicePreview>, String> {
    let token = api_token.trim();
    if token.is_empty() {
        return Err("NetBox API token is empty.".into());
    }
    if token.chars().any(|c| c.is_control() || c == '"') {
        return Err("NetBox API token contains invalid characters.".into());
    }
    if endpoint_url.chars().any(|c| c.is_control() || c == '"') {
        return Err("NetBox URL contains invalid characters.".into());
    }
    let curl = resolve_curl_binary()?;
    let auth_scheme = if token.starts_with("nbt_") {
        "Bearer"
    } else {
        "Token"
    };
    let curl_config = format!(
        "url = \"{endpoint_url}\"\nheader = \"Accept: application/json\"\nheader = \"Authorization: {auth_scheme} {token}\"\n"
    );

    let mut child = Command::new(&curl)
        .args(["-sS", "--max-time", "20", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to start curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(curl_config.as_bytes())
            .map_err(|e| format!("Failed writing curl config: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for curl: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("NetBox request failed: {}", stderr.trim()));
    }
    let body = String::from_utf8_lossy(&output.stdout);
    parse_netbox_devices_json(&body, group_by)
}

pub struct NetboxSyncState {
    pub open: bool,
    pub base_url: String,
    pub allow_http_private: bool,
    pub token_input: String,
    pub has_saved_token: bool,
    pub default_username: String,
    pub default_credential_ref: String,
    pub site_filter: String,
    pub role_filter: String,
    pub tag_filter: String,
    pub group_by: NetboxGroupBy,
    pub limit: usize,
    pub pending: Option<Task<Result<Vec<NetboxDevicePreview>, String>>>,
    pub preview: Vec<NetboxDevicePreview>,
    pub msg: String,
    pub error: Option<String>,
}

impl Default for NetboxSyncState {
    fn default() -> Self {
        Self {
            open: false,
            base_url: String::new(),
            allow_http_private: false,
            token_input: String::new(),
            has_saved_token: false,
            default_username: String::new(),
            default_credential_ref: String::new(),
            site_filter: String::new(),
            role_filter: String::new(),
            tag_filter: String::new(),
            group_by: NetboxGroupBy::Role,
            limit: 200,
            pending: None,
            preview: Vec::new(),
            msg: String::new(),
            error: None,
        }
    }
}

pub enum NetboxUiAction {
    SaveToken(String),
    FetchPreview {
        endpoint_url: String,
    },
    ApplyImport {
        devices: Vec<NetboxDevicePreview>,
        default_username: Option<String>,
        credential_ref: Option<String>,
    },
}

impl NetboxSyncState {
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(task) = self.pending.take() {
            task.bind(ctx);
            match task.poll() {
                Ok(None) => self.pending = Some(task),
                Ok(Some(Ok(list))) => {
                    self.msg = format!("Fetched {} active device(s) from NetBox.", list.len());
                    self.preview = list;
                    self.error = None;
                }
                Ok(Some(Err(err))) | Err(err) => {
                    self.error = Some(err);
                }
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        credential_names: &[String],
    ) -> Option<NetboxUiAction> {
        if !self.open {
            return None;
        }
        self.poll(ctx);
        let mut open = self.open;
        let mut action = None;

        egui::Window::new("NetBox Dynamic Inventory Sync (Read-Only)")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(720.0)
            .default_height(500.0)
            .show(ctx, |ui| {
                section_header(ui, "NetBox Endpoint & Keyring Token");
                form_grid("netbox-cfg-grid", ui, |ui| {
                    ui.label("NetBox URL");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.base_url)
                                .hint_text("https://netbox.isp.internal")
                                .desired_width(280.0),
                        );
                        ui.checkbox(&mut self.allow_http_private, "Allow HTTP (private LAN)");
                    });
                    ui.end_row();

                    ui.label("API Token");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.token_input)
                                .password(true)
                                .hint_text(if self.has_saved_token {
                                    "stored in OS Keyring / Vault (paste to update)"
                                } else {
                                    "paste NetBox read-only API token"
                                })
                                .desired_width(280.0),
                        );
                        if self.has_saved_token {
                            pill(ui, "KEYRING OK", ok());
                        }
                        if !self.token_input.trim().is_empty() && ui.compact("Save Token").clicked()
                        {
                            let tok = self.token_input.trim().to_string();
                            self.token_input.clear();
                            action = Some(NetboxUiAction::SaveToken(tok));
                        }
                    });
                    ui.end_row();

                    ui.label("Filters (optional)");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.site_filter)
                                .hint_text("site slug")
                                .desired_width(105.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.role_filter)
                                .hint_text("role slug")
                                .desired_width(105.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.tag_filter)
                                .hint_text("tag slug")
                                .desired_width(105.0),
                        );
                        ui.label("Folder by:");
                        egui::ComboBox::from_id_salt("nb-group-by")
                            .selected_text(match self.group_by {
                                NetboxGroupBy::Role => "Device Role",
                                NetboxGroupBy::Site => "Site",
                            })
                            .width(110.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.group_by,
                                    NetboxGroupBy::Role,
                                    "Device Role",
                                );
                                ui.selectable_value(
                                    &mut self.group_by,
                                    NetboxGroupBy::Site,
                                    "Site",
                                );
                            });
                    });
                    ui.end_row();

                    ui.label("SSH Defaults");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.default_username)
                                .hint_text("default SSH user (e.g. aryo)")
                                .desired_width(170.0),
                        );
                        ui.label("Credential:");
                        let sel = if self.default_credential_ref.is_empty() {
                            "(none)"
                        } else {
                            self.default_credential_ref.as_str()
                        };
                        egui::ComboBox::from_id_salt("nb-cred-ref")
                            .selected_text(sel)
                            .width(170.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.default_credential_ref,
                                    String::new(),
                                    "(none)",
                                );
                                for name in credential_names {
                                    if name != NETBOX_TOKEN_CREDENTIAL_NAME {
                                        ui.selectable_value(
                                            &mut self.default_credential_ref,
                                            name.clone(),
                                            name,
                                        );
                                    }
                                }
                            });
                    });
                    ui.end_row();
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let busy = self.pending.is_some();
                    if ui
                        .add_enabled(!busy, primary_button("Fetch Preview from NetBox"))
                        .clicked()
                    {
                        match build_netbox_devices_url(
                            &self.base_url,
                            self.allow_http_private,
                            &self.site_filter,
                            &self.role_filter,
                            &self.tag_filter,
                            self.limit,
                        ) {
                            Ok(endpoint_url) => {
                                self.error = None;
                                action = Some(NetboxUiAction::FetchPreview { endpoint_url });
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                    if busy {
                        ui.spinner();
                        ui.label(RichText::new("Querying NetBox API…").small().color(muted()));
                    } else if let Some(err) = &self.error {
                        ui.colored_label(danger(), err);
                    } else if !self.msg.is_empty() {
                        ui.label(RichText::new(&self.msg).small().color(ok()));
                    }
                });

                ui.separator();
                egui::Frame::NONE
                    .fill(panel())
                    .stroke(Stroke::new(1.0, border()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("netbox-preview-scroll")
                            .max_height(230.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.preview.is_empty() {
                                    empty_state(
                                        ui,
                                        "No NetBox devices previewed yet",
                                        "Save your read-only NetBox API token and click 'Fetch Preview from NetBox' to inspect routers & servers before syncing.",
                                    );
                                    return;
                                }
                                egui::Grid::new("netbox-preview-grid")
                                    .num_columns(4)
                                    .striped(true)
                                    .spacing(Vec2::new(12.0, 4.0))
                                    .show(ui, |ui| {
                                        for h in ["Device", "Primary IP", "Folder", "Vendor Profile"] {
                                            ui.label(RichText::new(h).small().strong().color(muted()));
                                        }
                                        ui.end_row();
                                        for dev in &self.preview {
                                            ui.label(RichText::new(&dev.name).strong().color(text_c()));
                                            ui.label(
                                                RichText::new(&dev.host)
                                                    .monospace()
                                                    .small()
                                                    .color(accent()),
                                            );
                                            ui.label(RichText::new(&dev.folder_name).small().color(muted()));
                                            ui.label(
                                                RichText::new(dev.vendor_pager)
                                                    .small()
                                                    .monospace()
                                                    .color(muted()),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    });

                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !self.preview.is_empty(),
                            primary_button(&format!(
                                "Sync {} Device(s) to Inventory",
                                self.preview.len()
                            )),
                        )
                        .clicked()
                    {
                        let default_username = (!self.default_username.trim().is_empty())
                            .then(|| validate_username(self.default_username.trim()))
                            .transpose();
                        match default_username {
                            Ok(user) => {
                                let cred = (!self.default_credential_ref.trim().is_empty())
                                    .then(|| self.default_credential_ref.trim().to_string());
                                action = Some(NetboxUiAction::ApplyImport {
                                    devices: self.preview.clone(),
                                    default_username: user,
                                    credential_ref: cred,
                                });
                            }
                            Err(e) => self.error = Some(e.to_string()),
                        }
                    }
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
    fn enforces_https_by_default_and_parses_netbox_payload() {
        assert!(build_netbox_devices_url("http://netbox.local", false, "", "", "", 100).is_err());
        let url =
            build_netbox_devices_url("https://netbox.isp.id", false, "jkt", "border", "", 100)
                .unwrap();
        assert!(url.starts_with("https://netbox.isp.id/api/dcim/devices/?"));
        assert!(url.contains("site=jkt"));
        assert!(url.contains("role=border"));

        let sample = r#"{
            "count": 2,
            "results": [
                {
                    "name": "BR-APJII",
                    "primary_ip4": { "address": "43.252.157.251/30" },
                    "site": { "name": "Cyber1" },
                    "role": { "name": "Border Router" },
                    "platform": { "slug": "junos" },
                    "tags": [{ "slug": "prod" }, { "slug": "bgp" }],
                    "serial": "JN1234"
                },
                {
                    "name": "BAD-HOST",
                    "primary_ip4": { "address": "-oProxyCommand=bad/32" }
                }
            ]
        }"#;
        let devs = parse_netbox_devices_json(sample, NetboxGroupBy::Role).unwrap();
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].name, "BR-APJII");
        assert_eq!(devs[0].host, "43.252.157.251");
        assert_eq!(devs[0].folder_name, "BORDER ROUTER");
        assert_eq!(devs[0].vendor_pager, "juniper");
        assert!(devs[0].tags.contains(&"prod".to_string()));
    }
}
