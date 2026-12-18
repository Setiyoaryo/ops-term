//! Standardized Compact Pro design system for OpsTerm egui.
//!
//! Centralizes semantic theme tokens, density metrics, button variants,
//! badges, aligned form grids, segmented tabs, and standardized frames so
//! every panel, toolbar, and dialog shares one visual language.

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText, Stroke, Vec2,
};
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiDensity {
    Standard,
    #[default]
    #[serde(other)]
    Compact,
}

impl UiDensity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact (Pro)",
            Self::Standard => "Standard",
        }
    }

    pub fn metrics(self) -> DensityMetrics {
        match self {
            Self::Compact => DensityMetrics {
                menubar_h: 34.0,
                tabbar_h: 32.0,
                statusbar_h: 26.0,
                commandbar_h: 34.0,
                composer_h: 88.0,
                device_row_h: 38.0,
                font_small: 11.5,
                font_body: 13.0,
                font_button: 12.5,
                font_mono: 13.0,
                font_heading: 15.5,
                item_spacing: Vec2::new(6.0, 4.0),
                button_padding: Vec2::new(8.0, 4.0),
                interact_y: 24.0,
                compact_btn_h: 22.0,
                tab_h: 24.0,
            },
            Self::Standard => DensityMetrics {
                menubar_h: 40.0,
                tabbar_h: 36.0,
                statusbar_h: 30.0,
                commandbar_h: 40.0,
                composer_h: 98.0,
                device_row_h: 46.0,
                font_small: 12.5,
                font_body: 14.0,
                font_button: 13.5,
                font_mono: 14.0,
                font_heading: 17.5,
                item_spacing: Vec2::new(8.0, 5.0),
                button_padding: Vec2::new(10.0, 5.0),
                interact_y: 27.0,
                compact_btn_h: 25.0,
                tab_h: 27.0,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DensityMetrics {
    pub menubar_h: f32,
    pub tabbar_h: f32,
    pub statusbar_h: f32,
    pub commandbar_h: f32,
    pub composer_h: f32,
    pub device_row_h: f32,
    pub font_small: f32,
    pub font_body: f32,
    pub font_button: f32,
    pub font_mono: f32,
    pub font_heading: f32,
    pub item_spacing: Vec2,
    pub button_padding: Vec2,
    pub interact_y: f32,
    pub compact_btn_h: f32,
    pub tab_h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub surface_hover: Color32,
    pub surface_active: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub danger: Color32,
    pub info: Color32,
}

impl Theme {
    pub fn opencode() -> Self {
        Self {
            bg: Color32::from_rgb(0x0A, 0x0A, 0x0A),
            panel: Color32::from_rgb(0x13, 0x13, 0x14),
            card: Color32::from_rgb(0x1C, 0x1C, 0x1E),
            surface_hover: Color32::from_rgb(0x24, 0x24, 0x28),
            surface_active: Color32::from_rgb(0x2D, 0x2D, 0x33),
            border: Color32::from_rgb(0x2C, 0x2C, 0x30),
            border_strong: Color32::from_rgb(0x48, 0x48, 0x50),
            text: Color32::from_rgb(0xF5, 0xF5, 0xF7),
            muted: Color32::from_rgb(0x8A, 0x8A, 0x94),
            accent: Color32::from_rgb(0xFA, 0xB2, 0x83),
            ok: Color32::from_rgb(0x7F, 0xD8, 0x8F),
            warn: Color32::from_rgb(0xE5, 0xC0, 0x7B),
            danger: Color32::from_rgb(0xE0, 0x6C, 0x75),
            info: Color32::from_rgb(0x75, 0xA7, 0xFF),
        }
    }

    pub fn terax() -> Self {
        Self {
            bg: Color32::from_rgb(0x0D, 0x11, 0x17),
            panel: Color32::from_rgb(0x13, 0x19, 0x22),
            card: Color32::from_rgb(0x1A, 0x22, 0x30),
            surface_hover: Color32::from_rgb(0x21, 0x2B, 0x3C),
            surface_active: Color32::from_rgb(0x29, 0x36, 0x4A),
            border: Color32::from_rgb(0x26, 0x2E, 0x3B),
            border_strong: Color32::from_rgb(0x3D, 0x4B, 0x61),
            text: Color32::from_rgb(0xE6, 0xED, 0xF3),
            muted: Color32::from_rgb(0x89, 0x96, 0xAA),
            accent: Color32::from_rgb(0x75, 0xA7, 0xFF),
            ok: Color32::from_rgb(0x3F, 0xD1, 0x8B),
            warn: Color32::from_rgb(0xE5, 0xB5, 0x67),
            danger: Color32::from_rgb(0xE8, 0x6C, 0x77),
            info: Color32::from_rgb(0x6C, 0xC6, 0xD9),
        }
    }

    pub fn tokyo() -> Self {
        Self {
            bg: Color32::from_rgb(0x1A, 0x1B, 0x26),
            panel: Color32::from_rgb(0x16, 0x16, 0x1E),
            card: Color32::from_rgb(0x1F, 0x23, 0x35),
            surface_hover: Color32::from_rgb(0x27, 0x2C, 0x42),
            surface_active: Color32::from_rgb(0x31, 0x37, 0x52),
            border: Color32::from_rgb(0x29, 0x2E, 0x42),
            border_strong: Color32::from_rgb(0x41, 0x48, 0x68),
            text: Color32::from_rgb(0xC0, 0xCA, 0xF5),
            muted: Color32::from_rgb(0x6D, 0x76, 0xA0),
            accent: Color32::from_rgb(0x7A, 0xA2, 0xF7),
            ok: Color32::from_rgb(0x9E, 0xCE, 0x6A),
            warn: Color32::from_rgb(0xE0, 0xAF, 0x68),
            danger: Color32::from_rgb(0xF7, 0x76, 0x8E),
            info: Color32::from_rgb(0x7D, 0xCF, 0xFF),
        }
    }

    pub fn catppuccin() -> Self {
        Self {
            bg: Color32::from_rgb(0x1E, 0x1E, 0x2E),
            panel: Color32::from_rgb(0x18, 0x18, 0x25),
            card: Color32::from_rgb(0x28, 0x29, 0x3B),
            surface_hover: Color32::from_rgb(0x31, 0x32, 0x44),
            surface_active: Color32::from_rgb(0x3B, 0x3D, 0x52),
            border: Color32::from_rgb(0x3E, 0x40, 0x54),
            border_strong: Color32::from_rgb(0x58, 0x5B, 0x70),
            text: Color32::from_rgb(0xCD, 0xD6, 0xF4),
            muted: Color32::from_rgb(0x88, 0x8E, 0xA8),
            accent: Color32::from_rgb(0x89, 0xB4, 0xFA),
            ok: Color32::from_rgb(0xA6, 0xE3, 0xA1),
            warn: Color32::from_rgb(0xF9, 0xE2, 0xAF),
            danger: Color32::from_rgb(0xF3, 0x8B, 0xA8),
            info: Color32::from_rgb(0x89, 0xDC, 0xEB),
        }
    }

    pub fn nord() -> Self {
        Self {
            bg: Color32::from_rgb(0x24, 0x29, 0x33),
            panel: Color32::from_rgb(0x1E, 0x22, 0x2A),
            card: Color32::from_rgb(0x2E, 0x34, 0x40),
            surface_hover: Color32::from_rgb(0x37, 0x3E, 0x4C),
            surface_active: Color32::from_rgb(0x43, 0x4C, 0x5E),
            border: Color32::from_rgb(0x3B, 0x42, 0x52),
            border_strong: Color32::from_rgb(0x4C, 0x56, 0x6A),
            text: Color32::from_rgb(0xEC, 0xEF, 0xF4),
            muted: Color32::from_rgb(0x90, 0x9B, 0xB0),
            accent: Color32::from_rgb(0x88, 0xC0, 0xD0),
            ok: Color32::from_rgb(0xA3, 0xBE, 0x8C),
            warn: Color32::from_rgb(0xEB, 0xCB, 0x8B),
            danger: Color32::from_rgb(0xBF, 0x61, 0x6A),
            info: Color32::from_rgb(0x81, 0xA1, 0xC1),
        }
    }
}

pub const THEME_NAMES: [&str; 5] = ["Opencode", "Terax", "Tokyo", "Catppuccin", "Nord"];

static THEME_STATE: OnceLock<Mutex<Theme>> = OnceLock::new();
static DENSITY_STATE: OnceLock<Mutex<UiDensity>> = OnceLock::new();

pub fn theme() -> Theme {
    *THEME_STATE
        .get_or_init(|| Mutex::new(Theme::opencode()))
        .lock()
        .unwrap()
}

pub fn set_theme(next: Theme) {
    *THEME_STATE
        .get_or_init(|| Mutex::new(Theme::opencode()))
        .lock()
        .unwrap() = next;
}

pub fn density() -> UiDensity {
    *DENSITY_STATE
        .get_or_init(|| Mutex::new(UiDensity::Compact))
        .lock()
        .unwrap()
}

pub fn set_density(next: UiDensity) {
    *DENSITY_STATE
        .get_or_init(|| Mutex::new(UiDensity::Compact))
        .lock()
        .unwrap() = next;
}

pub fn metrics() -> DensityMetrics {
    density().metrics()
}

pub fn theme_for(idx: usize) -> Theme {
    match idx {
        1 => Theme::terax(),
        2 => Theme::tokyo(),
        3 => Theme::catppuccin(),
        4 => Theme::nord(),
        _ => Theme::opencode(),
    }
}

pub fn theme_index(name: &str) -> usize {
    THEME_NAMES
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name.trim()))
        .unwrap_or(0)
}

pub fn theme_name(idx: usize) -> &'static str {
    THEME_NAMES[idx.min(THEME_NAMES.len() - 1)]
}

