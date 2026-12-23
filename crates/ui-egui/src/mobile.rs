//! The phone is another view of the same selection, not a second mail client.
use egui::{Align, Layout, Rect, Sense, Ui, vec2};
use serde_json::json;

use crate::{MailApp, icons, theme::Tokens, widgets::mi};

pub const TARGET: f32 = 48.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    List,
    Folders,
    Reading,
}

pub fn narrow(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < 600.0
}

fn button(ui: &mut Ui, icon: &str, label: &str, enabled: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(TARGET, TARGET), if enabled { Sense::click() } else { Sense::hover() });
    if enabled && response.hovered() {
        ui.painter().rect_filled(rect.shrink(2.0), 6.0, t.hover);
    }
    let color = if enabled { t.icon } else { t.text_disabled };
    icons::paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(22.0, 22.0)), icon, color, if enabled { t.accent } else { color });
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response.on_hover_text(label)
}

fn action(ui: &mut Ui, app: &mut MailApp, icon: &str, label: &str, id: &str) {
    if button(ui, icon, tl!(label), app.enabled(id)).clicked() {
        let _ = app.run(id, json!({}));
    }
}

fn toolbar(app: &mut MailApp, ui: &mut Ui) {
    ui.spacing_mut().item_spacing.x = 0.0;
    let writing = app.session.compose.is_some();
    let folders = app.phone == Page::Folders && !writing;
    if app.phone == Page::List && !writing {
        action(ui, app, "folder", "Folders", "ui.showFolders");
    } else {
        action(ui, app, "back", "Back", "ui.mailBack");
    }
    if folders {
        ui.heading(tl!("Folders"));
        return;
    }
    if writing {
        action(ui, app, "send", "Send", "compose.send");
        action(ui, app, "saveDraft", "Save draft", "compose.saveDraft");
        if ui.button(tl!("Bcc")).clicked() {
            app.compose_bcc = true;
        }
        return;
    }
    let reading = app.phone == Page::Reading;
    if reading {
        action(ui, app, "reply", "Reply", "mail.reply");
        action(ui, app, "delete", "Delete", "mail.delete");
        let move_to = button(ui, "move", tl!("Move"), app.enabled("mail.move"));
        egui::Popup::menu(&move_to).show(|ui| {
            crate::ribbon::folder_menu(ui, app, |app, folder| {
                let _ = app.run("mail.move", json!({"folder":folder}));
            });
        });
    } else {
        let title = app.session.mailbox.folder(app.session.view.folder).map_or("", |f| f.name.as_str());
        let width = (ui.available_width() - 3.0 * TARGET).max(0.0);
        ui.add_sized([width, TARGET], egui::Label::new(egui::RichText::new(title).heading()).truncate());
        action(ui, app, "newMail", "New message", "mail.new");
    }
    action(ui, app, "sync", "Send/Receive", "ui.sync");
    let more = button(ui, "more", tl!("More"), true);
    egui::Popup::menu(&more).show(|ui| {
        ui.spacing_mut().interact_size.y = TARGET;
        if reading {
            mi(ui, app, "Reply All", "mail.replyAll", json!({}));
            mi(ui, app, "Forward", "mail.forward", json!({}));
            mi(ui, app, "Archive", "mail.archive", json!({}));
        }
        mi(ui, app, "Add Account", "ui.dialog", json!({"name":"account"}));
        mi(ui, app, "Options", "ui.backstage", json!({"page":"options","value":true}));
        mi(ui, app, "Commands", "ui.dialog", json!({"name":"commands"}));
    });
}

pub fn show(app: &mut MailApp, ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    if app.phone == Page::Reading && app.session.sel.focus().is_none() {
        app.phone = Page::List;
    }
    ui.spacing_mut().interact_size = vec2(TARGET, TARGET);
    ui.spacing_mut().item_spacing.y = 0.0;
    egui::Panel::top("phone_actions").frame(egui::Frame::NONE.fill(t.ribbon)).show(ui, |ui| {
        ui.allocate_ui_with_layout(vec2(ui.available_width(), TARGET), Layout::left_to_right(Align::Center), |ui| toolbar(app, ui));
        if app.session.compose.is_none() && app.phone == Page::List {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), TARGET), Sense::hover());
            crate::chrome::search_box(app, ui, rect);
        }
        if let Some((message, at)) = &app.status_msg
            && crate::now_ms() - at < 6000.0
        {
            ui.add(egui::Label::new(message).truncate());
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
    });
    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.surface)).show(ui, |ui| {
        if app.session.compose.is_some() {
            crate::compose::show(app, ui);
        } else {
            match app.phone {
                Page::Folders => crate::nav::folders(app, ui),
                Page::Reading => crate::reading::show(app, ui),
                Page::List => crate::mail_view::list(app, ui),
            }
        }
    });
}
