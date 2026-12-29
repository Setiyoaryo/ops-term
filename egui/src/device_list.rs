//! Virtualized compact device rows and the folder-aware device tree.
use super::ui_kit::{
    accent, border, card, metrics, muted, ok, protocol_color, surface_hover, text_c, tint, warn,
};
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Stroke, Vec2};
use opsterm_core::domain::{Folder, SavedSession};
use std::collections::{HashMap, HashSet};

fn label(ui: &egui::Ui, rect: Rect, text: &str, size: f32, color: Color32) {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.into(), FontId::proportional(size), color);
    job.wrap.max_width = rect.width().max(10.0);
    job.wrap.max_rows = 1;
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
    let pos = Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0);
    ui.painter().with_clip_rect(rect).galley(pos, galley, color);
}

pub type FolderChoice = (String, Option<String>);

pub enum Action {
    Activate(usize),
    OpenNew(usize),
    Edit(usize),
    Delete(usize),
    ToggleFavorite(usize),
    PickFolder(usize),
    ConnectFolder(String),
    ConnectFolderGrid(String),
    AuditFolder(String),
    NewSubfolder(String),
    RenameFolder(String),
    DeleteFolder(String),
}

#[cfg(test)]
pub fn show(
    ui: &mut egui::Ui,
    devices: &[SavedSession],
    indices: &[usize],
    active: Option<&str>,
    folder_choices: &[FolderChoice],
) -> Option<Action> {
    show_with_live(
        ui,
        devices,
        indices,
        active,
        &HashSet::new(),
        folder_choices,
    )
}

pub fn show_with_live(
    ui: &mut egui::Ui,
    devices: &[SavedSession],
    indices: &[usize],
    active: Option<&str>,
    live_ids: &HashSet<&str>,
    folder_choices: &[FolderChoice],
) -> Option<Action> {
    let mut action = None;
    let row_h = metrics().device_row_h;
    egui::ScrollArea::vertical()
        .id_salt("device-list")
        .auto_shrink([false, false])
        .show_rows(ui, row_h, indices.len(), |ui, range| {
            for row_index in range {
                let index = indices[row_index];
                let id = devices[index].id.as_str();
                let selected = active == Some(id);
                let live = live_ids.contains(id);
                if let Some(next) = row(ui, index, &devices[index], selected, live, folder_choices)
                {
                    action = Some(next);
                }
            }
        });
    action
}