pub fn bg() -> Color32 {
    theme().bg
}
pub fn panel() -> Color32 {
    theme().panel
}
pub fn card() -> Color32 {
    theme().card
}
pub fn surface_hover() -> Color32 {
    theme().surface_hover
}
pub fn border() -> Color32 {
    theme().border
}
pub fn border_strong() -> Color32 {
    theme().border_strong
}
pub fn text_c() -> Color32 {
    theme().text
}
pub fn muted() -> Color32 {
    theme().muted
}
pub fn accent() -> Color32 {
    theme().accent
}
pub fn ok() -> Color32 {
    theme().ok
}
pub fn warn() -> Color32 {
    theme().warn
}
pub fn danger() -> Color32 {
    theme().danger
}
pub fn info() -> Color32 {
    theme().info
}

pub fn tint(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

pub fn apply_style(ctx: &egui::Context) {
    let t = theme();
    let m = metrics();
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = t.bg;
    visuals.window_fill = t.panel;
    visuals.window_stroke = Stroke::new(1.0, t.border_strong);
    visuals.extreme_bg_color = t.bg;
    visuals.faint_bg_color = t.card;
    visuals.selection.bg_fill = tint(t.accent, 48);
    visuals.selection.stroke = Stroke::new(1.0, t.accent);
    visuals.hyperlink_color = t.accent;
    visuals.override_text_color = Some(t.text);
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    visuals.widgets.inactive.bg_fill = t.card;
    visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, t.text);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, t.border);

    visuals.widgets.hovered.bg_fill = t.surface_hover;
    visuals.widgets.hovered.weak_bg_fill = t.surface_hover;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2, t.accent);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, t.border_strong);

    visuals.widgets.active.bg_fill = t.surface_active;
    visuals.widgets.active.weak_bg_fill = t.surface_active;
    visuals.widgets.active.fg_stroke = Stroke::new(1.2, t.accent);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, t.accent);

    visuals.widgets.open.bg_fill = t.surface_active;
    visuals.widgets.open.weak_bg_fill = t.surface_hover;
    visuals.widgets.open.fg_stroke = Stroke::new(1.2, t.accent);
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, t.border_strong);

    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.border);

    visuals.window_corner_radius = CornerRadius::same(8);
    let r = CornerRadius::same(5);
    visuals.widgets.noninteractive.corner_radius = r;
    visuals.widgets.inactive.corner_radius = r;
    visuals.widgets.hovered.corner_radius = r;
    visuals.widgets.active.corner_radius = r;
    visuals.widgets.open.corner_radius = r;

    ctx.set_visuals(visuals);
    ctx.all_styles_mut(|st| {
        st.spacing.item_spacing = m.item_spacing;
        st.spacing.button_padding = m.button_padding;
        st.spacing.interact_size.y = m.interact_y;
        st.spacing.combo_width = 160.0;
        st.text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(m.font_small));
        st.text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(m.font_body));
        st.text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(m.font_button));
        st.text_styles
            .insert(egui::TextStyle::Monospace, FontId::monospace(m.font_mono));
        st.text_styles.insert(
            egui::TextStyle::Heading,
            FontId::proportional(m.font_heading),
        );
    });
}

