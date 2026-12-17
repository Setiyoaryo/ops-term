//! Pre/Post maintenance terminal snapshots and side-by-side / unified diff viewer.
//!
//! Designed for NOC & network maintenance windows (e.g., comparing `show bgp summary`,
//! `show isis adjacency`, `show interfaces terse`, or `show configuration` before and
//! after a change) directly inside OpsTerm without external diff tools.

use crate::ui_kit::{
    accent, border, card, danger, empty_state, muted, ok, panel, pill, primary_button,
    section_header, status_pill, tint, warn, CompactButton,
};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Layout, Margin, RichText, Stroke, Vec2,
};

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub id: u64,
    pub label: String,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffRow {
    Equal {
        left_no: usize,
        right_no: usize,
        text: String,
    },
    Removed {
        left_no: usize,
        text: String,
    },
    Added {
        right_no: usize,
        text: String,
    },
    Changed {
        left_no: usize,
        left: String,
        right_no: usize,
        right: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffResult {
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
    pub equal: usize,
    pub rows: Vec<DiffRow>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffViewMode {
    #[default]
    SideBySide,
    Unified,
}

fn normalize_line(line: &str, ignore_ws: bool) -> String {
    if ignore_ws {
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        line.trim_end_matches('\r').to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawEdit {
    Keep(usize, usize),
    Remove(usize),
    Add(usize),
}

/// Compute a fast, bounded line diff between `before` and `after`.
/// Pairs adjacent removal/addition runs into side-by-side `Changed` rows.
pub fn compute_diff(before: &str, after: &str, ignore_ws: bool) -> DiffResult {
    let left_raw: Vec<&str> = before.lines().map(|l| l.trim_end_matches('\r')).collect();
    let right_raw: Vec<&str> = after.lines().map(|l| l.trim_end_matches('\r')).collect();
    let left_norm: Vec<String> = left_raw
        .iter()
        .map(|l| normalize_line(l, ignore_ws))
        .collect();
    let right_norm: Vec<String> = right_raw
        .iter()
        .map(|l| normalize_line(l, ignore_ws))
        .collect();

    // Trim matching prefix and suffix so huge configs with small edits diff in microseconds.
    let mut prefix = 0usize;
    while prefix < left_norm.len()
        && prefix < right_norm.len()
        && left_norm[prefix] == right_norm[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while prefix + suffix < left_norm.len()
        && prefix + suffix < right_norm.len()
        && left_norm[left_norm.len() - 1 - suffix] == right_norm[right_norm.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let l_mid = &left_norm[prefix..left_norm.len() - suffix];
    let r_mid = &right_norm[prefix..right_norm.len() - suffix];

    let mut edits = Vec::with_capacity(left_raw.len().max(right_raw.len()));
    for i in 0..prefix {
        edits.push(RawEdit::Keep(i, i));
    }

    // Use exact LCS DP when the differing middle section fits comfortably in memory,
    // otherwise use a sliding lookahead matcher so memory and latency stay tiny.
    const MAX_DP_CELLS: usize = 900_000;
    if l_mid.len().saturating_mul(r_mid.len()) <= MAX_DP_CELLS {
        let n = l_mid.len();
        let m = r_mid.len();
        let stride = m + 1;
        let mut dp = vec![0u32; (n + 1) * stride];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * stride + j] = if l_mid[i] == r_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let mut i = 0;
        let mut j = 0;
        while i < n && j < m {
            if l_mid[i] == r_mid[j] {
                edits.push(RawEdit::Keep(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                edits.push(RawEdit::Remove(prefix + i));
                i += 1;
            } else {
                edits.push(RawEdit::Add(prefix + j));
                j += 1;
            }
        }
        while i < n {
            edits.push(RawEdit::Remove(prefix + i));
            i += 1;
        }
        while j < m {
            edits.push(RawEdit::Add(prefix + j));
            j += 1;
        }
    } else {
        let mut i = 0usize;
        let mut j = 0usize;
        const LOOKAHEAD: usize = 32;
        while i < l_mid.len() && j < r_mid.len() {
            if l_mid[i] == r_mid[j] {
                edits.push(RawEdit::Keep(prefix + i, prefix + j));
                i += 1;
                j += 1;
                continue;
            }
            let r_match =
                (1..=LOOKAHEAD.min(r_mid.len() - j - 1)).find(|&d| l_mid[i] == r_mid[j + d]);
            let l_match =
                (1..=LOOKAHEAD.min(l_mid.len() - i - 1)).find(|&d| l_mid[i + d] == r_mid[j]);
            match (l_match, r_match) {
                (Some(dl), Some(dr)) if dl <= dr => {
                    for k in 0..dl {
                        edits.push(RawEdit::Remove(prefix + i + k));
                    }
                    i += dl;
                }
                (_, Some(dr)) => {
                    for k in 0..dr {
                        edits.push(RawEdit::Add(prefix + j + k));
                    }
                    j += dr;
                }
                (Some(dl), None) => {
                    for k in 0..dl {
                        edits.push(RawEdit::Remove(prefix + i + k));
                    }
                    i += dl;
                }
                (None, None) => {
                    edits.push(RawEdit::Remove(prefix + i));
                    edits.push(RawEdit::Add(prefix + j));
                    i += 1;
                    j += 1;
                }
            }
        }
        while i < l_mid.len() {
            edits.push(RawEdit::Remove(prefix + i));
            i += 1;
        }
        while j < r_mid.len() {
            edits.push(RawEdit::Add(prefix + j));
            j += 1;
        }
    }

    let l_tail_start = left_norm.len() - suffix;
    let r_tail_start = right_norm.len() - suffix;
    for k in 0..suffix {
        edits.push(RawEdit::Keep(l_tail_start + k, r_tail_start + k));
    }

    // Coalesce contiguous Remove + Add runs into paired Changed rows.
    let mut result = DiffResult::default();
    let mut idx = 0;
    while idx < edits.len() {
        match edits[idx] {
            RawEdit::Keep(li, ri) => {
                result.equal += 1;
                result.rows.push(DiffRow::Equal {
                    left_no: li + 1,
                    right_no: ri + 1,
                    text: right_raw[ri].to_string(),
                });
                idx += 1;
            }
            RawEdit::Remove(_) => {
                let mut rem = Vec::new();
                while idx < edits.len() {
                    if let RawEdit::Remove(li) = edits[idx] {
                        rem.push(li);
                        idx += 1;
                    } else {
                        break;
                    }
                }
                let mut add = Vec::new();
                while idx < edits.len() {
                    if let RawEdit::Add(ri) = edits[idx] {
                        add.push(ri);
                        idx += 1;
                    } else {
                        break;
                    }
                }
                let paired = rem.len().min(add.len());
                for p in 0..paired {
                    result.changed += 1;
                    result.rows.push(DiffRow::Changed {
                        left_no: rem[p] + 1,
                        left: left_raw[rem[p]].to_string(),
                        right_no: add[p] + 1,
                        right: right_raw[add[p]].to_string(),
                    });
                }
                for &li in &rem[paired..] {
                    result.removed += 1;
                    result.rows.push(DiffRow::Removed {
                        left_no: li + 1,
                        text: left_raw[li].to_string(),
                    });
                }
                for &ri in &add[paired..] {
                    result.added += 1;
                    result.rows.push(DiffRow::Added {
                        right_no: ri + 1,
                        text: right_raw[ri].to_string(),
                    });
                }
            }
            RawEdit::Add(ri) => {
                result.added += 1;
                result.rows.push(DiffRow::Added {
                    right_no: ri + 1,
                    text: right_raw[ri].to_string(),
                });
                idx += 1;
            }
        }
    }
    result
}

pub fn format_unified_diff(diff: &DiffResult, left_title: &str, right_title: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("--- {left_title}\n+++ {right_title}\n"));
    for row in &diff.rows {
        match row {
            DiffRow::Equal { text, .. } => {
                out.push_str(&format!(" {text}\n"));
            }
            DiffRow::Removed { text, .. } => {
                out.push_str(&format!("-{text}\n"));
            }
            DiffRow::Added { text, .. } => {
                out.push_str(&format!("+{text}\n"));
            }
            DiffRow::Changed { left, right, .. } => {
                out.push_str(&format!("-{left}\n+{right}\n"));
            }
        }
    }
    out
}

pub fn format_markdown_report(diff: &DiffResult, left_title: &str, right_title: &str) -> String {
    let mut out = String::new();
    out.push_str("# Pre/Post Maintenance Diff Report\n\n");
    out.push_str(&format!("- **Baseline (Pre)**: `{left_title}`\n"));
    out.push_str(&format!("- **Current (Post)**: `{right_title}`\n"));
    out.push_str(&format!(
        "- **Summary**: `~{}` changed · `+{}` added · `-{}` removed · `={}` unchanged\n\n",
        diff.changed, diff.added, diff.removed, diff.equal
    ));
    out.push_str("```diff\n");
    for row in &diff.rows {
        match row {
            DiffRow::Equal { .. } => {}
            DiffRow::Removed { left_no, text } => {
                out.push_str(&format!("- [L{left_no:04}] {text}\n"));
            }
            DiffRow::Added { right_no, text } => {
                out.push_str(&format!("+ [R{right_no:04}] {text}\n"));
            }
            DiffRow::Changed {
                left_no,
                left,
                right_no,
                right,
            } => {
                out.push_str(&format!(
                    "- [L{left_no:04}] {left}\n+ [R{right_no:04}] {right}\n"
                ));
            }
        }
    }
    if diff.changed == 0 && diff.added == 0 && diff.removed == 0 {
        out.push_str("# No differences detected (Pre and Post match).\n");
    }
    out.push_str("```\n");
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedDiffKey {
    left_id: u64,
    right_id: u64,
    ignore_ws: bool,
}

pub struct DiffWindowState {
    pub open: bool,
    pub snapshots: Vec<Snapshot>,
    pub next_id: u64,
    pub left_idx: usize,
    pub right_idx: usize,
    pub view_mode: DiffViewMode,
    pub changed_only: bool,
    pub ignore_whitespace: bool,
    pub filter: String,
    pub note_label: String,
    cache: Option<(CachedDiffKey, DiffResult)>,
}

impl Default for DiffWindowState {
    fn default() -> Self {
        Self {
            open: false,
            snapshots: Vec::new(),
            next_id: 1,
            left_idx: 0,
            right_idx: 0,
            view_mode: DiffViewMode::SideBySide,
            changed_only: false,
            ignore_whitespace: true,
            filter: String::new(),
            note_label: String::new(),
            cache: None,
        }
    }
}

pub enum DiffUiAction {
    CaptureActive { last_block_only: bool },
    CopyText(String),
    SaveNote(String),
}

impl DiffWindowState {
    pub fn push_snapshot(
        &mut self,
        session_title: &str,
        captured_at: &str,
        custom_label: Option<&str>,
        content: String,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let phase = if self.snapshots.is_empty() {
            "PRE"
        } else {
            "POST"
        };
        let label = match custom_label.map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => format!("#{id} [{custom}] {session_title} ({captured_at})"),
            None => format!("#{id} [{phase}] {session_title} ({captured_at})"),
        };
        self.snapshots.push(Snapshot { id, label, content });
        let last = self.snapshots.len() - 1;
        if self.snapshots.len() == 1 {
            self.left_idx = 0;
            self.right_idx = 0;
        } else {
            self.left_idx = last - 1;
            self.right_idx = last;
        }
        self.cache = None;
        last
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        active_session_title: Option<&str>,
    ) -> Option<DiffUiAction> {
        if !self.open {
            return None;
        }
        let mut open = self.open;
        let mut action = None;
        egui::Window::new("Pre/Post Maintenance Snapshot Diff")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(920.0)
            .default_height(560.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add(
                        egui::TextEdit::singleline(&mut self.note_label)
                            .hint_text("Tag (e.g. PRE-BGP, POST-UPGRADE)")
                            .desired_width(180.0),
                    );
                    let can_capture = active_session_title.is_some();
                    if ui
                        .add_enabled(can_capture, primary_button("+ Snapshot Last Cmd"))
                        .on_hover_text("Capture the most recent command block from the active tab")
                        .clicked()
                    {
                        action = Some(DiffUiAction::CaptureActive {
                            last_block_only: true,
                        });
                    }
                    if ui
                        .add_enabled(can_capture, egui::Button::new("+ Snapshot Screen"))
                        .on_hover_text("Capture selection (if any) or full scrollback of active tab")
                        .clicked()
                    {
                        action = Some(DiffUiAction::CaptureActive {
                            last_block_only: false,
                        });
                    }
                    if !self.snapshots.is_empty() && ui.compact("Clear All").clicked() {
                        self.snapshots.clear();
                        self.left_idx = 0;
                        self.right_idx = 0;
                        self.cache = None;
                    }
                });

                if self.snapshots.is_empty() {
                    ui.add_space(16.0);
                    empty_state(
                        ui,
                        "No maintenance snapshots captured yet",
                        "Run a check (e.g. show bgp summary / show interfaces terse), click '+ Snapshot Last Cmd' before your maintenance, then capture again after the change to inspect exact line differences.",
                    );
                    return;
                }

                self.left_idx = self.left_idx.min(self.snapshots.len() - 1);
                self.right_idx = self.right_idx.min(self.snapshots.len() - 1);

                ui.add_space(4.0);
                section_header(ui, "Compare Snapshots");
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Baseline (Pre):").small().color(muted()));
                    egui::ComboBox::from_id_salt("diff-left-snap")
                        .selected_text(&self.snapshots[self.left_idx].label)
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for (i, snap) in self.snapshots.iter().enumerate() {
                                ui.selectable_value(&mut self.left_idx, i, &snap.label);
                            }
                        });
                    if ui.compact("Swap").on_hover_text("Swap Pre and Post").clicked() {
                        std::mem::swap(&mut self.left_idx, &mut self.right_idx);
                    }
                    ui.label(RichText::new("Current (Post):").small().color(muted()));
                    egui::ComboBox::from_id_salt("diff-right-snap")
                        .selected_text(&self.snapshots[self.right_idx].label)
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for (i, snap) in self.snapshots.iter().enumerate() {
                                ui.selectable_value(&mut self.right_idx, i, &snap.label);
                            }
                        });
                });

                let key = CachedDiffKey {
                    left_id: self.snapshots[self.left_idx].id,
                    right_id: self.snapshots[self.right_idx].id,
                    ignore_ws: self.ignore_whitespace,
                };
                if self.cache.as_ref().map(|(k, _)| k) != Some(&key) {
                    let computed = compute_diff(
                        &self.snapshots[self.left_idx].content,
                        &self.snapshots[self.right_idx].content,
                        self.ignore_whitespace,
                    );
                    self.cache = Some((key, computed));
                }
                let diff = &self.cache.as_ref().unwrap().1;

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    pill(ui, &format!("~{} changed", diff.changed), warn());
                    pill(ui, &format!("+{} added", diff.added), ok());
                    pill(ui, &format!("-{} removed", diff.removed), danger());
                    pill(ui, &format!("={} same", diff.equal), muted());
                    ui.separator();
                    if status_pill(
                        ui,
                        "Side-by-Side",
                        self.view_mode == DiffViewMode::SideBySide,
                        accent(),
                        "Two-column Pre vs Post view",
                    )
                    .clicked()
                    {
                        self.view_mode = DiffViewMode::SideBySide;
                    }
                    if status_pill(
                        ui,
                        "Unified",
                        self.view_mode == DiffViewMode::Unified,
                        accent(),
                        "Single-column unified diff",
                    )
                    .clicked()
                    {
                        self.view_mode = DiffViewMode::Unified;
                    }
                    ui.checkbox(&mut self.changed_only, "Changes only");
                    ui.checkbox(&mut self.ignore_whitespace, "Ignore extra spaces");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Filter diff lines…")
                            .desired_width(140.0),
                    );
                    if ui.compact("Copy Unified").clicked() {
                        action = Some(DiffUiAction::CopyText(format_unified_diff(
                            diff,
                            &self.snapshots[self.left_idx].label,
                            &self.snapshots[self.right_idx].label,
                        )));
                    }
                    if ui.compact("Copy MD Report").clicked() {
                        action = Some(DiffUiAction::CopyText(format_markdown_report(
                            diff,
                            &self.snapshots[self.left_idx].label,
                            &self.snapshots[self.right_idx].label,
                        )));
                    }
                    if ui.compact("To Scratchpad").clicked() {
                        action = Some(DiffUiAction::SaveNote(format_markdown_report(
                            diff,
                            &self.snapshots[self.left_idx].label,
                            &self.snapshots[self.right_idx].label,
                        )));
                    }
                });

                ui.separator();
                let needle = self.filter.trim().to_lowercase();
                let filtered: Vec<&DiffRow> = diff
                    .rows
                    .iter()
                    .filter(|row| {
                        if self.changed_only && matches!(row, DiffRow::Equal { .. }) {
                            return false;
                        }
                        if needle.is_empty() {
                            return true;
                        }
                        match row {
                            DiffRow::Equal { text, .. }
                            | DiffRow::Removed { text, .. }
                            | DiffRow::Added { text, .. } => text.to_lowercase().contains(&needle),
                            DiffRow::Changed { left, right, .. } => {
                                left.to_lowercase().contains(&needle)
                                    || right.to_lowercase().contains(&needle)
                            }
                        }
                    })
                    .collect();

                egui::Frame::NONE
                    .fill(panel())
                    .stroke(Stroke::new(1.0, border()))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("noc-diff-scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if filtered.is_empty() {
                                    ui.label(
                                        RichText::new("No matching diff lines.")
                                            .small()
                                            .color(muted()),
                                    );
                                    return;
                                }
                                let mono = FontId::monospace(12.0);
                                match self.view_mode {
                                    DiffViewMode::Unified => {
                                        for row in filtered {
                                            match row {
                                                DiffRow::Equal {
                                                    left_no, text, ..
                                                } => {
                                                    draw_diff_line(
                                                        ui,
                                                        &mono,
                                                        &format!("{left_no:4}   {text}"),
                                                        Color32::TRANSPARENT,
                                                        muted(),
                                                    );
                                                }
                                                DiffRow::Removed { left_no, text } => {
                                                    draw_diff_line(
                                                        ui,
                                                        &mono,
                                                        &format!("{left_no:4} - {text}"),
                                                        tint(danger(), 32),
                                                        danger(),
                                                    );
                                                }
                                                DiffRow::Added { right_no, text } => {
                                                    draw_diff_line(
                                                        ui,
                                                        &mono,
                                                        &format!("{right_no:4} + {text}"),
                                                        tint(ok(), 32),
                                                        ok(),
                                                    );
                                                }
                                                DiffRow::Changed {
                                                    left_no,
                                                    left,
                                                    right_no,
                                                    right,
                                                } => {
                                                    draw_diff_line(
                                                        ui,
                                                        &mono,
                                                        &format!("{left_no:4} - {left}"),
                                                        tint(danger(), 32),
                                                        danger(),
                                                    );
                                                    draw_diff_line(
                                                        ui,
                                                        &mono,
                                                        &format!("{right_no:4} + {right}"),
                                                        tint(ok(), 32),
                                                        ok(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    DiffViewMode::SideBySide => {
                                        let col_w = ((ui.available_width() - 12.0) / 2.0).max(160.0);
                                        egui::Grid::new("noc-diff-sbs-grid")
                                            .num_columns(2)
                                            .spacing(Vec2::new(8.0, 2.0))
                                            .min_col_width(col_w)
                                            .max_col_width(col_w)
                                            .show(ui, |ui| {
                                                for row in filtered {
                                                    match row {
                                                        DiffRow::Equal {
                                                            left_no,
                                                            right_no,
                                                            text,
                                                        } => {
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                &format!("{left_no:4}  {text}"),
                                                                Color32::TRANSPARENT,
                                                                muted(),
                                                            );
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                &format!("{right_no:4}  {text}"),
                                                                Color32::TRANSPARENT,
                                                                muted(),
                                                            );
                                                        }
                                                        DiffRow::Removed { left_no, text } => {
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                &format!("{left_no:4} - {text}"),
                                                                tint(danger(), 34),
                                                                danger(),
                                                            );
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                "",
                                                                card(),
                                                                muted(),
                                                            );
                                                        }
                                                        DiffRow::Added { right_no, text } => {
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                "",
                                                                card(),
                                                                muted(),
                                                            );
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                &format!("{right_no:4} + {text}"),
                                                                tint(ok(), 34),
                                                                ok(),
                                                            );
                                                        }
                                                        DiffRow::Changed {
                                                            left_no,
                                                            left,
                                                            right_no,
                                                            right,
                                                        } => {
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                &format!("{left_no:4} ~ {left}"),
                                                                tint(warn(), 30),
                                                                danger(),
                                                            );
                                                            draw_diff_cell(
                                                                ui,
                                                                col_w,
                                                                &mono,
                                                                &format!("{right_no:4} ~ {right}"),
                                                                tint(ok(), 30),
                                                                ok(),
                                                            );
                                                        }
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                    }
                                }
                            });
                    });
            });
        self.open = open;
        action
    }
}

