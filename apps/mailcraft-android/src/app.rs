//! Shared Android host logic (compiles and unit-tests on desktop as well as Android).
#![forbid(unsafe_code)]

use std::path::PathBuf;

use mailcraft_engine::Session;
use mailcraft_model::Mailbox;
use mailcraft_ui_egui::mobile::SafeInsets;
use mailcraft_ui_egui::{MailApp, Services};

/// Build the initial [`MailApp`] configured for Android (`mobile_host = true`, diagnostics wired,
/// desktop-only file dialogs and Microsoft loopback OAuth omitted).
pub fn build_app(mailbox: Mailbox, path: Option<PathBuf>, services: Services) -> MailApp {
    let mut session = Session::new(mailbox);
    let kept = path.is_some();
    session.path = path;
    let mut app = MailApp::new(session, services);
    app.mobile_host = true;
    app.autosave = kept;
    app.offer_setup = kept;
    app
}

/// Default empty mailbox for a first launch with no saved file yet.
pub fn initial_mailbox() -> Mailbox {
    Mailbox::with_local_account("", "")
}

/// Android diagnostics report (version + platform, no mailbox contents or secrets).
pub fn diagnostics_report() -> String {
    format!(
        "### MailCraft diagnostics\n\n- Version: {}\n- Platform: android {}\n\nNo personal data or credentials are included.\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH
    )
}

/// Convert physical-pixel content rect bounds inside a surface of `(width_px, height_px)` into
/// logical [`SafeInsets`] divided by `pixels_per_point`.
pub fn insets_from_content_rect(
    surface_w_px: f32,
    surface_h_px: f32,
    left_px: i32,
    top_px: i32,
    right_px: i32,
    bottom_px: i32,
    pixels_per_point: f32,
) -> SafeInsets {
    if !surface_w_px.is_finite()
        || !surface_h_px.is_finite()
        || !pixels_per_point.is_finite()
        || surface_w_px <= 0.0
        || surface_h_px <= 0.0
        || pixels_per_point <= 0.0
    {
        return SafeInsets::default();
    }
    let scale = pixels_per_point.max(0.5);
    let left = (left_px.max(0) as f32) / scale;
    let top = (top_px.max(0) as f32) / scale;
    let right = if right_px > 0 && (right_px as f32) < surface_w_px { (surface_w_px - right_px as f32) / scale } else { 0.0 };
    let bottom = if bottom_px > 0 && (bottom_px as f32) < surface_h_px { (surface_h_px - bottom_px as f32) / scale } else { 0.0 };
    SafeInsets { top, bottom, left, right }.clamped()
}

/// Leftover zero-width pad characters from the previous IME workaround. Stripped from snapshots
/// so a stale pad cannot be typed into the focused field.
pub const IME_PAD_CHAR: char = '\u{200b}';

/// Longest IME snapshot kept, matching the published focused-field cap.
pub const IME_SNAPSHOT_CAP: usize = mailcraft_ui_egui::mobile::IME_FIELD_TEXT_CAP;

/// Upper bound on queued IME edits so a hostile or stuck keyboard cannot grow memory without limit.
pub const IME_PENDING_BACKSPACE_CAP: usize = 256;
/// Upper bound on queued committed IME text.
pub const IME_PENDING_TEXT_CAP: usize = 4_096;
/// Upper bound on IME snapshots waiting for the UI thread.
pub const IME_SNAPSHOT_QUEUE_CAP: usize = 64;

/// Drop leftover pad characters and clip a snapshot to [`IME_SNAPSHOT_CAP`].
pub fn ime_plain_text(raw: &str) -> String {
    raw.chars().filter(|c| *c != IME_PAD_CHAR).take(IME_SNAPSHOT_CAP).collect()
}

/// UTF-16 code-unit offset of a character index. GameTextInput selection uses Java chars.
pub fn char_index_to_utf16(text: &str, char_index: usize) -> usize {
    text.chars().take(char_index).map(char::len_utf16).sum()
}