pub fn bar_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(panel())
        .inner_margin(Margin::symmetric(8, 3))
        .stroke(Stroke::new(1.0, border()))
}

pub fn panel_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(panel())
        .inner_margin(Margin::symmetric(8, 6))
        .stroke(Stroke::new(1.0, border()))
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(card())
        .stroke(Stroke::new(1.0, border()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 7))
}

pub fn composer_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(panel())
        .stroke(Stroke::new(1.0, border()))
        .corner_radius(CornerRadius::same(0))
        .inner_margin(Margin::symmetric(10, 5))
}

pub fn modal_frame(ctx: &egui::Context) -> egui::Frame {
    let t = theme();
    egui::Frame::new()
        .fill(ctx.global_style().visuals.window_fill)
        .stroke(Stroke::new(1.0, t.border_strong))
        .corner_radius(10)
        .inner_margin(14)
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(120),
        })
}

/// Primary accent CTA button (Connect, Send, Save, Run).
pub fn primary_button(label: &str) -> egui::Button<'static> {
    let m = metrics();
    egui::Button::new(RichText::new(label).strong().color(bg()))
        .fill(accent())
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(0.0, m.compact_btn_h))
}

/// Destructive solid button for confirmations (Delete, Stop).
pub fn danger_button(label: &str) -> egui::Button<'static> {
    let m = metrics();
    egui::Button::new(RichText::new(label).strong().color(Color32::WHITE))
        .fill(danger())
        .stroke(Stroke::NONE)
        .min_size(Vec2::new(0.0, m.compact_btn_h))
}

