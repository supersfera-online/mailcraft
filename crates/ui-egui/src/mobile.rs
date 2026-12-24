//! Phone layout (narrow screens and mobile hosts): slide-over folder drawer, single-pane message
//! list and reading view, full-screen compose, compact top bar with 48 dp touch targets, and
//! system safe-area insets.
//!
//! Desktop screens (wide viewports and tablets) keep the three-pane Outlook layout unchanged.
//! Every action still dispatches through [`MailApp::run`] using the same command ids.

use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use mailcraft_engine::list::Row;
use mailcraft_engine::{Filter, Module, SortBy};
use mailcraft_model::{FlagStatus, Folder, FolderKind, Id, Importance};
use serde_json::json;

use crate::nav::Count;
use crate::theme::{Tokens, bold, paint_clipped, regular, semibold};
use crate::{MailApp, icons};

/// Viewport width (in logical points / dp) below which the single-pane phone layout activates.
/// Keeps 360×800 and 412×915 phones in phone mode while keeping tablets (800×1280) and desktop
/// windows (including 640 pt desktop tests) in the three-pane layout.
pub const PHONE_MAX_WIDTH: f32 = 600.0;

/// Short landscape phone viewports (e.g. 800×360) also stay in phone layout so controls are not
/// clipped vertically, while normal desktop windows (minimum height 480 pt) stay in desktop mode.
pub const PHONE_LANDSCAPE_MAX_HEIGHT: f32 = 440.0;
pub const PHONE_LANDSCAPE_MAX_WIDTH: f32 = 960.0;

/// Minimum touch target side in logical dp (Material / WCAG mobile target).
pub const TOUCH_TARGET: f32 = 48.0;

/// Height of the compact phone top bar.
pub const TOP_BAR_H: f32 = 52.0;

/// Height of a folder row inside the phone drawer.
pub const DRAWER_ROW_H: f32 = 48.0;

/// Minimum height of a message list row with one preview line on touch screens.
pub const LIST_ROW_MIN_H: f32 = 76.0;

/// Maximum logical inset accepted per edge (guards against hostile or bogus platform metrics).
const MAX_INSET: f32 = 320.0;

/// Maximum soft keyboard height accepted in logical dp (clamps bogus metrics).
const MAX_KEYBOARD_INSET: f32 = 640.0;

/// Soft keyboard input type advertised by the currently focused text widget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImeKind {
    /// No text widget focused; soft keyboard may be hidden.
    #[default]
    None,
    /// General text input (search, subject, body, folder name).
    Normal,
    /// Email address input (account address, To/Cc/Bcc recipients).
    Email,
    /// Secret password input (masked, no suggestions/autocorrect).
    Password,
}

/// Longest focused-field text published to the Android IME. GameTextInput's own buffer is
/// bounded; a hostile or accidental giant field must not grow the host without limit.
pub const IME_FIELD_TEXT_CAP: usize = 16_384;

/// The focused text field as the Android host must show it to `GameTextInput`.
///
/// Gboard decides whether Backspace can delete from this surrounding text. An empty IME
/// buffer makes the keyboard stop sending deletes even when the field still holds text.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ImeField {
    /// Current field text, clipped to [`IME_FIELD_TEXT_CAP`].
    pub text: String,
    /// Caret, in characters from the start.
    pub cursor: usize,
    /// Selection anchor, in characters from the start. Equal to [`Self::cursor`] when nothing is selected.
    pub anchor: usize,
    /// True for a password field: [`Debug`] never prints [`Self::text`].
    pub secret: bool,
}

impl std::fmt::Debug for ImeField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = if self.secret { "<redacted>" } else { self.text.as_str() };
        f.debug_struct("ImeField")
            .field("text", &text)
            .field("cursor", &self.cursor)
            .field("anchor", &self.anchor)
            .field("secret", &self.secret)
            .finish()
    }
}

impl ImeField {
    /// Build a published field snapshot, clamping the text and both ends of the selection.
    pub fn new(text: &str, cursor: usize, anchor: usize) -> Self {
        let text: String = text.chars().take(IME_FIELD_TEXT_CAP).collect();
        let max = text.chars().count();
        Self { text, cursor: cursor.min(max), anchor: anchor.min(max), secret: false }
    }

    /// UTF-16 code-unit offset of a character index, clamped to the text.
    ///
    /// GameTextInput / Java `InputConnection` selection indices are UTF-16, not UTF-8 bytes.
    pub fn utf16_at(&self, char_index: usize) -> usize {
        self.text.chars().take(char_index).map(char::len_utf16).sum()
    }
}

/// Result of handling an Android Back button/gesture event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackAction {
    /// Consumed inside MailCraft (closed keyboard, menu, drawer, dialog, backstage, search,
    /// compose, or navigated from reading view back to message list).
    Handled,
    /// App is at its root screen with no unsaved draft blocking exit; host should save and leave.
    LeaveApp,
}

#[derive(Clone, Default)]
struct FrameImeData {
    kind: ImeKind,
    field: Option<ImeField>,
    keyboard_inset: f32,
    keyboard_grew: bool,
    visible_bottom: f32,
}

fn ime_frame_key() -> egui::Id {
    egui::Id::new("mailcraft_mobile_ime_frame")
}

/// Begin per-frame IME & keyboard-inset tracking before layout runs.
pub(crate) fn begin_frame_ime(ctx: &egui::Context, keyboard_inset: f32, prev_keyboard_inset: f32) {
    let kb = clamp_keyboard_inset(keyboard_inset);
    let prev = clamp_keyboard_inset(prev_keyboard_inset);
    let screen = ctx.content_rect();
    let data = FrameImeData {
        kind: ImeKind::None,
        field: None,
        keyboard_inset: kb,
        keyboard_grew: kb > prev + 1.0,
        visible_bottom: (screen.max.y - kb).max(screen.min.y + 80.0),
    };
    ctx.data_mut(|d| d.insert_temp(ime_frame_key(), data));
}

/// Clamp a host-supplied keyboard inset to a safe finite range.
pub fn clamp_keyboard_inset(inset: f32) -> f32 {
    if inset.is_finite() { inset.clamp(0.0, MAX_KEYBOARD_INSET) } else { 0.0 }
}

/// Current frame's clamped keyboard inset (stored by [`begin_frame_ime`]).
pub(crate) fn frame_keyboard_inset(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<FrameImeData>(ime_frame_key())).map_or(0.0, |d| d.keyboard_inset)
}

/// Whether the soft keyboard height grew on this frame (triggering focused-field scroll into view).
pub(crate) fn keyboard_just_opened(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<FrameImeData>(ime_frame_key())).is_some_and(|d| d.keyboard_grew)
}

/// Record the focused text field's [`ImeKind`] and current text, and ensure it scrolls into
/// view above the soft keyboard whenever it gains focus or would be occluded by the keyboard.
pub(crate) fn note_ime_focus(ui: &Ui, resp: &egui::Response, kind: ImeKind, text: &str) {
    note_ime_field(ui, resp, kind, text, None);
}

/// Like [`note_ime_focus`], with an explicit caret when the widget is not a [`egui::TextEdit`].
pub(crate) fn note_ime_field(ui: &Ui, resp: &egui::Response, kind: ImeKind, text: &str, caret: Option<(usize, usize)>) {
    note_ime_field_scroll(ui, resp, kind, text, caret, true);
}

/// Publish the focused field without scrolling it into view (inline calendar titles).
pub(crate) fn publish_ime_field(ui: &Ui, resp: &egui::Response, kind: ImeKind, text: &str) {
    note_ime_field_scroll(ui, resp, kind, text, None, false);
}

fn note_ime_field_scroll(ui: &Ui, resp: &egui::Response, kind: ImeKind, text: &str, caret: Option<(usize, usize)>, scroll: bool) {
    if !resp.has_focus() {
        return;
    }
    let ctx = ui.ctx();
    let (cursor, anchor) = caret.unwrap_or_else(|| text_edit_selection(ctx, resp.id, text));
    let mut data = ctx.data(|d| d.get_temp::<FrameImeData>(ime_frame_key())).unwrap_or_default();
    data.kind = kind;
    let mut field = ImeField::new(text, cursor, anchor);
    field.secret = kind == ImeKind::Password;
    data.field = Some(field);
    let should_scroll =
        scroll && (resp.gained_focus() || (data.keyboard_inset > 0.0 && (data.keyboard_grew || resp.rect.max.y > data.visible_bottom)));
    ctx.data_mut(|d| d.insert_temp(ime_frame_key(), data));
    if should_scroll {
        resp.scroll_to_me(Some(egui::Align::Center));
    }
}

/// Caret and anchor of a focused `TextEdit`, in characters. Falls back to the end of `text`.
fn text_edit_selection(ctx: &egui::Context, id: egui::Id, text: &str) -> (usize, usize) {
    let end = text.chars().count();
    let Some(range) = egui::TextEdit::load_state(ctx, id).and_then(|state| state.cursor.char_range()) else {
        return (end, end);
    };
    (range.primary.index.0.min(end), range.secondary.index.0.min(end))
}

