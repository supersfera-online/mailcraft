//! MailCraft Android library (`libmailcraft_android.so`).
//!
//! Runs the same [`mailcraft_ui_egui::MailApp`] as the desktop and web hosts through `eframe`
//! (`wgpu` Vulkan with GLES fallback) over `android-activity`'s `GameActivity` backend.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(target_os = "android")]
mod android;
pub mod app;
pub mod paths;
pub mod secrets;
pub mod sync;

/// Entry point called by `android-activity`'s `GameActivity` glue thread.
#[cfg(target_os = "android")]
#[expect(unsafe_code)]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    android::run(app);
}