/// Subtle danger text button for secondary destructive triggers.
pub fn danger_ghost_button(label: &str) -> egui::Button<'static> {
    let m = metrics();
    egui::Button::new(RichText::new(label).color(danger()))
        .fill(tint(danger(), 22))
        .stroke(Stroke::new(1.0, tint(danger(), 90)))
        .min_size(Vec2::new(0.0, m.compact_btn_h))
}

/// Dense toolbar button with uniform height and corner radius.
pub trait CompactButton {
    fn compact(&mut self, label: impl Into<egui::WidgetText>) -> egui::Response;
}

impl CompactButton for egui::Ui {
    fn compact(&mut self, label: impl Into<egui::WidgetText>) -> egui::Response {
        let m = metrics();
        self.add(egui::Button::new(label).min_size(Vec2::new(0.0, m.compact_btn_h)))
    }
}

/// Compact pill badge for protocols, risk levels, tags, and status.
pub fn pill(ui: &mut egui::Ui, label: &str, color: Color32) {
    egui::Frame::NONE
        .fill(tint(color, 26))
        .stroke(Stroke::new(0.8, tint(color, 95)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(label)
                    .font(FontId::monospace(10.5))
                    .strong()
                    .color(color),
            );
        });
}

pub fn protocol_color(proto: &str) -> Color32 {
    let t = theme();
    match proto {
        "ssh" => t.info,
        "telnet" => t.warn,
        "serial" => t.ok,
        _ => t.muted,
    }
}