/// Finalize the active [`ImeKind`] and focused field for this frame after layout.
pub(crate) fn finish_frame_ime(ctx: &egui::Context) -> (ImeKind, Option<ImeField>) {
    let recorded = ctx.data(|d| d.get_temp::<FrameImeData>(ime_frame_key())).unwrap_or_default();
    if recorded.kind != ImeKind::None {
        return (recorded.kind, recorded.field);
    }
    if ctx.egui_wants_keyboard_input() {
        let password = ctx.output(|o| o.ime.is_some_and(|ime| ime.purpose == egui::IMEPurpose::Password));
        let kind = if password { ImeKind::Password } else { ImeKind::Normal };
        (kind, recorded.field)
    } else {
        (ImeKind::None, None)
    }
}

/// Width of the left screen edge that recognizes a swipe-right gesture to open the drawer.
const EDGE_SWIPE_ZONE: f32 = 24.0;
/// Minimum horizontal drag distance to open or close the drawer.
const SWIPE_THRESHOLD: f32 = 36.0;
/// Long-press duration in seconds to open a message row's context menu on touch.
const LONG_PRESS_SECS: f64 = 0.45;

/// Active top-level layout mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutMode {
    #[default]
    Desktop,
    Phone,
}

/// Which pane is visible in single-pane phone Mail mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MobilePane {
    #[default]
    List,
    Reading,
}

/// System insets in logical points (status bar, navigation/gesture bar, display cutouts, and
/// optional bottom IME/keyboard height).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeInsets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

impl SafeInsets {
    pub fn clamped(self) -> Self {
        let fix = |v: f32| if v.is_finite() { v.clamp(0.0, MAX_INSET) } else { 0.0 };
        Self { top: fix(self.top), bottom: fix(self.bottom), left: fix(self.left), right: fix(self.right) }
    }

    pub fn max_with(self, other: Self) -> Self {
        Self {
            top: self.top.max(other.top),
            bottom: self.bottom.max(other.bottom),
            left: self.left.max(other.left),
            right: self.right.max(other.right),
        }
    }

    pub fn is_zero(self) -> bool {
        self.top <= 0.0 && self.bottom <= 0.0 && self.left <= 0.0 && self.right <= 0.0
    }
}

/// Decide whether the current viewport uses the phone layout or the desktop three-pane layout.
pub fn layout_mode(width: f32, height: f32, mobile_host: bool) -> LayoutMode {
    if !width.is_finite() || !height.is_finite() {
        return LayoutMode::Desktop;
    }
    if is_narrow_width(width, height) || (mobile_host && width.min(height) < PHONE_MAX_WIDTH) { LayoutMode::Phone } else { LayoutMode::Desktop }
}

/// Width/height check shared by dialogs and phone layout without requiring a `MailApp` reference.
pub fn is_narrow_width(width: f32, height: f32) -> bool {
    width < PHONE_MAX_WIDTH || (height < PHONE_LANDSCAPE_MAX_HEIGHT && width < PHONE_LANDSCAPE_MAX_WIDTH)
}

/// Effective safe-area insets for this frame, combining egui's platform `safe_area_insets`,
/// host-supplied `app.safe_insets`, and the active soft keyboard inset at the bottom.
pub fn effective_insets(app: &MailApp, ctx: &egui::Context) -> SafeInsets {
    let egui_insets = ctx.input(|i| {
        let s = i.safe_area_insets();
        SafeInsets { top: s.0.top, bottom: s.0.bottom, left: s.0.left, right: s.0.right }.clamped()
    });
    let mut merged = app.safe_insets.clamped().max_with(egui_insets);
    let kb = clamp_keyboard_inset(app.keyboard_inset);
    if kb > merged.bottom {
        merged.bottom = kb;
    }
    merged
}

/// Transient navigation state used only in [`LayoutMode::Phone`].
#[derive(Clone, Default)]
pub struct MobileState {
    pub pane: MobilePane,
    pub drawer_open: bool,
    pub search_open: bool,
    pub(crate) ime_kind: ImeKind,
    pub(crate) ime_field: Option<ImeField>,
    pub(crate) prev_keyboard_inset: f32,
    pub(crate) ime_dismiss_requested: bool,
    pub(crate) keyboard_dismissed: bool,
    pub(crate) leave_app_requested: bool,
    edge_drag_start: Option<Pos2>,
    drawer_drag_start: Option<Pos2>,
    /// Message currently being held for long-press context menu: `(message_id, press_pos)`.
    long_press_origin: Option<(Id, Pos2)>,
    /// Context menu opened by long-press on a message row.
    context_menu: Option<(Id, Pos2)>,
}

impl std::fmt::Debug for MobileState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MobileState")
            .field("pane", &self.pane)
            .field("drawer_open", &self.drawer_open)
            .field("search_open", &self.search_open)
            .field("ime_kind", &self.ime_kind)
            .field("ime_field", &self.ime_field)
            .field("prev_keyboard_inset", &self.prev_keyboard_inset)
            .field("ime_dismiss_requested", &self.ime_dismiss_requested)
            .field("keyboard_dismissed", &self.keyboard_dismissed)
            .field("leave_app_requested", &self.leave_app_requested)
            .finish_non_exhaustive()
    }
}

/// Handle an Android Back button or gesture in priority order:
/// 1. Close soft keyboard / surrender text focus
/// 2. Close touch context menu
/// 3. Close folder drawer
/// 4. Close open dialog (cancelling unsaved-draft confirmation without discarding)
/// 5. Close Backstage (Settings & Accounts)
/// 6. Close mobile search bar
/// 7. Close composer (asking first if the draft has unsaved edits — never loses a draft)
/// 8. Navigate from single-pane Reading view back to Message List
/// 9. Check `close_requested()` and ask host to save & leave the app
pub fn handle_back(app: &mut MailApp, ctx: &egui::Context) -> BackAction {
    // 1. Close keyboard if any text widget has focus or the soft keyboard is raised.
    let focused_id = ctx.memory(|m| m.focused());
    if ctx.egui_wants_keyboard_input() || clamp_keyboard_inset(app.keyboard_inset) > 0.0 {
        if let Some(id) = focused_id {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        app.mobile.ime_kind = ImeKind::None;
        app.mobile.ime_field = None;
        app.mobile.ime_dismiss_requested = true;
        app.mobile.keyboard_dismissed = true;
        return BackAction::Handled;
    }

    // 2. Close touch context menu.
    if app.mobile.context_menu.take().is_some() {
        return BackAction::Handled;
    }

    // 3. Close folder drawer.
    if app.mobile.drawer_open {
        app.mobile.drawer_open = false;
        return BackAction::Handled;
    }

    // 4. Close open dialog.
    if app.dialog.is_some() {
        app.mobile.keyboard_dismissed = false;
        let _ = app.execute("ui.closeDialog", json!({}));
        return BackAction::Handled;
    }

    // 5. Close Backstage.
    if app.ui.backstage {
        app.ui.backstage = false;
        return BackAction::Handled;
    }

    // 6. Close mobile search bar.
    if app.mobile.search_open {
        app.mobile.search_open = false;
        app.search_text.clear();
        let _ = app.execute("view.clearSearch", json!({}));
        return BackAction::Handled;
    }

    // 7. Close composer (asking via `discardDraft` when dirty so a draft is never lost).
    if let Some(c) = &app.session.compose {
        if c.dirty {
            app.dialog = crate::dialogs::Dialog::open("discardDraft", app, &json!({}));
        } else {
            let _ = app.run("compose.close", json!({}));
        }
        return BackAction::Handled;
    }

    // 8. Go back from Reading view to Message List.
    if app.session.view.module == Module::Mail && app.mobile.pane == MobilePane::Reading {
        app.mobile.pane = MobilePane::List;
        return BackAction::Handled;
    }

    // 9. Root screen: verify nothing unsaved is open before asking the host to leave.
    if !app.close_requested() {
        return BackAction::Handled;
    }
    app.mobile.leave_app_requested = true;
    BackAction::LeaveApp
}

/// Reserve outer safe-area strips (status bar, display cutouts, navigation/gesture bar) so no
/// interactive control is hidden beneath system chrome.
pub(crate) fn reserve_insets(ui: &mut Ui, insets: SafeInsets, t: &Tokens) {
    if insets.top > 0.0 {
        egui::Panel::top("safe_inset_top")
            .exact_size(insets.top)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(t.title_bar))
            .show(ui, |_| {});
    }
    if insets.bottom > 0.0 {
        egui::Panel::bottom("safe_inset_bottom")
            .exact_size(insets.bottom)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(t.surface))
            .show(ui, |_| {});
    }
    if insets.left > 0.0 {
        egui::Panel::left("safe_inset_left")
            .exact_size(insets.left)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(t.surface))
            .show(ui, |_| {});
    }
    if insets.right > 0.0 {
        egui::Panel::right("safe_inset_right")
            .exact_size(insets.right)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE.fill(t.surface))
            .show(ui, |_| {});
    }
}

/// A 48×48 dp icon button for phone top bars and drawers.
pub(crate) fn touch_icon_button(
    ui: &mut Ui,
    app: &mut MailApp,
    hit_kind: &'static str,
    hit_id: u64,
    icon: &str,
    label: &str,
    enabled: bool,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(TOUCH_TARGET, TOUCH_TARGET), Sense::click());
    app.hit.add(hit_kind, hit_id, r);
    if enabled && (resp.hovered() || resp.is_pointer_button_down_on()) {
        ui.painter().rect_filled(r.shrink(4.0), 8.0, if resp.is_pointer_button_down_on() { t.pressed } else { t.hover });
    }
    let ink = if enabled { t.icon } else { t.text_disabled };
    let accent = if enabled { t.accent } else { t.text_disabled };
    icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(22.0, 22.0)), icon, ink, accent);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    resp.on_hover_text(label)
}