/// Diff previous vs next IME text at the caret: common prefix and suffix stay, the middle is
/// deleted then replaced. A Backspace after `ab` in `abcd` is one delete, not a rewrite of `cd`.
pub fn diff_ime_text(prev: &str, next: &str) -> (usize, String) {
    let prev_chars: Vec<char> = prev.chars().collect();
    let next_chars: Vec<char> = next.chars().collect();
    let mut prefix = 0;
    while prefix < prev_chars.len() && prefix < next_chars.len() && prev_chars.get(prefix) == next_chars.get(prefix) {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < prev_chars.len().saturating_sub(prefix)
        && suffix < next_chars.len().saturating_sub(prefix)
        && prev_chars.get(prev_chars.len() - 1 - suffix) == next_chars.get(next_chars.len() - 1 - suffix)
    {
        suffix += 1;
    }
    let backspaces = prev_chars.len().saturating_sub(prefix).saturating_sub(suffix);
    let added_end = next_chars.len().saturating_sub(suffix);
    let added: String = next_chars.get(prefix..added_end).unwrap_or(&[]).iter().collect();
    (backspaces, added)
}

/// Apply a prefix/suffix IME diff at `caret` (and optional selection) as a field edit.
/// Used by tests to prove a mid-string Backspace deletes only the character before the caret.
pub fn apply_ime_diff(text: &str, caret: usize, anchor: usize, backspaces: usize, added: &str) -> (String, usize) {
    let mut chars: Vec<char> = text.chars().collect();
    let start = caret.min(anchor).min(chars.len());
    let end = caret.max(anchor).min(chars.len());
    if start != end {
        chars.drain(start..end);
        let insert_at = start;
        for (i, ch) in added.chars().enumerate() {
            chars.insert(insert_at + i, ch);
        }
        return (chars.iter().collect(), insert_at + added.chars().count());
    }
    let caret = caret.min(chars.len());
    let delete_from = caret.saturating_sub(backspaces);
    chars.drain(delete_from..caret);
    for (i, ch) in added.chars().enumerate() {
        chars.insert(delete_from + i, ch);
    }
    (chars.iter().collect(), delete_from + added.chars().count())
}

/// One GameTextInput snapshot: text plus UTF-16 selection and whether a compose region is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeSnapshot {
    pub text: String,
    pub selection_start: Option<usize>,
    pub selection_end: Option<usize>,
    pub composing: bool,
}

impl ImeSnapshot {
    pub fn from_text(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
}

/// IME text-diff state for one focused field. [`Self::last_text`] is the real field / IME text.
#[derive(Clone, Debug, Default)]
pub struct ImeSession {
    pub last_text: String,
    /// True from a focus change until the focused field's text has been written into GameTextInput.
    pub awaiting_seed: bool,
    /// True after [`begin_ime_focus`] until a snapshot belongs to the new field.
    pub awaiting_seed_land: bool,
    /// Text written at seed time.
    pub seeded_text: String,
    /// IME text held when focus changed, ignored until GameTextInput shows the new field.
    pub stale_text: String,
    /// Snapshots captured while the seed has not landed.
    pub queued: Vec<String>,
    pub composing: bool,
}

/// What one `GameTextInput` snapshot asks the host to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeStep {
    pub backspaces: usize,
    pub text: String,
}

/// Mark a newly focused field: queue snapshots until [`begin_ime_focus`] seeds the real text.
pub fn await_ime_seed(session: &mut ImeSession, stale: &str) {
    let stale_text = ime_plain_text(stale);
    *session = ImeSession { awaiting_seed: true, stale_text, ..ImeSession::default() };
}

/// Seed a focused field from its real text. Snapshots stay queued until the seed lands.
pub fn begin_ime_focus(session: &mut ImeSession, field_text: &str) {
    session.last_text = ime_plain_text(field_text);
    session.seeded_text = session.last_text.clone();
    session.awaiting_seed = false;
    session.awaiting_seed_land = true;
}

/// Drop IME state when no text field is focused.
pub fn end_ime_focus(session: &mut ImeSession) {
    *session = ImeSession::default();
}

fn snapshot_is_stale(session: &ImeSession, next: &str) -> bool {
    !session.stale_text.is_empty() && next == session.stale_text && next != session.seeded_text && next != session.last_text
}

/// True when `next` is the seeded text or an edit of the newly focused field.
pub fn seed_has_landed(session: &ImeSession, raw: &str) -> bool {
    let next = ime_plain_text(raw);
    if snapshot_is_stale(session, &next) {
        return false;
    }
    if next == session.seeded_text {
        return true;
    }
    // An empty leftover buffer is not the new field unless that field is empty.
    if next.is_empty() && !session.seeded_text.is_empty() {
        return false;
    }
    next != session.stale_text
}

fn push_queued(session: &mut ImeSession, text: String) {
    if session.queued.len() >= IME_SNAPSHOT_QUEUE_CAP {
        session.queued.remove(0);
    }
    session.queued.push(text);
}