pub fn protocol_badge(ui: &mut egui::Ui, proto: &str) {
    let text = match proto {
        "ssh" => "SSH",
        "telnet" => "TEL",
        "serial" => "COM",
        "local" => "SH",
        other => other,
    };
    pill(ui, text, protocol_color(proto));
}

pub fn risk_badge(ui: &mut egui::Ui, risk: &str) {
    let t = theme();
    let (label, color) = match risk.to_ascii_lowercase().as_str() {
        "high" => ("HIGH", t.danger),
        "medium" | "med" => ("MED", t.warn),
        _ => ("LOW", t.ok),
    };
    pill(ui, label, color);
}

pub fn keycap(ui: &mut egui::Ui, shortcut: &str) {
    egui::Frame::NONE
        .fill(card())
        .stroke(Stroke::new(0.8, border()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(shortcut)
                    .font(FontId::monospace(10.5))
                    .color(muted()),
            );
        });
}

pub fn status_dot(ui: &mut egui::Ui, color: Color32, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0 + 2.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}

pub fn section_header(ui: &mut egui::Ui, title: &str) {
    ui.add_space(2.0);
    ui.label(
        RichText::new(title.to_uppercase())
            .font(FontId::proportional(11.0))
            .strong()
            .color(muted()),
    );
    ui.add_space(2.0);
}

pub fn empty_state(ui: &mut egui::Ui, title: &str, hint: &str) {
    ui.add_space(12.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).strong().color(muted()));
        if !hint.is_empty() {
            ui.label(RichText::new(hint).small().color(muted()));
        }
    });
    ui.add_space(8.0);
}

/// Compact segmented tab strip for tabbed windows and sidebar modes.
pub fn segmented_tabs<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    selected: &mut T,
    items: &[(T, &str)],
) -> bool {
    let mut changed = false;
    let m = metrics();
    egui::Frame::NONE
        .fill(bg())
        .stroke(Stroke::new(1.0, border()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for &(value, label) in items {
                    let active = *selected == value;
                    let button = egui::Button::new(
                        RichText::new(label)
                            .font(FontId::proportional(m.font_small + 0.5))
                            .color(if active { text_c() } else { muted() }),
                    )
                    .fill(if active { card() } else { Color32::TRANSPARENT })
                    .stroke(if active {
                        Stroke::new(1.0, border_strong())
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(CornerRadius::same(4))
                    .min_size(Vec2::new(0.0, m.compact_btn_h - 2.0));
                    if ui.add(button).clicked() && !active {
                        *selected = value;
                        changed = true;
                    }
                }
            });
        });
    changed
}

/// Interactive compact pill toggle for the status bar.
pub fn status_pill(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    active_color: Color32,
    tooltip: &str,
) -> egui::Response {
    let fill = if active {
        tint(active_color, 34)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if active {
        Stroke::new(0.8, tint(active_color, 130))
    } else {
        Stroke::new(0.8, border())
    };
    let color = if active { active_color } else { muted() };
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .font(FontId::monospace(10.5))
                .strong()
                .color(color),
        )
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 18.0)),
    )
    .on_hover_text(tooltip)
}