pub fn row(
    ui: &mut egui::Ui,
    index: usize,
    device: &SavedSession,
    selected: bool,
    live: bool,
    folder_choices: &[FolderChoice],
) -> Option<Action> {
    let mut action = None;
    let row_h = metrics().device_row_h;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    // Use pointer geometry rather than `response.hovered()`: once the inline
    // Edit/favorite buttons appear, they sit on top of the row and steal
    // widget hover, which makes the row flip between the SSH badge and Edit
    // every frame under a stationary pointer.
    let row_hovered = ui.rect_contains_pointer(rect);
    if selected || row_hovered {
        ui.painter()
            .rect_filled(rect, 4.0, if selected { card() } else { surface_hover() });
    }
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min + Vec2::new(0.0, 5.0), Vec2::new(2.5, row_h - 10.0)),
            1.5,
            accent(),
        );
    } else if live {
        ui.painter()
            .circle_filled(Pos2::new(rect.left() + 5.0, rect.top() + 11.5), 2.5, ok());
    }

    let right_reserve = if selected || row_hovered {
        56.0
    } else if device.is_favorite {
        48.0
    } else {
        36.0
    };
    let name_top = if row_h <= 40.0 { 3.0 } else { 5.0 };
    let name_h = if row_h <= 40.0 { 17.0 } else { 20.0 };
    let detail_top = if row_h <= 40.0 { 20.0 } else { 25.0 };
    let detail_h = if row_h <= 40.0 { 15.0 } else { 17.0 };

    let name_rect = Rect::from_min_size(
        rect.min + Vec2::new(10.0, name_top),
        Vec2::new((rect.width() - right_reserve - 10.0).max(30.0), name_h),
    );
    label(
        ui,
        name_rect,
        &device.name,
        if row_h <= 40.0 { 12.8 } else { 13.8 },
        text_c(),
    );

    let mut detail = if device.protocol == "local" {
        "Local shell".to_string()
    } else if let Some(user) = device.username.as_deref().filter(|u| !u.is_empty()) {
        format!("{user}@{}", device.host)
    } else {
        device.host.clone()
    };
    if !device.tags.is_empty() {
        detail.push_str("  #");
        detail.push_str(&device.tags.join(" #"));
    }
    label(
        ui,
        Rect::from_min_size(
            rect.min + Vec2::new(10.0, detail_top),
            Vec2::new((rect.width() - right_reserve - 6.0).max(30.0), detail_h),
        ),
        &detail,
        if row_h <= 40.0 { 11.0 } else { 12.0 },
        muted(),
    );

    // Compact protocol pill on the right when not hovering, or favorite star + Edit on hover.
    if !(selected || row_hovered) {
        let proto_text = match device.protocol.as_str() {
            "ssh" => "SSH",
            "telnet" => "TEL",
            "serial" => "COM",
            "local" => "SH",
            _ => "NET",
        };
        let pcolor = protocol_color(&device.protocol);
        let badge_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 32.0, rect.top() + (row_h - 16.0) * 0.5),
            Vec2::new(28.0, 16.0),
        );
        ui.painter().rect_filled(badge_rect, 3.0, tint(pcolor, 26));
        ui.painter().rect_stroke(
            badge_rect,
            3.0,
            Stroke::new(0.7, tint(pcolor, 90)),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            proto_text,
            FontId::monospace(9.5),
            pcolor,
        );
        if device.is_favorite {
            ui.painter().text(
                Pos2::new(badge_rect.left() - 8.0, rect.center().y),
                Align2::CENTER_CENTER,
                "★",
                FontId::proportional(11.0),
                warn(),
            );
        }
    } else {
        // Favorite star button + compact Edit button.
        let fav_rect = Rect::from_min_size(
            Pos2::new(rect.right() - 56.0, rect.top() + (row_h - 20.0) * 0.5),
            Vec2::new(18.0, 20.0),
        );
        let fav_resp = ui
            .interact(
                fav_rect,
                ui.make_persistent_id(("dev-fav", &device.id)),
                egui::Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().text(
            fav_rect.center(),
            Align2::CENTER_CENTER,
            if device.is_favorite { "★" } else { "☆" },
            FontId::proportional(12.0),
            if device.is_favorite || fav_resp.hovered() {
                warn()
            } else {
                muted()
            },
        );
        if fav_resp
            .on_hover_text(if device.is_favorite {
                "Remove from favorites"
            } else {
                "Pin to favorites"
            })
            .clicked()
        {
            action = Some(Action::ToggleFavorite(index));
        }

        let edit_resp = ui.place(
            Rect::from_min_size(
                Pos2::new(rect.right() - 36.0, rect.top() + (row_h - 20.0) * 0.5),
                Vec2::new(33.0, 20.0),
            ),
            egui::Button::new(
                egui::RichText::new("Edit")
                    .font(FontId::proportional(10.5))
                    .color(muted()),
            )
            .frame(false),
        );
        if edit_resp.clicked() {
            action = Some(Action::Edit(index));
        }
    }

    if response.clicked() && action.is_none() {
        action = Some(Action::Activate(index));
    }
    response.context_menu(|ui| {
        if ui.button("Open in new tab").clicked() {
            action = Some(Action::OpenNew(index));
            ui.close();
        }
        if ui
            .button(if device.is_favorite {
                "Unpin favorite"
            } else {
                "Pin to favorites"
            })
            .clicked()
        {
            action = Some(Action::ToggleFavorite(index));
            ui.close();
        }
        if ui.button("Edit device…").clicked() {
            action = Some(Action::Edit(index));
            ui.close();
        }
        if !folder_choices.is_empty() && ui.button("Move to folder…").clicked() {
            action = Some(Action::PickFolder(index));
            ui.close();
        }
        ui.separator();
        if ui.button("Delete device…").clicked() {
            action = Some(Action::Delete(index));
            ui.close();
        }
    });

    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(0.5, border()));
    action
}

pub fn show_tree(
    ui: &mut egui::Ui,
    devices: &[SavedSession],
    indices: &[usize],
    folders: &[Folder],
    active: Option<&str>,
    live_ids: &HashSet<&str>,
    folder_choices: &[FolderChoice],
) -> Option<Action> {
    let mut action = None;
    let mut child_folders: HashMap<Option<String>, Vec<&Folder>> = HashMap::new();
    for folder in folders {
        child_folders
            .entry(folder.parent_id.clone())
            .or_default()
            .push(folder);
    }
    let mut child_devices: HashMap<Option<String>, Vec<usize>> = HashMap::new();
    for &index in indices {
        child_devices
            .entry(devices[index].folder_id.clone())
            .or_default()
            .push(index);
    }
    let root_folders = child_folders.get(&None).cloned().unwrap_or_default();
    let root_devices = child_devices.get(&None).cloned().unwrap_or_default();
    egui::ScrollArea::vertical()
        .id_salt("device-tree")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for folder in root_folders {
                if let Some(next) = folder_node(
                    ui,
                    folder,
                    0,
                    devices,
                    &child_folders,
                    &child_devices,
                    active,
                    live_ids,
                    folder_choices,
                ) {
                    action = Some(next);
                }
            }
            for index in root_devices {
                let device = &devices[index];
                let id = device.id.as_str();
                if let Some(next) = row(
                    ui,
                    index,
                    device,
                    active == Some(id),
                    live_ids.contains(id),
                    folder_choices,
                ) {
                    action = Some(next);
                }
            }
        });
    action
}