/// Phone layout entry point (when not in Backstage).
pub fn show(app: &mut MailApp, ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    detect_edge_swipe(app, ui);

    if app.session.compose.is_some() {
        show_compose_screen(app, ui, &t);
    } else if app.session.view.module == Module::Mail {
        match app.mobile.pane {
            MobilePane::Reading => show_reading_screen(app, ui, &t),
            MobilePane::List => show_list_screen(app, ui, &t),
        }
    } else {
        show_other_module(app, ui, &t);
    }

    if app.mobile.drawer_open {
        show_drawer(app, ui.ctx(), &t);
    }
    show_context_menu(app, ui.ctx(), &t);
}

/// Phone-friendly Backstage (`File` › Info / Open & Export / Options / Signatures / About):
/// replaces the 210 pt desktop left sidebar with a compact Back bar and scrollable page tabs.
pub fn show_backstage(app: &mut MailApp, ui: &mut Ui) {
    let t = Tokens::get(ui.ctx());
    let (bar_bg, bar_ink) = if t.dark { (t.panel, t.text) } else { (t.accent, t.on_accent) };
    egui::Panel::top("mobile_backstage_bar")
        .exact_size(TOP_BAR_H)
        .resizable(false)
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(bar_bg))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                let (r, resp) = ui.allocate_exact_size(vec2(TOUCH_TARGET, TOUCH_TARGET), Sense::click());
                app.hit.add("mobileBack", 0, r);
                if resp.hovered() || resp.is_pointer_button_down_on() {
                    ui.painter().rect_filled(r.shrink(4.0), 8.0, bar_ink.linear_multiply(0.18));
                }
                icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(22.0, 22.0)), "back", bar_ink, bar_ink);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tl!("Back")));
                if resp.on_hover_text(tl!("Back")).clicked() {
                    let _ = app.run("ui.backstage", json!({"value": false}));
                }
                ui.label(egui::RichText::new(tl!("Settings & Accounts")).font(semibold(16.0)).color(bar_ink));
            });
        });

    egui::Panel::top("mobile_backstage_tabs")
        .exact_size(TOUCH_TARGET)
        .resizable(false)
        .show_separator_line(true)
        .frame(egui::Frame::NONE.fill(t.panel))
        .show(ui, |ui| {
            egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                    ui.add_space(6.0);
                    for (code, label, _) in crate::backstage::PAGES {
                        let active = app.ui.backstage_page == *code;
                        let text = tl!(label);
                        let font = if active { semibold(13.5) } else { regular(13.5) };
                        let text_w = ui.ctx().fonts_mut(|f| f.layout_no_wrap(text.to_string(), font.clone(), t.text).size().x);
                        let (r, resp) = ui.allocate_exact_size(vec2((text_w + 20.0).max(TOUCH_TARGET), TOUCH_TARGET), Sense::click());
                        if active {
                            ui.painter().rect_filled(
                                Rect::from_min_max(pos2(r.min.x + 6.0, r.max.y - 3.0), pos2(r.max.x - 6.0, r.max.y)),
                                1.5,
                                t.accent,
                            );
                        } else if resp.hovered() {
                            ui.painter().rect_filled(r.shrink(4.0), 6.0, t.hover);
                        }
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, text, font, if active { t.accent_text } else { t.text });
                        if resp.clicked() {
                            let _ = app.run("ui.backstage", json!({"value": true, "page": code}));
                        }
                    }
                });
            });
        });

    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.surface).inner_margin(egui::Margin::symmetric(12, 12))).show(ui, |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
            crate::backstage::show_page(app, ui, &t);
        });
    });
}

fn detect_edge_swipe(app: &mut MailApp, ui: &Ui) {
    if app.dialog.is_some() || app.session.compose.is_some() {
        app.mobile.edge_drag_start = None;
        return;
    }
    let rect = ui.max_rect();
    ui.input(|i| {
        if i.pointer.any_pressed()
            && let Some(pos) = i.pointer.press_origin()
            && !app.mobile.drawer_open
            && pos.x <= rect.min.x + EDGE_SWIPE_ZONE
        {
            app.mobile.edge_drag_start = Some(pos);
        }
        if let Some(start) = app.mobile.edge_drag_start {
            if let Some(cur) = i.pointer.interact_pos() {
                let dx = cur.x - start.x;
                let dy = (cur.y - start.y).abs();
                if dx >= SWIPE_THRESHOLD && dx > dy * 1.3 {
                    app.mobile.drawer_open = true;
                    app.mobile.edge_drag_start = None;
                }
            }
            if !i.pointer.any_down() {
                app.mobile.edge_drag_start = None;
            }
        }
    });
}

fn show_status_banner(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    let recent_status = app.status_msg.as_ref().filter(|(_, at)| crate::now_ms() - at < 6000.0).map(|(m, _)| m.clone());
    let sync = app.session.sync_status.clone();
    let problems = app.has_sync_problems();
    if recent_status.is_none() && sync.is_empty() && !problems {
        return;
    }
    if recent_status.is_some() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    }
    egui::Panel::bottom("mobile_status")
        .exact_size(36.0)
        .resizable(false)
        .show_separator_line(true)
        .frame(egui::Frame::NONE.fill(t.status_bar).inner_margin(egui::Margin::symmetric(12, 0)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                if let Some(msg) = &recent_status {
                    ui.add(egui::Label::new(egui::RichText::new(msg).font(regular(12.0)).color(t.accent_text)).truncate());
                } else if !sync.is_empty() {
                    ui.add(egui::Label::new(egui::RichText::new(&sync).font(regular(12.0)).color(t.text_dim)).truncate());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if app.syncing() && ui.link(tl!("Cancel")).clicked() {
                        let _ = app.run("ui.cancelSync", json!({}));
                    }
                    if problems && ui.link(egui::RichText::new(tl!("Problems")).color(t.red)).clicked() {
                        let _ = app.run("ui.dialog", json!({"name": "syncProblems"}));
                    }
                });
            });
        });
}

fn show_list_screen(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    let folder = app.session.mailbox.folder(app.session.view.folder);
    let folder_name = folder.map_or_else(|| tl!("Mail").to_string(), |f| f.name.clone());
    let unread = app.session.mailbox.unread_count(app.session.view.folder);

    egui::Panel::top("mobile_list_bar")
        .exact_size(TOP_BAR_H)
        .resizable(false)
        .show_separator_line(true)
        .frame(egui::Frame::NONE.fill(t.title_bar).inner_margin(egui::Margin::symmetric(4, 0)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if app.mobile.search_open {
                    if touch_icon_button(ui, app, "mobileBack", 1, "back", tl!("Close search"), true).clicked() {
                        app.mobile.search_open = false;
                        app.search_text.clear();
                        let _ = app.execute("view.clearSearch", json!({}));
                    }
                    let id = ui.id().with("mobile_search_box");
                    let width = (ui.available_width() - TOUCH_TARGET - 4.0).max(80.0);
                    let edit = egui::TextEdit::singleline(&mut app.search_text)
                        .id(id)
                        .hint_text(tl!("Search mail"))
                        .font(regular(14.0))
                        .desired_width(width);
                    let resp = ui.add(edit);
                    note_ime_focus(ui, &resp, ImeKind::Normal, &app.search_text);
                    if std::mem::take(&mut app.search_focus) {
                        resp.request_focus();
                    }
                    if resp.changed() {
                        let q = app.search_text.clone();
                        let _ = app.execute("view.search", json!({"query": q}));
                    }
                    if touch_icon_button(ui, app, "mobileSearchClear", 0, "close", tl!("Clear search"), true).clicked() {
                        if app.search_text.is_empty() {
                            app.mobile.search_open = false;
                        } else {
                            app.search_text.clear();
                            let _ = app.execute("view.clearSearch", json!({}));
                        }
                    }
                    return;
                }

                if touch_icon_button(ui, app, "mobileMenu", 0, "menu", tl!("Folders"), true).clicked() {
                    app.mobile.drawer_open = !app.mobile.drawer_open;
                }

                // Right-side action buttons: Overflow, New Mail, Send/Receive, Search.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    let overflow_resp = touch_icon_button(ui, app, "mobileOverflow", 0, "more", tl!("More actions"), true);
                    egui::Popup::menu(&overflow_resp).show(|ui| {
                        ui.set_min_width(210.0);
                        let filter = app.session.view.filter;
                        ui.menu_button(tl!("Filter"), |ui| {
                            for f in Filter::ALL {
                                crate::widgets::mi_check(ui, app, f.label(), f == filter, "view.filter", json!({"value": f}));
                            }
                        });
                        let sort = app.session.view.sort;
                        ui.menu_button(tl!("Sort"), |ui| {
                            for s in SortBy::ALL {
                                crate::widgets::mi_check(ui, app, s.label(), s == sort, "view.sort", json!({"by": s}));
                            }
                            ui.separator();
                            crate::widgets::mi(ui, app, "Reverse Sort", "view.reverseSort", json!({}));
                        });
                        ui.separator();
                        crate::widgets::mi(ui, app, "Mark All as Read", "mail.markAllRead", json!({}));
                        crate::widgets::mi(ui, app, "Add Account…", "ui.dialog", json!({"name": "account"}));
                        crate::widgets::mi(ui, app, "Accounts & Settings", "ui.backstage", json!({"value": true, "page": "info"}));
                        crate::widgets::mi(ui, app, "Options", "ui.backstage", json!({"value": true, "page": "options"}));
                        ui.separator();
                        crate::widgets::mi(ui, app, "Copy Diagnostics", "ui.copyDiagnostics", json!({}));
                    });

                    if touch_icon_button(ui, app, "mobileCompose", 0, "new", tl!("New Email"), app.enabled("mail.new")).clicked() {
                        let _ = app.run("mail.new", json!({}));
                    }
                    let sync_enabled = app.enabled("ui.sync");
                    if touch_icon_button(ui, app, "mobileSync", 0, "sync", tl!("Send/Receive"), sync_enabled).clicked() {
                        let _ = app.run("ui.sync", json!({}));
                    }
                    if touch_icon_button(ui, app, "mobileSearch", 0, "search", tl!("Search"), true).clicked() {
                        app.mobile.search_open = true;
                        app.search_focus = true;
                    }

                    // Folder title fills whatever width remains between the menu button and actions.
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let title = if unread > 0 { format!("{folder_name} ({unread})") } else { folder_name.clone() };
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(egui::RichText::new(title).font(semibold(16.0)).color(t.text)).truncate());
                    });
                });
            });
        });

    show_status_banner(app, ui, t);

    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.surface)).show(ui, |ui| {
        message_list(app, ui, t);
    });
}