fn draw_diff_line(ui: &mut egui::Ui, font: &FontId, text: &str, bg_fill: Color32, fg: Color32) {
    let w = ui.available_width();
    egui::Frame::NONE
        .fill(bg_fill)
        .inner_margin(Margin::symmetric(4, 1))
        .show(ui, |ui| {
            ui.set_min_width(w);
            ui.add(egui::Label::new(RichText::new(text).font(font.clone()).color(fg)).truncate());
        });
}

fn draw_diff_cell(
    ui: &mut egui::Ui,
    width: f32,
    font: &FontId,
    text: &str,
    bg_fill: Color32,
    fg: Color32,
) {
    egui::Frame::NONE
        .fill(bg_fill)
        .inner_margin(Margin::symmetric(4, 1))
        .show(ui, |ui| {
            ui.set_width((width - 8.0).max(40.0));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(
                    egui::Label::new(RichText::new(text).font(font.clone()).color(fg)).truncate(),
                );
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_bgp_pre_post_diff_accurately() {
        let pre = "Peer         AS      State\n10.0.0.1     65001   Established\n10.0.0.2     65002   Established\n10.0.0.3     65003   Active\n";
        let post = "Peer         AS      State\n10.0.0.1     65001   Established\n10.0.0.2     65002   Active\n10.0.0.3     65003   Established\n10.0.0.4     65004   Established\n";
        let diff = compute_diff(pre, post, true);
        assert_eq!(diff.equal, 2);
        assert_eq!(diff.changed, 2);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 0);
        let md = format_markdown_report(&diff, "PRE", "POST");
        assert!(md.contains("10.0.0.2"));
        assert!(md.contains("+ [R0005] 10.0.0.4"));
    }

    #[test]
    fn handles_identical_snapshots_with_whitespace_tolerance() {
        let a = "xe-0/0/0    up    up\nxe-0/0/1    up    up";
        let b = "xe-0/0/0  up  up\nxe-0/0/1    up    up";
        let diff = compute_diff(a, b, true);
        assert_eq!(diff.changed, 0);
        assert_eq!(diff.added, 0);
        assert_eq!(diff.removed, 0);
        assert_eq!(diff.equal, 2);
    }
}
