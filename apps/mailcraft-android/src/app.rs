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

/// Diff the previous and current `GameTextInput` text buffers into `(backspaces_to_emit, added_text)`.
///
/// Works on Unicode scalar boundaries so autocorrect, CJK/accented IME commits, and single-key
/// Gboard edits all translate into clean `egui::Event` streams.
pub fn diff_ime_text(prev: &str, next: &str) -> (usize, String) {
    let prev_chars: Vec<char> = prev.chars().collect();
    let next_chars: Vec<char> = next.chars().collect();
    let common = prev_chars.iter().zip(next_chars.iter()).take_while(|(a, b)| a == b).count();
    let backspaces = prev_chars.len().saturating_sub(common);
    let added: String = next_chars.get(common..).unwrap_or(&[]).iter().collect();
    (backspaces, added)
}

/// IME text-diff state for one focused field. [`Self::last_text`] is the real field / IME text.
#[derive(Clone, Debug, Default)]
pub struct ImeSession {
    pub last_text: String,
    /// True from a focus change until the focused field's text has been written into GameTextInput.
    pub awaiting_seed: bool,
    /// IME text held when focus changed, ignored until GameTextInput shows the new field.
    pub stale_text: String,
}

/// What one `GameTextInput` snapshot asks the host to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeStep {
    pub backspaces: usize,
    pub text: String,
}

/// Mark a newly focused field: ignore snapshots until [`begin_ime_focus`] seeds the real text.
pub fn await_ime_seed(session: &mut ImeSession, stale: &str) {
    session.last_text.clear();
    session.awaiting_seed = true;
    session.stale_text = ime_plain_text(stale);
}

/// Seed a focused field from its real text, caret surroundings included. Not a pad.
pub fn begin_ime_focus(session: &mut ImeSession, field_text: &str) {
    session.last_text = ime_plain_text(field_text);
    session.awaiting_seed = false;
}

/// Drop IME state when no text field is focused.
pub fn end_ime_focus(session: &mut ImeSession) {
    *session = ImeSession::default();
}

/// Diff one IME snapshot against the session. The UI thread applies the result as field edits.
pub fn step_ime(session: &mut ImeSession, raw: &str) -> ImeStep {
    if session.awaiting_seed {
        return ImeStep::default();
    }
    let next = ime_plain_text(raw);
    if !session.stale_text.is_empty() && next == session.stale_text && next != session.last_text {
        // Leftover text from the previous field: do not type it into the new one.
        return ImeStep::default();
    }
    session.stale_text.clear();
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
        let cleared = step_ime(&mut session, "smtp.example.or");
        assert_eq!(cleared.backspaces, 1);
        assert!(cleared.text.is_empty());
        assert_eq!(session.last_text, "smtp.example.or");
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
        let still_stale = step_ime(&mut session, "imap.example.org");
        assert_eq!(still_stale, ImeStep::default());
        assert_eq!(session.last_text, "smtp.example.org");
        let typed = step_ime(&mut session, "smtp.example.orgx");
        assert_eq!(typed, ImeStep { backspaces: 0, text: "x".into() });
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