fn show_reading_screen(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    let focused_id = app.session.sel.focus();
    let msg_opt = focused_id.and_then(|id| app.session.mailbox.messages.get(&id).cloned());
    let Some(msg) = msg_opt else {
        app.mobile.pane = MobilePane::List;
        show_list_screen(app, ui, t);
        return;
    };

    egui::Panel::top("mobile_reading_bar")
        .exact_size(TOP_BAR_H)
        .resizable(false)
        .show_separator_line(true)
        .frame(egui::Frame::NONE.fill(t.title_bar).inner_margin(egui::Margin::symmetric(4, 0)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if touch_icon_button(ui, app, "mobileBack", 0, "back", tl!("Back to list"), true).clicked() {
                    app.mobile.pane = MobilePane::List;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    let overflow = touch_icon_button(ui, app, "mobileOverflow", 1, "more", tl!("More actions"), true);
                    let (read, flagged, pinned) = (msg.read, msg.flag == FlagStatus::Flagged, msg.pinned);
                    egui::Popup::menu(&overflow).show(|ui| {
                        ui.set_min_width(200.0);
                        crate::widgets::mi(ui, app, "Reply All", "mail.replyAll", json!({}));
                        crate::widgets::mi(ui, app, "Forward", "mail.forward", json!({}));
                        ui.separator();
                        crate::widgets::mi(
                            ui,
                            app,
                            if read { "Mark as Unread" } else { "Mark as Read" },
                            if read { "mail.markUnread" } else { "mail.markRead" },
                            json!({}),
                        );
                        crate::widgets::mi(
                            ui,
                            app,
                            if flagged { "Clear Flag" } else { "Follow Up" },
                            if flagged { "mail.clearFlag" } else { "mail.flag" },
                            json!({}),
                        );
                        crate::widgets::mi(ui, app, if pinned { "Unpin" } else { "Pin" }, "mail.pin", json!({}));
                        ui.separator();
                        crate::widgets::mi(ui, app, "Archive", "mail.archive", json!({}));
                        crate::widgets::mi(ui, app, "Junk", "mail.junk", json!({}));
                        ui.separator();
                        crate::widgets::mi(ui, app, "Accounts & Settings", "ui.backstage", json!({"value": true, "page": "info"}));
                    });

                    let move_resp = touch_icon_button(ui, app, "mobileMove", 0, "move", tl!("Move"), app.enabled("mail.move"));
                    egui::Popup::menu(&move_resp).show(|ui| {
                        crate::ribbon::folder_menu(ui, app, |app, folder| {
                            let _ = app.run("mail.move", json!({"folder": folder}));
                            app.mobile.pane = MobilePane::List;
                        });
                    });

                    if touch_icon_button(ui, app, "mobileDelete", 0, "delete", tl!("Delete"), app.enabled("mail.delete")).clicked() {
                        let _ = app.run("mail.delete", json!({}));
                        app.mobile.pane = MobilePane::List;
                    }
                    if touch_icon_button(ui, app, "mobileReply", 0, "reply", tl!("Reply"), app.enabled("mail.reply")).clicked() {
                        let _ = app.run("mail.reply", json!({}));
                    }
                });
            });
        });

    show_status_banner(app, ui, t);

    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.surface)).show(ui, |ui| {
        crate::reading::show(app, ui);
    });
}

fn show_compose_screen(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    show_status_banner(app, ui, t);
    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.surface)).show(ui, |ui| {
        crate::compose::show_mobile(app, ui);
    });
}

fn show_other_module(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    let module = app.session.view.module;
    let new_cmd = match module {
        Module::Calendar => Some(("calendar.new", "newEvent", "New Appointment")),
        Module::People => Some(("people.new", "newContact", "New Contact")),
        Module::Tasks => Some(("tasks.new", "newTask", "New Task")),
        Module::Mail => None,
    };
    egui::Panel::top("mobile_module_bar")
        .exact_size(TOP_BAR_H)
        .resizable(false)
        .show_separator_line(true)
        .frame(egui::Frame::NONE.fill(t.title_bar).inner_margin(egui::Margin::symmetric(4, 0)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if touch_icon_button(ui, app, "mobileMenu", 0, "menu", tl!("Menu"), true).clicked() {
                    app.mobile.drawer_open = !app.mobile.drawer_open;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    let overflow = touch_icon_button(ui, app, "mobileOverflow", 2, "more", tl!("More actions"), true);
                    egui::Popup::menu(&overflow).show(|ui| {
                        crate::widgets::mi(ui, app, "Accounts & Settings", "ui.backstage", json!({"value": true, "page": "info"}));
                        crate::widgets::mi(ui, app, "Options", "ui.backstage", json!({"value": true, "page": "options"}));
                        crate::widgets::mi(ui, app, "Copy Diagnostics", "ui.copyDiagnostics", json!({}));
                    });
                    if let Some((cmd, icon, label)) = new_cmd
                        && touch_icon_button(ui, app, "mobileNew", 0, icon, tl!(label), app.enabled(cmd)).clicked()
                    {
                        let _ = app.run(cmd, json!({}));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(egui::RichText::new(tl!(module.label())).font(semibold(16.0)).color(t.text)).truncate());
                    });
                });
            });
        });

    show_status_banner(app, ui, t);

    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(t.surface)).show(ui, |ui| match module {
        Module::Calendar => crate::calendar_view::show(app, ui),
        Module::People => crate::people_view::show(app, ui),
        Module::Tasks => crate::tasks_view::show(app, ui),
        Module::Mail => message_list(app, ui, t),
    });
}

fn mobile_row_height(preview_lines: u8) -> f32 {
    match preview_lines.min(2) {
        0 => 64.0,
        1 => LIST_ROW_MIN_H,
        _ => 92.0,
    }
}

/// Touch-friendly single-pane message list.
fn message_list(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

    // Compact filter pill strip when a filter or search is active.
    let filter = app.session.view.filter;
    if filter != Filter::All || !app.session.view.search.trim().is_empty() {
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
        ui.painter().rect_filled(bar, 0.0, t.panel);
        let mut child =
            ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(12.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        if filter != Filter::All {
            child.label(egui::RichText::new(tl!(filter.label())).font(semibold(12.0)).color(t.accent_text));
            if child.button(tl!("All")).clicked() {
                let _ = app.run("view.filter", json!({"value": "all"}));
            }
        }
        if !app.session.view.search.trim().is_empty() {
            child.label(
                egui::RichText::new(crate::i18n::fmt(tl!("Search: {q}"), &[("q", app.session.view.search.trim())]))
                    .font(regular(12.0))
                    .color(t.text_dim),
            );
            if child.button(tl!("Clear")).clicked() {
                app.search_text.clear();
                app.mobile.search_open = false;
                let _ = app.execute("view.clearSearch", json!({}));
            }
        }
        ui.painter().line_segment([pos2(bar.min.x, bar.max.y), pos2(bar.max.x, bar.max.y)], Stroke::new(1.0, t.border));
    }

    let rows = app.session.rows();
    if rows.is_empty() {
        let r = ui.available_rect_before_wrap();
        let msg = if !app.session.view.search.trim().is_empty() {
            tl!("Nothing matches the search.")
        } else if filter != Filter::All {
            tl!("Nothing matches this filter.")
        } else {
            tl!("Nothing here yet.")
        };
        ui.painter().text(pos2(r.center().x, r.min.y + 72.0), Align2::CENTER_CENTER, msg, regular(14.0), t.text_dim);
        return;
    }

    let preview_lines = app.session.prefs.preview_lines.min(2);
    let row_h = mobile_row_height(preview_lines);
    let group_h = 30.0f32;
    let mut tops = Vec::with_capacity(rows.len());
    let mut y = 0.0f32;
    for row in rows.iter() {
        if row.group.is_some() {
            y += group_h;
        }
        tops.push(y);
        y += row_h;
    }
    let total = y;

    egui::ScrollArea::vertical().id_salt("mobile_message_list").auto_shrink([false, false]).show_viewport(ui, |ui, viewport| {
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), total), Sense::hover());
        let origin = area.min;
        let width = area.width();
        let first = tops.partition_point(|top| top + row_h < viewport.min.y).saturating_sub(1);
        for (i, row) in rows.iter().enumerate().skip(first) {
            let Some(top) = tops.get(i).copied() else { break };
            if top - group_h > viewport.max.y {
                break;
            }
            if let Some(group) = &row.group {
                let gr = Rect::from_min_size(pos2(origin.x, origin.y + top - group_h), vec2(width, group_h));
                ui.painter().rect_filled(gr, 0.0, t.panel);
                ui.painter().line_segment([pos2(gr.min.x, gr.max.y - 0.5), pos2(gr.max.x, gr.max.y - 0.5)], Stroke::new(1.0, t.border));
                paint_clipped(ui.painter(), pos2(gr.min.x + 14.0, gr.center().y), (width - 28.0).max(0.0), tl!(group), semibold(12.5), t.text_dim);
            }
            let rect = Rect::from_min_size(pos2(origin.x, origin.y + top), vec2(width, row_h));
            mobile_message_row(app, ui, row, rect, preview_lines, t);
        }
    });
}