/// Standardized 2-column aligned form grid.
pub fn form_grid<R>(
    id: impl std::hash::Hash + std::fmt::Debug,
    ui: &mut egui::Ui,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing(Vec2::new(10.0, 6.0))
        .min_col_width(86.0)
        .show(ui, add_contents)
        .inner
}

/// Standardized modal footer with right-aligned primary/cancel actions and optional left slot.
pub fn dialog_footer(
    ui: &mut egui::Ui,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        left(ui);
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

pub fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GiB", b / GB)
    } else if b >= MB {
        format!("{:.1} MiB", b / MB)
    } else if b >= KB {
        format!("{:.1} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Vector icons for the collapsed left Activity Rail — 100% font-independent,
/// uniform 1.4px stroke weight across Linux, macOS, and Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailIcon {
    SidebarExpand,
    Connect,
    CommandPalette,
    Sessions,
    Grid,
    Diff,
    BatchAudit,
    Toolbox,
    Sftp,
    Tunnels,
    Logs,
    Settings,
}

pub fn paint_rail_icon(painter: &egui::Painter, c: Pos2, icon: RailIcon, color: Color32) {
    let st = Stroke::new(1.4, color);
    match icon {
        RailIcon::SidebarExpand => {
            let r = Rect::from_center_size(c, Vec2::new(13.0, 10.5));
            painter.rect_stroke(r, 2.0, st, egui::StrokeKind::Inside);
            painter.vline(r.left() + 4.2, r.y_range(), st);
            let cx = r.left() + 7.2;
            painter.line_segment([Pos2::new(cx, c.y - 2.2), Pos2::new(cx + 2.3, c.y)], st);
            painter.line_segment([Pos2::new(cx + 2.3, c.y), Pos2::new(cx, c.y + 2.2)], st);
        }
        RailIcon::Connect => {
            painter.line_segment([Pos2::new(c.x - 5.0, c.y), Pos2::new(c.x + 5.0, c.y)], st);
            painter.line_segment([Pos2::new(c.x, c.y - 5.0), Pos2::new(c.x, c.y + 5.0)], st);
        }
        RailIcon::CommandPalette => {
            let r = Rect::from_center_size(c, Vec2::new(13.0, 10.5));
            painter.rect_stroke(r, 2.0, st, egui::StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(c.x - 3.6, c.y - 2.2), Pos2::new(c.x - 1.0, c.y)],
                st,
            );
            painter.line_segment(
                [Pos2::new(c.x - 1.0, c.y), Pos2::new(c.x - 3.6, c.y + 2.2)],
                st,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + 0.6, c.y + 2.2),
                    Pos2::new(c.x + 3.8, c.y + 2.2),
                ],
                st,
            );
        }
        RailIcon::Sessions => {
            let back = Rect::from_center_size(c + Vec2::new(1.6, -1.4), Vec2::new(10.0, 8.0));
            let front = Rect::from_center_size(c + Vec2::new(-1.4, 1.4), Vec2::new(10.0, 8.0));
            painter.rect_stroke(back, 1.5, st, egui::StrokeKind::Inside);
            painter.rect_filled(front, 1.5, panel());
            painter.rect_stroke(front, 1.5, st, egui::StrokeKind::Inside);
        }
        RailIcon::Grid => {
            for (dx, dy) in [(-3.2, -3.2), (3.2, -3.2), (-3.2, 3.2), (3.2, 3.2)] {
                let cell = Rect::from_center_size(c + Vec2::new(dx, dy), Vec2::new(4.8, 4.8));
                painter.rect_stroke(cell, 1.0, st, egui::StrokeKind::Inside);
            }
        }
        RailIcon::Diff => {
            let r = Rect::from_center_size(c, Vec2::new(13.0, 10.5));
            painter.rect_stroke(r, 2.0, st, egui::StrokeKind::Inside);
            painter.vline(c.x, r.y_range(), st);
            painter.line_segment([Pos2::new(c.x - 4.4, c.y), Pos2::new(c.x - 1.8, c.y)], st);
            painter.line_segment([Pos2::new(c.x + 1.8, c.y), Pos2::new(c.x + 4.4, c.y)], st);
            painter.line_segment(
                [
                    Pos2::new(c.x + 3.1, c.y - 1.3),
                    Pos2::new(c.x + 3.1, c.y + 1.3),
                ],
                st,
            );
        }
        RailIcon::BatchAudit => {
            for dy in [-3.6f32, 0.0, 3.6] {
                let bar = Rect::from_center_size(c + Vec2::new(0.0, dy), Vec2::new(12.6, 2.8));
                painter.rect_stroke(bar, 1.0, st, egui::StrokeKind::Inside);
                painter.circle_filled(Pos2::new(bar.left() + 1.8, bar.center().y), 0.8, color);
            }
        }
        RailIcon::Toolbox => {
            let top = Pos2::new(c.x, c.y - 4.4);
            let left = Pos2::new(c.x - 4.6, c.y + 3.6);
            let right = Pos2::new(c.x + 4.6, c.y + 3.6);
            painter.line_segment([top, left], st);
            painter.line_segment([top, right], st);
            painter.line_segment([left, right], st);
            for p in [top, left, right] {
                painter.circle_filled(p, 1.8, color);
            }
        }
        RailIcon::Sftp => {
            let body = Rect::from_min_max(
                Pos2::new(c.x - 6.2, c.y - 2.6),
                Pos2::new(c.x + 6.2, c.y + 4.8),
            );
            let tab = Rect::from_min_max(
                Pos2::new(c.x - 6.2, c.y - 4.8),
                Pos2::new(c.x - 1.0, c.y - 2.2),
            );
            painter.rect_stroke(tab, 1.0, st, egui::StrokeKind::Inside);
            painter.rect_filled(body, 1.5, panel());
            painter.rect_stroke(body, 1.5, st, egui::StrokeKind::Inside);
        }
        RailIcon::Tunnels => {
            let y1 = c.y - 2.4;
            let y2 = c.y + 2.4;
            painter.line_segment([Pos2::new(c.x - 5.2, y1), Pos2::new(c.x + 5.0, y1)], st);
            painter.line_segment(
                [Pos2::new(c.x + 2.6, y1 - 2.0), Pos2::new(c.x + 5.0, y1)],
                st,
            );
            painter.line_segment(
                [Pos2::new(c.x + 2.6, y1 + 2.0), Pos2::new(c.x + 5.0, y1)],
                st,
            );
            painter.line_segment([Pos2::new(c.x + 5.2, y2), Pos2::new(c.x - 5.0, y2)], st);
            painter.line_segment(
                [Pos2::new(c.x - 2.6, y2 - 2.0), Pos2::new(c.x - 5.0, y2)],
                st,
            );
            painter.line_segment(
                [Pos2::new(c.x - 2.6, y2 + 2.0), Pos2::new(c.x - 5.0, y2)],
                st,
            );
        }
        RailIcon::Logs => {
            for (dy, w) in [(-3.6f32, 8.4f32), (0.0, 8.4), (3.6, 5.6)] {
                painter.circle_filled(Pos2::new(c.x - 5.0, c.y + dy), 1.0, color);
                painter.line_segment(
                    [
                        Pos2::new(c.x - 2.6, c.y + dy),
                        Pos2::new(c.x - 2.6 + w, c.y + dy),
                    ],
                    st,
                );
            }
        }
        RailIcon::Settings => {
            for (dy, kx) in [(-3.8f32, -2.0f32), (0.0, 2.4), (3.8, -0.8)] {
                let y = c.y + dy;
                painter.line_segment([Pos2::new(c.x - 5.5, y), Pos2::new(c.x + 5.5, y)], st);
                painter.circle_filled(Pos2::new(c.x + kx, y), 1.9, panel());
                painter.circle_stroke(Pos2::new(c.x + kx, y), 1.9, st);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabVisualState {
    Alert,
    Opening,
    Exited,
    Recording,
    Unread,
    Live,
}

/// Vector status indicator inside each session tab — eliminates oversized
/// fallback font glyphs (`○` / `⏺`) and keeps baseline alignment exact.
pub fn paint_tab_status_dot(
    painter: &egui::Painter,
    c: Pos2,
    state: TabVisualState,
    anim_secs: f64,
) {
    match state {
        TabVisualState::Alert => {
            painter.circle_filled(c, 4.6, tint(danger(), 60));
            painter.circle_filled(c, 2.9, danger());
        }
        TabVisualState::Opening => {
            let angle = (anim_secs * 5.5) as f32;
            let r = 3.2f32;
            let mut pts = Vec::with_capacity(9);
            for step in 0..=8 {
                let a = angle + (step as f32 / 8.0) * std::f32::consts::PI * 1.35;
                pts.push(Pos2::new(c.x + a.cos() * r, c.y + a.sin() * r));
            }
            painter.add(egui::Shape::line(pts, Stroke::new(1.4, accent())));
        }
        TabVisualState::Exited => {
            painter.circle_stroke(c, 2.9, Stroke::new(1.3, muted()));
        }
        TabVisualState::Recording => {
            painter.circle_stroke(c, 3.8, Stroke::new(1.0, tint(ok(), 130)));
            painter.circle_filled(c, 2.2, ok());
        }
        TabVisualState::Unread => {
            painter.circle_filled(c, 3.1, accent());
        }
        TabVisualState::Live => {
            painter.circle_filled(c, 2.6, ok());
        }
    }
}

/// Translate raw socket / SSH error strings into a concise NOC diagnosis headline
/// plus a cleaned technical detail line.
pub fn humanize_connection_error(raw: &str) -> (&'static str, String) {
    let lower = raw.to_lowercase();
    let headline = if lower.contains("network is unreachable") || lower.contains("no route to host")
    {
        "Network or route unreachable — check VPN, gateway, or device reachability"
    } else if lower.contains("timed out") || lower.contains("timeout") {
        "Connection timed out — target host did not respond (firewall, ACL, or down)"
    } else if lower.contains("connection refused") {
        "Connection refused — target IP is reachable, but the service port is closed"
    } else if lower.contains("host key") || lower.contains("known_hosts") {
        "SSH host-key verification failed — server fingerprint is untrusted or changed"
    } else if lower.contains("authentication")
        || lower.contains("permission denied")
        || lower.contains("auth")
    {
        "Authentication failed — verify username, credential vault password, or SSH key"
    } else if lower.contains("name or service not known")
        || lower.contains("nodename nor servname")
        || lower.contains("failed to lookup")
    {
        "DNS resolution failed — hostname could not be resolved"
    } else {
        "Could not establish remote session"
    };
    let detail = raw
        .trim()
        .strip_prefix("io error: ")
        .unwrap_or(raw.trim())
        .to_string();
    (headline, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_lookup_supports_all_palettes() {
        assert_eq!(theme_index("nord"), 4);
        assert_eq!(theme_name(4), "Nord");
        assert_eq!(theme_index("unknown"), 0);
        for i in 0..THEME_NAMES.len() {
            let t = theme_for(i);
            assert_ne!(t.bg, t.text);
            assert_ne!(t.panel, t.accent);
        }
    }

    #[test]
    fn compact_density_is_tighter_than_standard() {
        let c = UiDensity::Compact.metrics();
        let s = UiDensity::Standard.metrics();
        assert!(c.menubar_h < s.menubar_h);
        assert!(c.tabbar_h < s.tabbar_h);
        assert!(c.statusbar_h < s.statusbar_h);
        assert!(c.device_row_h < s.device_row_h);
        assert!(c.font_body < s.font_body);
    }

    #[test]
    fn human_bytes_formats_units() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
    }
}
