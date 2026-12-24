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

/// Zero-width pad character kept in `GameTextInput` so Gboard backspace still has a character
/// to delete when the focused field already held text (the IME buffer is otherwise empty and a
/// Backspace never arrives).
pub const IME_PAD_CHAR: char = '\u{200b}';
/// One pad character, for tests and callers that still speak in strings.
pub const IME_PAD: &str = "\u{200b}";
/// How many pad characters to keep. A long pad lets Gboard delete many times before the
/// buffer has to be rewritten, which would otherwise drop the InputConnection.
pub const IME_PAD_LEN: usize = 48;
/// Restore the pad once fewer than this many pad characters remain.
pub const IME_PAD_REFILL: usize = 8;

/// The pad string written into `GameTextInput` when a field gains focus.
pub fn ime_pad_text() -> String {
    std::iter::repeat_n(IME_PAD_CHAR, IME_PAD_LEN).collect()
}

/// Drop leading and trailing IME pad characters so diffs see only what the owner typed.
pub fn ime_logical_text(raw: &str) -> &str {
    raw.trim_matches(IME_PAD_CHAR)
}

/// How many pad characters `raw` holds (leading or trailing).
pub fn ime_pad_count(raw: &str) -> usize {
    raw.chars().filter(|c| *c == IME_PAD_CHAR).count()
}

/// True when the IME buffer is only pad characters (or empty).
pub fn ime_pad_only(raw: &str) -> bool {
    ime_logical_text(raw).is_empty()
}

/// Diff the previous and current `GameTextInput` text buffers into `(backspaces_to_emit, added_text)`.
///
/// Works on Unicode scalar boundaries so autocorrect, CJK/accented IME commits, and single-key
/// Gboard edits all translate into clean `egui::Event` streams. The IME pad is ignored.
pub fn diff_ime_text(prev: &str, next: &str) -> (usize, String) {
    let prev_chars: Vec<char> = ime_logical_text(prev).chars().collect();
    let next_chars: Vec<char> = ime_logical_text(next).chars().collect();
    let common = prev_chars.iter().zip(next_chars.iter()).take_while(|(a, b)| a == b).count();
    let backspaces = prev_chars.len().saturating_sub(common);
    let added: String = next_chars.get(common..).unwrap_or(&[]).iter().collect();
    (backspaces, added)
}

/// How many field backspaces a pad-only IME edit represents. Zero when either side has typed text.
pub fn ime_pad_backspaces(prev: &str, next: &str) -> usize {
    if !ime_pad_only(prev) || !ime_pad_only(next) {
        return 0;
    }
    let dropped = ime_pad_count(prev).saturating_sub(ime_pad_count(next));
    if dropped == 0 && !prev.is_empty() && next.is_empty() {
        1
    } else {
        dropped
    }
}

/// True when Gboard deleted the pad itself: the buffer went from pad-only to empty.
pub fn ime_pad_backspace(prev: &str, next: &str) -> bool {
    ime_pad_backspaces(prev, next) > 0 && next.is_empty()
}

/// True when the pad is short enough that Gboard would soon have nothing left to delete.
pub fn ime_pad_needs_refill(raw: &str) -> bool {
    ime_pad_only(raw) && ime_pad_count(raw) < IME_PAD_REFILL
}

/// How many watcher ticks to wait for Gboard to accept a rewritten pad (~80 ms each).
pub const IME_REFILL_WAIT_TICKS: u8 = 80;
/// Upper bound on queued IME edits so a hostile or stuck keyboard cannot grow memory without limit.
pub const IME_PENDING_BACKSPACE_CAP: usize = 256;
/// Upper bound on queued committed IME text.
pub const IME_PENDING_TEXT_CAP: usize = 4_096;

/// IME pad / text-diff state for one focused field.
#[derive(Clone, Debug, Default)]
pub struct ImeSession {
    pub last_text: String,
    pub refill_pending: bool,
    pub refill_waits: u8,
    pub focus_snapshot: String,
}

/// What one `GameTextInput` snapshot asks the host to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeStep {
    pub backspaces: usize,
    pub text: String,
    pub restore_pad: bool,
}

/// Start a focused field: remember the buffer Gboard still holds and rewrite it with the pad.
pub fn begin_ime_focus(session: &mut ImeSession, current: &str) {
    session.focus_snapshot = current.to_owned();
    session.last_text = ime_pad_text();
    session.refill_pending = true;
    session.refill_waits = 0;
}

/// Drop IME state when no text field is focused.
pub fn end_ime_focus(session: &mut ImeSession) {
    *session = ImeSession::default();
}

/// After the pad is rewritten, wait for Gboard to see it before treating later snapshots as edits.
pub fn note_pad_restored(session: &mut ImeSession, previous: &str) {
    begin_ime_focus(session, previous);
}