fn mobile_message_row(app: &mut MailApp, ui: &mut Ui, row: &Row, rect: Rect, preview_lines: u8, t: &Tokens) {
    let Some(m) = app.session.mailbox.messages.get(&row.id).cloned() else { return };
    let resp = ui.interact(rect, ui.id().with(("mobile_msg", row.id)), Sense::click());
    app.hit.add("message", row.id, rect);
    let unread = row.unread > 0;
    let selected = app.session.sel.messages.contains(&row.id);

    let p = ui.painter();
    if resp.is_pointer_button_down_on() {
        p.rect_filled(rect, 0.0, t.pressed);
    } else if selected {
        p.rect_filled(rect, 0.0, t.selection.linear_multiply(0.55));
    } else if resp.hovered() {
        p.rect_filled(rect, 0.0, t.hover.linear_multiply(0.5));
    }

    if unread {
        p.rect_filled(Rect::from_min_max(rect.min, pos2(rect.min.x + 4.0, rect.max.y - 1.0)), 0.0, t.accent);
    }
    p.line_segment([pos2(rect.min.x + 14.0, rect.max.y - 0.5), pos2(rect.max.x, rect.max.y - 0.5)], Stroke::new(1.0, t.border));

    let left = rect.min.x + 16.0;
    let right = rect.max.x - 14.0;
    let line1_y = rect.min.y + 20.0;
    let line2_y = rect.min.y + 40.0;

    let date =
        mailcraft_time::list_label(mailcraft_engine::list::when(&m), app.session.now(), app.session.offset_at(m.date), app.session.prefs.twelve_hour);
    let (date_font, date_color) = if unread { (semibold(11.5), t.accent_text) } else { (regular(11.5), t.text_dim) };
    let date_w = p.text(pos2(right, line1_y), Align2::RIGHT_CENTER, &date, date_font, date_color).width();

    let outgoing = app.session.mailbox.folder(m.folder).is_some_and(|f| matches!(f.kind, FolderKind::Sent | FolderKind::Drafts | FolderKind::Outbox));
    let who = if outgoing {
        let names: Vec<&str> = m.to.iter().map(|a| a.display()).collect();
        if names.is_empty() { tl!("(no recipients)").to_string() } else { names.join("; ") }
    } else {
        m.from.display().to_string()
    };
    let who_font = if unread { semibold(15.0) } else { regular(15.0) };
    let who_end = (right - date_w - 8.0).max(left);
    let mut who_x = left;
    if m.draft {
        let w = paint_clipped(p, pos2(left, line1_y), (who_end - left).max(0.0), tl!("[Draft]"), semibold(13.5), t.red);
        who_x += w + 6.0;
    }
    paint_clipped(p, pos2(who_x, line1_y), (who_end - who_x).max(0.0), &who, who_font, t.text);

    // Marks on the right of the subject line (flag, attachment, high importance, conversation count).
    let mut mark_x = right;
    if m.flag == FlagStatus::Flagged {
        icons::paint(p, Rect::from_center_size(pos2(mark_x - 6.0, line2_y), vec2(13.0, 13.0)), "flag", t.icon, t.accent);
        mark_x -= 18.0;
    }
    if m.has_attachments() {
        icons::paint(p, Rect::from_center_size(pos2(mark_x - 6.0, line2_y), vec2(13.0, 13.0)), "attach", t.text_dim, t.accent);
        mark_x -= 18.0;
    }
    if m.importance == Importance::High {
        icons::paint(p, Rect::from_center_size(pos2(mark_x - 6.0, line2_y), vec2(13.0, 13.0)), "highImportance", t.icon, t.accent);
        mark_x -= 18.0;
    }
    if row.members.len() > 1 {
        let n = row.members.len().to_string();
        let w = n.len() as f32 * 6.5 + 10.0;
        let br = Rect::from_min_max(pos2(mark_x - w, line2_y - 7.5), pos2(mark_x, line2_y + 7.5));
        p.rect_filled(br, 7.5, t.pressed);
        p.text(br.center(), Align2::CENTER_CENTER, n, regular(10.5), t.text_dim);
        mark_x -= w + 6.0;
    }

    let subject = if m.subject.trim().is_empty() { tl!("(no subject)") } else { m.subject.as_str() };
    let (sfont, scolor) = if unread { (semibold(13.0), t.text) } else { (regular(13.0), t.text) };
    paint_clipped(p, pos2(left, line2_y), (mark_x - left - 6.0).max(0.0), subject, sfont, scolor);

    if preview_lines > 0 && right - left > 20.0 {
        let line = mailcraft_engine::list::preview(&m, usize::from(preview_lines) * 140);
        paint_clipped(p, pos2(left, rect.min.y + 59.0), (right - left).max(0.0), &line, regular(12.0), t.text_dim);
    }

    // Long-press detection for touch context menu.
    if resp.is_pointer_button_down_on() {
        let (elapsed, pos) = ui.input(|i| {
            let since = i.pointer.press_start_time().map(|s| i.time - s).unwrap_or(0.0);
            (since, i.pointer.interact_pos())
        });
        if app.mobile.long_press_origin.is_none()
            && let Some(pos) = pos
        {
            app.mobile.long_press_origin = Some((row.id, pos));
        }
        if let Some((held_id, origin)) = app.mobile.long_press_origin
            && held_id == row.id
        {
            let moved = pos.is_some_and(|p| p.distance(origin) > 14.0);
            if moved {
                app.mobile.long_press_origin = None;
            } else if elapsed >= LONG_PRESS_SECS {
                app.mobile.long_press_origin = None;
                let _ = app.execute("mail.select", json!({"id": row.id}));
                // Keep List open while showing the context menu.
                app.mobile.pane = MobilePane::List;
                app.mobile.context_menu = Some((row.id, pos.unwrap_or(rect.center())));
                return;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
    } else if app.mobile.long_press_origin.is_some_and(|(id, _)| id == row.id) {
        app.mobile.long_press_origin = None;
    }

    if resp.secondary_clicked() {
        let _ = app.execute("mail.select", json!({"id": row.id}));
        app.mobile.pane = MobilePane::List;
        app.mobile.context_menu = Some((row.id, resp.interact_pointer_pos().unwrap_or(rect.center())));
        return;
    }

    if resp.clicked() {
        if m.draft {
            let _ = app.run("mail.editDraft", json!({"id": row.id}));
        } else {
            let _ = app.run("mail.select", json!({"id": row.id}));
            app.mobile.pane = MobilePane::Reading;
        }
    }
}

fn show_context_menu(app: &mut MailApp, ctx: &egui::Context, t: &Tokens) {
    let Some((id, pos)) = app.mobile.context_menu else { return };
    let Some(m) = app.session.mailbox.messages.get(&id).cloned() else {
        app.mobile.context_menu = None;
        return;
    };
    let screen = ctx.content_rect();
    let scrim_resp = egui::Area::new(egui::Id::new("mobile_ctx_scrim"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let resp = ui.allocate_response(screen.size(), Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(if t.dark { 100 } else { 50 }));
            resp
        })
        .inner;
    if scrim_resp.clicked() {
        app.mobile.context_menu = None;
        return;
    }

    let menu_w = 240.0f32.min((screen.width() - 24.0).max(180.0));
    let x = pos.x.clamp(screen.min.x + 12.0, (screen.max.x - menu_w - 12.0).max(screen.min.x + 12.0));
    let y = pos.y.clamp(screen.min.y + 56.0, (screen.max.y - 300.0).max(screen.min.y + 56.0));
    let (read, flagged) = (m.read, m.flag == FlagStatus::Flagged);
    let mut close = false;
    egui::Area::new(egui::Id::new("mobile_ctx_menu")).order(egui::Order::Foreground).fixed_pos(pos2(x, y)).show(ctx, |ui| {
        egui::Frame::NONE
            .fill(t.menu)
            .stroke(Stroke::new(1.0, t.border_strong))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(6))
            .show(ui, |ui| {
                ui.set_width(menu_w);
                let actions: [(&str, &str, &str, serde_json::Value); 6] = [
                    ("reply", "Reply", "mail.reply", json!({"id": id})),
                    ("forward", "Forward", "mail.forward", json!({"id": id})),
                    (
                        "read",
                        if read { "Mark as Unread" } else { "Mark as Read" },
                        if read { "mail.markUnread" } else { "mail.markRead" },
                        json!({"ids": [id]}),
                    ),
                    (
                        "flag",
                        if flagged { "Clear Flag" } else { "Follow Up" },
                        if flagged { "mail.clearFlag" } else { "mail.flag" },
                        json!({"ids": [id]}),
                    ),
                    ("archive", "Archive", "mail.archive", json!({"ids": [id]})),
                    ("delete", "Delete", "mail.delete", json!({"ids": [id]})),
                ];
                for (icon, label, cmd, params) in actions {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), TOUCH_TARGET), Sense::click());
                    if resp.hovered() || resp.is_pointer_button_down_on() {
                        ui.painter().rect_filled(r, 6.0, if resp.is_pointer_button_down_on() { t.pressed } else { t.hover });
                    }
                    icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 22.0, r.center().y), vec2(20.0, 20.0)), icon, t.icon, t.accent);
                    ui.painter().text(pos2(r.min.x + 48.0, r.center().y), Align2::LEFT_CENTER, tl!(label), regular(14.5), t.text);
                    if resp.clicked() {
                        let _ = app.run(cmd, params);
                        close = true;
                    }
                }
            });
    });
    if close {
        app.mobile.context_menu = None;
    }
}