#[allow(clippy::too_many_arguments)]
fn folder_node(
    ui: &mut egui::Ui,
    folder: &Folder,
    depth: usize,
    devices: &[SavedSession],
    child_folders: &HashMap<Option<String>, Vec<&Folder>>,
    child_devices: &HashMap<Option<String>, Vec<usize>>,
    active: Option<&str>,
    live_ids: &HashSet<&str>,
    folder_choices: &[FolderChoice],
) -> Option<Action> {
    let mut action = None;
    let folders = child_folders
        .get(&Some(folder.id.clone()))
        .cloned()
        .unwrap_or_default();
    let device_indices = child_devices
        .get(&Some(folder.id.clone()))
        .cloned()
        .unwrap_or_default();
    let count = folder_count(&folder.id, child_folders, child_devices);
    let title = format!("{}  ({count})", folder.name);
    let response = egui::CollapsingHeader::new(
        egui::RichText::new(title)
            .size(12.5)
            .strong()
            .color(text_c()),
    )
    .id_salt(("device-folder", folder.id.clone()))
    .default_open(depth < 2)
    .show(ui, |ui| {
        for child in folders {
            if let Some(next) = folder_node(
                ui,
                child,
                depth + 1,
                devices,
                child_folders,
                child_devices,
                active,
                live_ids,
                folder_choices,
            ) {
                action = Some(next);
            }
        }
        for index in device_indices {
            let device = &devices[index];
            let id = device.id.as_str();
            if let Some(next) = row(
                ui,
                index,
                device,
                active == Some(id),
                live_ids.contains(id),
                folder_choices,
            ) {
                action = Some(next);
            }
        }
    });
    response.header_response.context_menu(|ui| {
        if count > 0 {
            if ui
                .button(format!("Connect all ({count} devices)"))
                .clicked()
            {
                action = Some(Action::ConnectFolder(folder.id.clone()));
                ui.close();
            }
            if count >= 2
                && ui
                    .button(format!("Connect all in Grid ({count})"))
                    .clicked()
            {
                action = Some(Action::ConnectFolderGrid(folder.id.clone()));
                ui.close();
            }
            if ui
                .button(format!("Parallel Batch Audit ({count})…"))
                .clicked()
            {
                action = Some(Action::AuditFolder(folder.id.clone()));
                ui.close();
            }
            ui.separator();
        }
        if ui.button("New subfolder").clicked() {
            action = Some(Action::NewSubfolder(folder.id.clone()));
            ui.close();
        }
        if ui.button("Rename folder").clicked() {
            action = Some(Action::RenameFolder(folder.id.clone()));
            ui.close();
        }
        ui.separator();
        if ui.button("Delete folder").clicked() {
            action = Some(Action::DeleteFolder(folder.id.clone()));
            ui.close();
        }
    });
    action
}

fn folder_count(
    id: &str,
    child_folders: &HashMap<Option<String>, Vec<&Folder>>,
    child_devices: &HashMap<Option<String>, Vec<usize>>,
) -> usize {
    let mut total = child_devices
        .get(&Some(id.to_string()))
        .map(Vec::len)
        .unwrap_or(0);
    if let Some(folders) = child_folders.get(&Some(id.to_string())) {
        for folder in folders {
            total += folder_count(&folder.id, child_folders, child_devices);
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> SavedSession {
        SavedSession {
            id: "blip".into(),
            folder_id: None,
            name: "BLIP-TIKET".into(),
            host: "43.252.159.8".into(),
            port: 22,
            protocol: "ssh".into(),
            username: Some("blip".into()),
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
        }
    }

    fn frame(
        ctx: &egui::Context,
        devices: &[SavedSession],
        events: Vec<egui::Event>,
    ) -> Option<Action> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 200.0))),
            events,
            ..Default::default()
        };
        let mut action = None;
        let _ = ctx.run_ui(input, |ui| {
            action = show(ui, devices, &[0], None, &[]);
        });
        action
    }

    #[test]
    fn edit_button_stays_clickable_while_hovered() {
        let ctx = egui::Context::default();
        let devices = [device()];
        let pos = Pos2::new(300.0, metrics().device_row_h / 2.0);
        // Settle the pointer over the right-hand action area.
        frame(&ctx, &devices, vec![egui::Event::PointerMoved(pos)]);
        for _ in 0..4 {
            assert!(frame(&ctx, &devices, vec![]).is_none());
        }
        let mut clicked = None;
        for pressed in [true, false] {
            let events = vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }];
            if let Some(action) = frame(&ctx, &devices, events) {
                clicked = Some(action);
            }
        }
        assert!(
            matches!(clicked, Some(Action::Edit(0))),
            "expected Edit on the hovered row action area"
        );
    }
}