/// Diff one IME snapshot against the session. Safe to call from the watcher thread every few dozen
/// milliseconds so a slow UI frame cannot lose a pad backspace that Gboard already applied.
pub fn step_ime(session: &mut ImeSession, raw: &str) -> ImeStep {
    let mut out = ImeStep::default();
    if session.refill_pending {
        if ime_pad_only(raw) {
            let count = ime_pad_count(raw);
            let prev = ime_pad_count(&session.last_text);
            if count > 0 && prev > count {
                // Gboard deleted pad characters while the rewrite was still landing.
                out.backspaces = prev.saturating_sub(count);
                session.last_text = raw.to_owned();
                if count >= IME_PAD_REFILL {
                    session.refill_pending = false;
                    session.refill_waits = 0;
                }
                if ime_pad_needs_refill(raw) {
                    out.restore_pad = true;
                }
                return out;
            }
            if !ime_pad_needs_refill(raw) {
                session.refill_pending = false;
                session.refill_waits = 0;
                session.last_text = raw.to_owned();
                return out;
            }
        }
        session.refill_waits = session.refill_waits.saturating_add(1);
        if (raw == session.focus_snapshot || ime_pad_only(raw)) && session.refill_waits < IME_REFILL_WAIT_TICKS {
            // Wait until Gboard has the pad. Rewriting the buffer again drops the InputConnection
            // and typed characters never reach the focused field.
            return out;
        }
        session.refill_pending = false;
        session.refill_waits = 0;
        if ime_pad_only(raw) {
            session.last_text = raw.to_owned();
        }
    }
    if raw == session.last_text {
        if ime_pad_needs_refill(raw) {
            out.restore_pad = true;
        }
        return out;
    }
    let pad_bs = ime_pad_backspaces(&session.last_text, raw);
    if pad_bs > 0 {
        out.backspaces = pad_bs;
        session.last_text = raw.to_owned();
        if ime_pad_needs_refill(raw) {
            out.restore_pad = true;
        }
        return out;
    }
    let (backspaces, added) = diff_ime_text(&session.last_text, raw);
    session.last_text = raw.to_owned();
    out.backspaces = backspaces;
    out.text = added;
    if ime_pad_needs_refill(raw) {
        out.restore_pad = true;
    }
    out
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
        assert_eq!(diff_ime_text(IME_PAD, &format!("{IME_PAD}a")), (0, "a".into()));
        assert_eq!(diff_ime_text(&format!("{IME_PAD}ab"), IME_PAD), (2, String::new()));
        assert_eq!(ime_logical_text(&format!("{IME_PAD}host")), "host");
        assert_eq!(ime_logical_text(&format!("host{IME_PAD}")), "host");
        assert!(ime_pad_backspace(IME_PAD, ""));
        assert!(!ime_pad_backspace(IME_PAD, IME_PAD));
        let pad = ime_pad_text();
        assert_eq!(pad.chars().count(), IME_PAD_LEN);
        let shorter: String = pad.chars().skip(1).collect();
        assert_eq!(ime_pad_backspaces(&pad, &shorter), 1);
        assert_eq!(ime_pad_backspaces(&pad, ""), IME_PAD_LEN);
        assert_eq!(ime_pad_backspaces(&format!("{pad}ab"), &format!("{pad}a")), 0);
        assert!(ime_pad_needs_refill(""));
        assert!(ime_pad_needs_refill(IME_PAD));
        assert!(!ime_pad_needs_refill(&pad));
        assert!(!ime_pad_needs_refill(&format!("{pad}a")));
    }

    #[test]
    fn ime_session_keeps_pad_backspaces_that_arrive_during_refill() {
        let pad = ime_pad_text();
        let mut session = ImeSession::default();
        begin_ime_focus(&mut session, "imap.example.org");
        // Gboard still holds the previous field text: keep waiting, emit nothing.
        let waiting = step_ime(&mut session, "imap.example.org");
        assert_eq!(waiting, ImeStep::default());
        assert!(session.refill_pending);
        // The pad lands, then Gboard deletes one pad character before the UI thread runs.
        let landed = step_ime(&mut session, &pad);
        assert_eq!(landed, ImeStep::default());
        assert!(!session.refill_pending);
        let shorter: String = pad.chars().skip(1).collect();
        let deleted = step_ime(&mut session, &shorter);
        assert_eq!(deleted.backspaces, 1);
        assert!(deleted.text.is_empty());
        // A backspace that arrives while the rewrite is still pending must not be swallowed.
        begin_ime_focus(&mut session, "");
        let during = step_ime(&mut session, &shorter);
        assert_eq!(during.backspaces, 1);
        let mut pending_bs = 0;
        let mut pending_text = String::new();
        queue_ime_step(&mut pending_bs, &mut pending_text, &during);
        queue_ime_step(&mut pending_bs, &mut pending_text, &ImeStep { backspaces: 400, text: "x".repeat(5_000), restore_pad: false });
        assert_eq!(pending_bs, IME_PENDING_BACKSPACE_CAP);
        assert_eq!(pending_text.chars().count(), IME_PENDING_TEXT_CAP);
    }
}