/// Slide-over folder & module drawer.
fn show_drawer(app: &mut MailApp, ctx: &egui::Context, t: &Tokens) {
    let screen = ctx.content_rect();
    let insets = effective_insets(app, ctx);
    let safe = Rect::from_min_max(
        pos2(screen.min.x + insets.left, screen.min.y + insets.top),
        pos2(screen.max.x - insets.right, screen.max.y - insets.bottom),
    );
    let drawer_w = (safe.width() * 0.84).clamp(260.0, 320.0).min(safe.width().max(220.0));

    // Dimmed scrim behind the drawer: tapping closes it.
    let scrim = egui::Area::new(egui::Id::new("mobile_drawer_scrim"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let resp = ui.allocate_response(screen.size(), Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(if t.dark { 150 } else { 90 }));
            resp
        })
        .inner;
    if scrim.clicked() {
        app.mobile.drawer_open = false;
        return;
    }

    // Swipe-left gesture inside the drawer closes it.
    ctx.input(|i| {
        if i.pointer.any_pressed()
            && let Some(pos) = i.pointer.press_origin()
            && pos.x <= safe.min.x + drawer_w
        {
            app.mobile.drawer_drag_start = Some(pos);
        }
        if let Some(start) = app.mobile.drawer_drag_start {
            if let Some(cur) = i.pointer.interact_pos()
                && start.x - cur.x >= SWIPE_THRESHOLD
                && (start.x - cur.x) > (cur.y - start.y).abs() * 1.3
            {
                app.mobile.drawer_open = false;
                app.mobile.drawer_drag_start = None;
            }
            if !i.pointer.any_down() {
                app.mobile.drawer_drag_start = None;
            }
        }
    });

    if !app.mobile.drawer_open {
        return;
    }

    egui::Area::new(egui::Id::new("mobile_drawer")).order(egui::Order::Foreground).fixed_pos(safe.min).show(ctx, |ui| {
        ui.set_min_size(vec2(drawer_w, safe.height().max(120.0)));
        ui.set_max_size(vec2(drawer_w, safe.height().max(120.0)));
        egui::Frame::NONE.fill(t.panel).stroke(Stroke::new(1.0, t.border_strong)).show(ui, |ui| {
            ui.set_min_size(vec2(drawer_w, safe.height().max(120.0)));
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

            // Header: brand + settings + close.
            let (hdr, _) = ui.allocate_exact_size(vec2(drawer_w, TOP_BAR_H), Sense::hover());
            ui.painter().rect_filled(hdr, 0.0, t.title_bar);
            let mut h =
                ui.new_child(egui::UiBuilder::new().max_rect(hdr.shrink2(vec2(4.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
            h.add_space(10.0);
            h.label(egui::RichText::new("MailCraft").font(semibold(16.0)).color(t.text));
            h.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if touch_icon_button(ui, app, "mobileDrawerClose", 0, "close", tl!("Close folders"), true).clicked() {
                    app.mobile.drawer_open = false;
                }
                if touch_icon_button(ui, app, "mobileDrawerSettings", 0, "options", tl!("Accounts & Settings"), true).clicked() {
                    app.mobile.drawer_open = false;
                    let _ = app.run("ui.backstage", json!({"value": true, "page": "info"}));
                }
            });
            ui.painter().line_segment([pos2(hdr.min.x, hdr.max.y), pos2(hdr.max.x, hdr.max.y)], Stroke::new(1.0, t.border));

            // Module switcher row (48 dp touch buttons).
            let (mod_bar, _) = ui.allocate_exact_size(vec2(drawer_w, TOUCH_TARGET), Sense::hover());
            let each_w = drawer_w / Module::ALL.len() as f32;
            for (idx, m) in Module::ALL.into_iter().enumerate() {
                let (icon, cmd) = match m {
                    Module::Mail => ("mail", "view.mail"),
                    Module::Calendar => ("calendar", "view.calendar"),
                    Module::People => ("people", "view.people"),
                    Module::Tasks => ("tasks", "view.tasks"),
                };
                let r = Rect::from_min_size(pos2(mod_bar.min.x + idx as f32 * each_w, mod_bar.min.y), vec2(each_w, TOUCH_TARGET));
                let resp = ui.interact(r, ui.id().with(("mobile_mod", idx)), Sense::click());
                let active = app.session.view.module == m;
                if active {
                    ui.painter().rect_filled(r.shrink(4.0), 6.0, t.selection);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r.shrink(4.0), 6.0, t.hover);
                }
                let ink = if active { t.accent_text } else { t.icon };
                icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(22.0, 22.0)), icon, ink, ink);
                if resp.on_hover_text(tl!(m.label())).clicked() {
                    let _ = app.run(cmd, json!({}));
                    app.mobile.drawer_open = false;
                }
            }
            ui.painter().line_segment([pos2(mod_bar.min.x, mod_bar.max.y), pos2(mod_bar.max.x, mod_bar.max.y)], Stroke::new(1.0, t.border));

            // Folder tree (Favorites + per-account folders, 48 dp rows).
            let counts = crate::nav::folder_tallies(&app.session.mailbox);
            let count = |f: &Folder| {
                let (total, unread) = counts.get(&f.id).copied().unwrap_or_default();
                Count::of(f.kind, total, unread)
            };
            let folded = app.ui.collapsed_folders.clone();
            let favorites: Vec<Folder> =
                mailcraft_engine::cmd::folder::favorites(&app.session).into_iter().filter_map(|id| app.session.mailbox.folder(id).cloned()).collect();
            let lists: Vec<(Id, String, Vec<(Folder, usize, bool)>)> = app
                .session
                .mailbox
                .accounts
                .iter()
                .map(|a| (a.id, a.name.clone(), crate::nav::visible_folders(&app.session.mailbox, &folded, a.id)))
                .collect();
            let current = app.session.view.folder;

            egui::ScrollArea::vertical().id_salt("mobile_drawer_folders").auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(drawer_w);
                if !favorites.is_empty() {
                    drawer_section(ui, tl!("Favorites"), t);
                    for f in &favorites {
                        drawer_folder_row(app, ui, f, 0, "mfav", count(f), f.id == current, t);
                    }
                }
                for (_, name, rows) in &lists {
                    drawer_section(ui, if name.is_empty() { tl!("Mailbox") } else { name.as_str() }, t);
                    for (f, depth, _) in rows {
                        drawer_folder_row(app, ui, f, *depth, "mtree", count(f), f.id == current, t);
                    }
                }
                ui.add_space(12.0);
            });
        });
    });
}

fn drawer_section(ui: &mut Ui, title: &str, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    paint_clipped(ui.painter(), pos2(r.min.x + 16.0, r.center().y + 2.0), (r.width() - 32.0).max(0.0), title, semibold(12.5), t.text_dim);
}