/// Queue or diff snapshots. While the seed has not landed, edits stay queued.
/// After it lands, returns one [`ImeStep`] per snapshot in arrival order.
pub fn take_ime_snapshots(session: &mut ImeSession, raw: &str) -> Vec<ImeStep> {
    let next = ime_plain_text(raw);
    if session.awaiting_seed {
        push_queued(session, next);
        return Vec::new();
    }
    if session.awaiting_seed_land {
        if snapshot_is_stale(session, &next) {
            return Vec::new();
        }
        push_queued(session, next);
        if !session.queued.iter().any(|item| seed_has_landed(session, item)) {
            return Vec::new();
        }
        session.awaiting_seed_land = false;
        let queued = std::mem::take(&mut session.queued);
        return queued.into_iter().map(|item| step_ime(session, &item)).collect();
    }
    vec![step_ime(session, &next)]
}

/// After [`begin_ime_focus`], apply any snapshots that were queued while waiting to seed.
pub fn flush_queued_ime(session: &mut ImeSession) -> Vec<ImeStep> {
    if session.awaiting_seed || session.queued.is_empty() {
        return Vec::new();
    }
    if session.awaiting_seed_land {
        if !session.queued.iter().any(|item| seed_has_landed(session, item)) {
            let kept: Vec<String> = session.queued.iter().filter(|item| !snapshot_is_stale(session, item)).cloned().collect();
            session.queued = kept;
            return Vec::new();
        }
        session.awaiting_seed_land = false;
    }
    let queued = std::mem::take(&mut session.queued);
    queued.into_iter().map(|item| step_ime(session, &item)).collect()
}

/// Diff one IME snapshot against the session. The UI thread applies the result as field edits.
pub fn step_ime(session: &mut ImeSession, raw: &str) -> ImeStep {
    if session.awaiting_seed {
        let _ = take_ime_snapshots(session, raw);
        return ImeStep::default();
    }
    let next = ime_plain_text(raw);
    if snapshot_is_stale(session, &next) {
        return ImeStep::default();
    }
    session.stale_text.clear();
    session.awaiting_seed_land = false;
    if next == session.last_text {
        return ImeStep::default();
    }
    let (backspaces, added) = diff_ime_text(&session.last_text, &next);
    session.last_text = next;
    ImeStep { backspaces, text: added }
}

