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
}