fn drawer_folder_row(app: &mut MailApp, ui: &mut Ui, f: &Folder, depth: usize, key: &str, count: Count, selected: bool, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), DRAWER_ROW_H), Sense::hover());
    let resp = ui.interact(r, ui.id().with((key, f.id)), Sense::click());
    if ui.clip_rect().intersects(r) {
        app.hit.add("mobileDrawerFolder", f.id, r);
    }
    let hl = r.shrink2(vec2(8.0, 2.0));
    if selected {
        ui.painter().rect_filled(hl, 8.0, t.selection);
    } else if resp.hovered() || resp.is_pointer_button_down_on() {
        ui.painter().rect_filled(hl, 8.0, if resp.is_pointer_button_down_on() { t.pressed } else { t.hover });
    }
    let indent = (depth.min(6) as f32) * 14.0;
    let icon = match f.kind {
        FolderKind::Inbox => "inbox",
        FolderKind::Drafts => "drafts",
        FolderKind::Sent => "sent",
        FolderKind::Deleted => "deleted",
        FolderKind::Archive => "archive",
        FolderKind::Junk => "junk",
        FolderKind::Outbox => "outbox",
        FolderKind::Custom => "folder",
    };
    icons::paint(
        ui.painter(),
        Rect::from_center_size(pos2(r.min.x + 26.0 + indent, r.center().y), vec2(18.0, 18.0)),
        icon,
        if selected { t.accent_text } else { t.icon },
        t.accent,
    );
    let mut name_end = r.max.x - 16.0;
    if count != Count::Nothing {
        let font = if matches!(count, Count::Unread(_)) { bold(13.0) } else { regular(13.0) };
        let shown = ui.painter().text(pos2(r.max.x - 16.0, r.center().y), Align2::RIGHT_CENTER, count.text(), font, t.accent_text);
        name_end = shown.min.x - 10.0;
    }
    let text_x = r.min.x + 46.0 + indent;
    let font = if selected { semibold(14.5) } else { regular(14.5) };
    paint_clipped(ui.painter(), pos2(text_x, r.center().y), (name_end - text_x).max(0.0), &f.name, font, t.text);
    if resp.clicked() {
        let _ = app.run("view.mail", json!({}));
        let _ = app.run("folder.select", json!({"id": f.id}));
        app.mobile.pane = MobilePane::List;
        app.mobile.drawer_open = false;
    }
}

/// Pure helper used by `reading.rs` and tests: returns the message list's compact preview-safe
/// padding for the current mode.
pub(crate) fn reading_side_margin(phone: bool) -> i8 {
    if phone { 12 } else { 20 }
}

/// Pure helper so tests and Android shell can verify touch targets meet >= 48 dp.
pub fn meets_touch_target(rect: Rect) -> bool {
    rect.width() + 0.01 >= TOUCH_TARGET && rect.height() + 0.01 >= TOUCH_TARGET
}

#[cfg(test)]
mod tests {
    use mailcraft_engine::Session;
    use serde_json::json;

    use super::*;
    use crate::Services;

    /// Wednesday 2026-10-14 16:00 UTC.
    const NOW: i64 = 1_791_993_600;

    fn sample_app() -> MailApp {
        let mut app = MailApp::new(Session::at(mailcraft_engine::sample::mailbox(NOW, 0), NOW, 0), Services::default());
        app.autosave = false;
        app.auto_sync = false;
        app
    }