/// Queue a step onto pending UI events, clamping so a stuck IME cannot grow without bound.
pub fn queue_ime_step(pending_backspaces: &mut usize, pending_text: &mut String, step: &ImeStep) {
    *pending_backspaces = pending_backspaces.saturating_add(step.backspaces).min(IME_PENDING_BACKSPACE_CAP);
    if !step.text.is_empty() {
        let room = IME_PENDING_TEXT_CAP.saturating_sub(pending_text.chars().count());
        pending_text.extend(step.text.chars().take(room));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_app_starts_with_mobile_host_enabled() {
        let app = build_app(initial_mailbox(), None, Services::default());
        assert!(app.mobile_host);
        assert!(!app.autosave);
        assert!(diagnostics_report().contains("Platform: android"));
    }

    #[test]
    fn content_rect_converts_physical_pixels_to_logical_dp_insets() {
        // 1080×2400 screen at 3.0 density: 96px top status bar, 72px bottom nav bar -> 32dp / 24dp.
        let insets = insets_from_content_rect(1080.0, 2400.0, 0, 96, 1080, 2328, 3.0);
        assert_eq!(insets, SafeInsets { top: 32.0, bottom: 24.0, left: 0.0, right: 0.0 });
        // Zero / non-finite values safely produce zero insets.
        assert_eq!(insets_from_content_rect(0.0, 0.0, 0, 0, 0, 0, 2.0), SafeInsets::default());
        assert_eq!(insets_from_content_rect(1080.0, 2400.0, 0, 96, 1080, 2328, f32::NAN), SafeInsets::default());
    }

    #[test]
    fn ime_text_diff_handles_typing_backspace_and_utf8_autocorrect() {
        assert_eq!(diff_ime_text("", "a"), (0, "a".into()));
        assert_eq!(diff_ime_text("a", "alice@example.org"), (0, "lice@example.org".into()));
        assert_eq!(diff_ime_text("hello", "hel"), (2, String::new()));
        assert_eq!(diff_ime_text("teh", "the"), (2, "he".into()));
        assert_eq!(diff_ime_text("caf", "café"), (0, "é".into()));
        assert_eq!(diff_ime_text("same", "same"), (0, String::new()));
        assert_eq!(diff_ime_text("smtp.example.org", "smtp.example.or"), (1, String::new()));
        assert_eq!(diff_ime_text("abcd", "acd"), (1, String::new()));
        assert_eq!(apply_ime_diff("abcd", 2, 2, 1, ""), ("acd".into(), 1));
        assert_eq!(ime_plain_text(&format!("smtp{IME_PAD_CHAR}.example.org")), "smtp.example.org");
        let long: String = "a".repeat(IME_SNAPSHOT_CAP + 12);
        assert_eq!(ime_plain_text(&long).chars().count(), IME_SNAPSHOT_CAP);
    }

    #[test]
    fn ime_session_seeds_existing_text_and_backspace_deletes_a_character() {
        let mut session = ImeSession::default();
        begin_ime_focus(&mut session, "smtp.example.org");
        assert_eq!(session.last_text, "smtp.example.org");
        assert!(!session.awaiting_seed);
        let typed = step_ime(&mut session, "smtp.example.org!");
        assert_eq!(typed, ImeStep { backspaces: 0, text: "!".into() });
        let deleted = step_ime(&mut session, "smtp.example.org");
        assert_eq!(deleted, ImeStep { backspaces: 1, text: String::new() });
        let mut text = session.last_text.clone();
        while !text.is_empty() {
            let next: String = text.chars().take(text.chars().count().saturating_sub(1)).collect();
            let step = step_ime(&mut session, &next);
            assert_eq!(step.backspaces, 1);
            assert!(step.text.is_empty());
            text = next;
        }
        assert!(session.last_text.is_empty());
        assert_eq!(char_index_to_utf16("café", 4), 4);
        assert_eq!("café".len(), 5);
    }

    #[test]
    fn ime_mid_string_backspace_deletes_only_the_character_before_the_caret() {
        let (backspaces, added) = diff_ime_text("abcd", "acd");
        assert_eq!(backspaces, 1);
        assert!(added.is_empty());
        let (edited, caret) = apply_ime_diff("abcd", 2, 2, backspaces, &added);
        assert_eq!(edited, "acd");
        assert_eq!(caret, 1);
        let mut session = ImeSession::default();
        begin_ime_focus(&mut session, "abcd");
        session.awaiting_seed_land = false;
        let step = step_ime(&mut session, "acd");
        assert_eq!(step, ImeStep { backspaces: 1, text: String::new() });
    }

    #[test]
    fn ime_session_ignores_previous_field_snapshot_until_seeded() {
        let mut session = ImeSession::default();
        begin_ime_focus(&mut session, "imap.example.org");
        await_ime_seed(&mut session, "imap.example.org");
        let leftover = step_ime(&mut session, "imap.example.org");
        assert_eq!(leftover, ImeStep::default());
        assert!(session.awaiting_seed);
        begin_ime_focus(&mut session, "smtp.example.org");
        let still_stale = take_ime_snapshots(&mut session, "imap.example.org");
        assert!(still_stale.is_empty());
        assert_eq!(session.last_text, "smtp.example.org");
        let landed = take_ime_snapshots(&mut session, "smtp.example.org");
        assert!(landed.iter().all(|step| step.backspaces == 0 && step.text.is_empty()));
        let typed = take_ime_snapshots(&mut session, "smtp.example.orgx");
        assert_eq!(typed, vec![ImeStep { backspaces: 0, text: "x".into() }]);
        assert_eq!(session.last_text, "smtp.example.orgx");
    }

    #[test]
    fn ime_queues_backspace_until_seed_lands() {
        let mut session = ImeSession::default();
        await_ime_seed(&mut session, "imap.example.org");
        assert!(take_ime_snapshots(&mut session, "imap.example.org").is_empty());
        assert_eq!(session.queued, vec!["imap.example.org".to_string()]);
        begin_ime_focus(&mut session, "smtp.example.org");
        let flushed = flush_queued_ime(&mut session);
        assert!(flushed.iter().all(|step| step.backspaces == 0 && step.text.is_empty()));
        assert_eq!(session.last_text, "smtp.example.org");
        let steps = take_ime_snapshots(&mut session, "smtp.example.or");
        assert_eq!(steps, vec![ImeStep { backspaces: 1, text: String::new() }]);
        assert_eq!(session.last_text, "smtp.example.or");
    }

    #[test]
    fn ime_queue_caps_pending_backspaces_and_text() {
        let mut pending_bs = 0;
        let mut pending_text = String::new();
        queue_ime_step(&mut pending_bs, &mut pending_text, &ImeStep { backspaces: 1, text: "a".into() });
        queue_ime_step(&mut pending_bs, &mut pending_text, &ImeStep { backspaces: 400, text: "x".repeat(5_000) });
        assert_eq!(pending_bs, IME_PENDING_BACKSPACE_CAP);
        assert_eq!(pending_text.chars().count(), IME_PENDING_TEXT_CAP);
    }
}