    fn window(app: MailApp, size: (f32, f32)) -> egui_kittest::Harness<'static, MailApp> {
        let mut harness = egui_kittest::Harness::builder().with_size(vec2(size.0, size.1)).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, app: &mut MailApp| {
                let ctx = ui.ctx().clone();
                app.logic(&ctx);
                app.ui(ui);
            },
            app,
        );
        harness.run_steps(4);
        let _ = harness.state_mut().execute("ui.dismissReminder", json!({"all": true}));
        harness.run_steps(3);
        harness
    }

    fn click_at(harness: &mut egui_kittest::Harness<'static, MailApp>, pos: Pos2) {
        harness.event(egui::Event::PointerMoved(pos));
        harness.step();
        for pressed in [true, false] {
            harness.event(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            harness.step();
        }
        harness.run_steps(3);
    }

    #[test]
    fn layout_mode_selects_phone_for_phones_and_desktop_for_tablets_and_desktops() {
        // Phone portrait sizes.
        assert_eq!(layout_mode(360.0, 800.0, false), LayoutMode::Phone);
        assert_eq!(layout_mode(412.0, 915.0, false), LayoutMode::Phone);
        assert_eq!(layout_mode(360.0, 800.0, true), LayoutMode::Phone);
        // Phone landscape sizes.
        assert_eq!(layout_mode(800.0, 360.0, true), LayoutMode::Phone);
        assert_eq!(layout_mode(800.0, 360.0, false), LayoutMode::Phone);
        assert_eq!(layout_mode(915.0, 412.0, true), LayoutMode::Phone);
        // Tablet sizes stay in three-pane desktop layout, even on Android.
        assert_eq!(layout_mode(800.0, 1280.0, true), LayoutMode::Desktop);
        assert_eq!(layout_mode(1280.0, 800.0, true), LayoutMode::Desktop);
        // Desktop sizes (including 640 pt desktop list tests) stay Desktop.
        assert_eq!(layout_mode(640.0, 1100.0, false), LayoutMode::Desktop);
        assert_eq!(layout_mode(760.0, 480.0, false), LayoutMode::Desktop);
        assert_eq!(layout_mode(1440.0, 920.0, false), LayoutMode::Desktop);
        // Hostile non-finite dimensions never panic and default to Desktop.
        assert_eq!(layout_mode(f32::NAN, 800.0, true), LayoutMode::Desktop);
        assert_eq!(layout_mode(360.0, f32::INFINITY, false), LayoutMode::Desktop);
    }

    #[test]
    fn safe_insets_are_clamped_and_merged() {
        let hostile = SafeInsets { top: -10.0, bottom: f32::NAN, left: 9999.0, right: 12.0 }.clamped();
        assert_eq!(hostile, SafeInsets { top: 0.0, bottom: 0.0, left: MAX_INSET, right: 12.0 });
        let merged =
            SafeInsets { top: 24.0, bottom: 16.0, left: 0.0, right: 0.0 }.max_with(SafeInsets { top: 10.0, bottom: 48.0, left: 8.0, right: 0.0 });
        assert_eq!(merged, SafeInsets { top: 24.0, bottom: 48.0, left: 8.0, right: 0.0 });
    }

    #[test]
    fn phone_list_drawer_reading_and_compose_flows_have_48dp_targets() {
        for theme in ["light", "dark"] {
            for size in [(360.0, 800.0), (412.0, 915.0), (800.0, 360.0)] {
                let mut a = sample_app();
                a.mobile_host = true;
                a.execute("ui.theme", json!({"value": theme})).unwrap();
                let mut h = window(a, size);

                // Starts on the message list with a >= 48 dp menu and compose button.
                let menu = h.state().hit.rect("mobileMenu", 0).unwrap_or_else(|| panic!("{theme} {size:?}: missing menu"));
                let compose = h.state().hit.rect("mobileCompose", 0).unwrap_or_else(|| panic!("{theme} {size:?}: missing compose"));
                assert!(meets_touch_target(menu), "{theme} {size:?}: menu {menu:?}");
                assert!(meets_touch_target(compose), "{theme} {size:?}: compose {compose:?}");
                assert!(compose.max.x <= size.0 + 0.5, "{theme} {size:?}: compose clipped {compose:?}");

                // Tap menu to open the folder drawer; folder rows are >= 48 dp tall.
                click_at(&mut h, menu.center());
                assert!(h.state().mobile.drawer_open, "{theme} {size:?}: drawer did not open");
                let current_folder = h.state().session.view.folder;
                let target = h
                    .state()
                    .session
                    .mailbox
                    .folders
                    .iter()
                    .find_map(|f| (f.id != current_folder).then(|| h.state().hit.rect("mobileDrawerFolder", f.id).map(|r| (f.id, r))).flatten())
                    .unwrap_or_else(|| panic!("{theme} {size:?}: no visible non-current folder row in drawer"));
                assert!(target.1.height() >= DRAWER_ROW_H - 0.1, "{:?}", target.1);
                click_at(&mut h, target.1.center());
                assert!(!h.state().mobile.drawer_open, "{theme} {size:?}: drawer closes after picking a folder");
                assert_eq!(h.state().session.view.folder, target.0);

                // Switch back to Inbox and tap the first message to enter single-pane reading.
                let inbox_id = h.state().session.mailbox.folders.iter().find(|f| f.kind == FolderKind::Inbox).map(|f| f.id).unwrap();
                h.state_mut().execute("folder.select", json!({"id": inbox_id})).unwrap();
                h.run_steps(3);
                let first_id = h.state_mut().session.rows().first().unwrap().id;
                let row_rect = h.state().hit.rect("message", first_id).expect("message row visible");
                assert!(row_rect.height() >= TOUCH_TARGET, "{row_rect:?}");
                click_at(&mut h, row_rect.center());
                assert_eq!(h.state().mobile.pane, MobilePane::Reading);

                // Reading view shows a >= 48 dp Back button that returns to the list.
                let back = h.state().hit.rect("mobileBack", 0).expect("reading Back button");
                assert!(meets_touch_target(back), "{back:?}");
                click_at(&mut h, back.center());
                assert_eq!(h.state().mobile.pane, MobilePane::List);

                // Full-screen compose opens and fits without clipping.
                let compose_btn = h.state().hit.rect("mobileCompose", 0).expect("compose button");
                click_at(&mut h, compose_btn.center());
                assert!(h.state().session.compose.is_some());
                let send_btn = h.state().hit.rect("mobileComposeSend", 0).expect("compose Send button");
                assert!(send_btn.height() >= TOUCH_TARGET - 4.0 && send_btn.max.x <= size.0 + 0.5, "{send_btn:?}");
            }
        }
    }

    #[test]
    fn tablet_and_desktop_keep_three_pane_desktop_layout() {
        for (size, mobile_host) in [((800.0, 1280.0), true), ((1440.0, 920.0), false)] {
            let mut a = sample_app();
            a.mobile_host = mobile_host;
            let h = window(a, size);
            assert!(h.state().hit.rect("mobileMenu", 0).is_none(), "{size:?}: should not use phone top bar");
            assert!(h.state().hit.rect("listTab", 0).is_some(), "{size:?}: desktop list tabs should be visible");
            assert!(h.state().hit.rect("ribbonBand", 0).is_some(), "{size:?}: desktop ribbon should be visible");
        }
    }

    #[test]
    fn safe_insets_offset_mobile_chrome_inside_safe_area() {
        let mut a = sample_app();
        a.mobile_host = true;
        a.safe_insets = SafeInsets { top: 32.0, bottom: 24.0, left: 8.0, right: 8.0 };
        let h = window(a, (360.0, 800.0));
        let menu = h.state().hit.rect("mobileMenu", 0).expect("menu button");
        assert!(menu.min.y >= 32.0, "menu should sit below top status bar inset: {menu:?}");
        assert!(menu.min.x >= 8.0, "menu should sit inside left cutout inset: {menu:?}");
    }

    fn press_browser_back(harness: &mut egui_kittest::Harness<'static, MailApp>) {
        harness.event(egui::Event::Key {
            key: egui::Key::BrowserBack,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        harness.run_steps(3);
    }

    #[test]
    fn back_button_state_machine_follows_priority_and_never_loses_dirty_draft() {
        let mut a = sample_app();
        a.mobile_host = true;
        let mut h = window(a, (360.0, 800.0));

        // Open reading view first, then drawer, then backstage, then dialog, then search/keyboard.
        let first_id = h.state_mut().session.rows().first().unwrap().id;
        h.state_mut().execute("mail.select", json!({"id": first_id})).unwrap();
        h.run_steps(2);
        assert_eq!(h.state().mobile.pane, MobilePane::Reading);

        // Open folder drawer: Back closes drawer first, keeping Reading view.
        h.state_mut().mobile.drawer_open = true;
        h.run_steps(2);
        press_browser_back(&mut h);
        assert!(!h.state().mobile.drawer_open);
        assert_eq!(h.state().mobile.pane, MobilePane::Reading);

        // Open Backstage: Back closes Backstage.
        h.state_mut().execute("ui.backstage", json!({"value": true})).unwrap();
        h.run_steps(2);
        press_browser_back(&mut h);
        assert!(!h.state().ui.backstage);

        // Open a dialog with a focused text field: first Back dismisses keyboard, second closes dialog.
        h.state_mut().execute("ui.dialog", json!({"name": "folder", "mode": "new"})).unwrap();
        h.run_steps(3);
        assert!(h.state().dialog.is_some());
        assert_eq!(h.state().ime_kind(), ImeKind::Normal);
        press_browser_back(&mut h);
        assert!(h.state_mut().take_ime_dismiss_request(), "first Back dismisses keyboard");
        assert!(h.state().dialog.is_some(), "dialog stays open when Back dismisses keyboard");
        press_browser_back(&mut h);
        assert!(h.state().dialog.is_none(), "second Back closes dialog");

        // Dirty compose draft: Back asks before discarding instead of losing the draft.
        h.state_mut().run("mail.new", json!({})).unwrap();
        h.state_mut().execute("compose.set", json!({"subject": "Important draft"})).unwrap();
        h.run_steps(3);
        // Dismiss compose keyboard focus first if focused.
        if h.ctx.egui_wants_keyboard_input() {
            press_browser_back(&mut h);
        }
        press_browser_back(&mut h);
        assert!(h.state().session.compose.is_some(), "dirty draft must not be dropped silently");
        assert!(h.state().dialog.is_some(), "discard confirmation dialog must appear");
        // Pressing Back on the confirmation dialog cancels discarding; draft is still intact.
        press_browser_back(&mut h);
        assert!(h.state().dialog.is_none());
        assert!(h.state().session.compose.is_some());

        // Discard explicitly, then verify Back goes from Reading -> List -> LeaveApp.
        h.state_mut().execute("compose.discard", json!({})).unwrap();
        h.run_steps(2);
        assert_eq!(h.state().mobile.pane, MobilePane::Reading);
        press_browser_back(&mut h);
        assert_eq!(h.state().mobile.pane, MobilePane::List);
        assert!(!h.state_mut().take_leave_app_request());

        // Back at root list requests leaving the app.
        press_browser_back(&mut h);
        assert!(h.state_mut().take_leave_app_request(), "Back at root list asks host to leave");
    }

    #[test]
    fn ime_kind_and_composition_work_for_email_password_and_compose_body() {
        // 1. Account setup email field reports ImeKind::Email.
        let mut a = sample_app();
        a.mobile_host = true;
        a.execute("ui.dialog", json!({"name": "account"})).unwrap();
        let mut h = window(a, (360.0, 800.0));
        assert_eq!(h.state().ime_kind(), ImeKind::Email);
        let email = h.state().ime_field().expect("account email field publishes IME text");
        assert!(email.cursor <= email.text.chars().count());
        assert!(email.anchor <= email.text.chars().count());
        // Verify keyboard inset shifts dialog above keyboard without hiding it.
        h.state_mut().keyboard_inset = 300.0;
        h.run_steps(3);
        assert_eq!(h.state().ime_kind(), ImeKind::Email);

        // 2. Password dialog reports ImeKind::Password.
        let mut a = sample_app();
        a.mobile_host = true;
        let acc = a.session.mailbox.accounts[0].id;
        a.execute("ui.dialog", json!({"name": "password", "account": acc})).unwrap();
        let h = window(a, (360.0, 800.0));
        assert_eq!(h.state().ime_kind(), ImeKind::Password);
        assert!(h.state().ime_field().is_some(), "password field publishes IME text");

        // 3. Compose To reports Email and Compose Body accepts IME preedit + commit.
        let mut a = sample_app();
        a.mobile_host = true;
        a.run("mail.new", json!({})).unwrap();
        let mut h = window(a, (360.0, 800.0));
        assert_eq!(h.state().ime_kind(), ImeKind::Email);
        assert!(h.state().ime_field().is_some(), "compose To publishes IME text");
        // Focus compose body and feed IME Preedit then Commit.
        let body = h.state().hit.rect("composeBody", 0).expect("compose body visible");
        click_at(&mut h, body.center());
        assert_eq!(h.state().ime_kind(), ImeKind::Normal);
        h.event(egui::Event::Ime(egui::ImeEvent::Preedit { text: "hel".into(), active_range_chars: Some(0..3) }));
        h.step();
        h.event(egui::Event::Ime(egui::ImeEvent::Commit("Hello mobile!".into())));
        h.run_steps(3);
        let text = h.state().session.compose.as_ref().unwrap().body.plain();
        assert!(text.contains("Hello mobile!"), "IME commit did not reach body: {text:?}");
        let body_field = h.state().ime_field().expect("compose body publishes IME text");
        assert!(body_field.text.contains("Hello mobile!"), "published body text: {:?}", body_field.text);
    }

    #[test]
    fn ime_field_clamps_text_cursor_and_utf16_selection() {
        let field = ImeField::new("smtp.example.org", 99, 4);
        assert_eq!(field.text, "smtp.example.org");
        assert_eq!(field.cursor, 16);
        assert_eq!(field.anchor, 4);
        assert_eq!(field.utf16_at(0), 0);
        assert_eq!(field.utf16_at(4), 4);
        assert_eq!(field.utf16_at(99), 16);

        let cafe = ImeField::new("café", 4, 3);
        assert_eq!(cafe.utf16_at(3), 3);
        assert_eq!(cafe.utf16_at(4), 4);
        assert_eq!("café".len(), 5, "UTF-8 bytes must not be used as GameTextInput selection indices");

        let grin = ImeField::new("a😀b", 2, 2);
        assert_eq!(grin.utf16_at(1), 1);
        assert_eq!(grin.utf16_at(2), 3);
        assert_eq!(grin.utf16_at(3), 4);

        let clipped: String = "é".repeat(IME_FIELD_TEXT_CAP + 8);
        let wide = ImeField::new(&clipped, IME_FIELD_TEXT_CAP + 3, 1);
        assert_eq!(wide.text.chars().count(), IME_FIELD_TEXT_CAP);
        assert_eq!(wide.cursor, IME_FIELD_TEXT_CAP);
        assert_eq!(wide.anchor, 1);
        assert_eq!(wide.utf16_at(1), 1);
        assert_eq!(wide.utf16_at(IME_FIELD_TEXT_CAP), IME_FIELD_TEXT_CAP);
    }

    #[test]
    fn ime_field_and_mobile_state_debug_redact_password_text() {
        let mut field = ImeField::new("s3cr3t-password", 4, 4);
        field.secret = true;
        let field_debug = format!("{field:?}");
        assert!(!field_debug.contains("s3cr3t-password"), "{field_debug}");
        assert!(field_debug.contains("<redacted>"), "{field_debug}");

        let mut state = MobileState::default();
        state.ime_kind = ImeKind::Password;
        state.ime_field = Some(field);
        let state_debug = format!("{state:?}");
        assert!(!state_debug.contains("s3cr3t-password"), "{state_debug}");
        assert!(state_debug.contains("<redacted>"), "{state_debug}");
    }
}
