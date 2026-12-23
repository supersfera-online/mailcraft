//! Android host for the shared MailCraft UI. Only the activity needs Android to build.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use mailcraft_engine::Session;
use mailcraft_model::Mailbox;
use mailcraft_ui_egui::{MailApp, Services, tl};

#[cfg(target_os = "android")]
pub mod activity;
#[cfg(target_os = "android")]
mod ime;
#[cfg(not(target_arch = "wasm32"))]
mod network;
#[cfg(target_os = "android")]
#[path = "../../mailcraft/src/picture_cache.rs"]
mod picture_cache;
#[cfg(any(test, target_os = "android"))]
mod secrets;
pub mod storage;

/// An in-memory session for tests and for recovery when private storage failed.
pub fn create_app(ctx: &egui::Context) -> MailApp {
    let mut app = MailApp::new(Session::new(Mailbox::with_local_account("", "")), services(ctx));
    app.autosave = false;
    app.status(tl!("Could not open private storage. Changes are kept in memory only."));
    app
}

/// Leave sign-in absent so account setup refuses OAuth before asking for a client ID.
pub fn services(ctx: &egui::Context) -> Services {
    let mut services = Services::default();
    #[cfg(not(target_arch = "wasm32"))]
    network::connect(ctx, &mut services);
    #[cfg(target_os = "android")]
    {
        services.secrets = Some(secrets::store());
    }
    services
}

#[cfg(test)]
mod tests {
    #[test]
    fn starts_local_without_microsoft_sign_in() {
        let app = super::create_app(&egui::Context::default());
        assert!(app.session.path.is_none());
        assert!(!app.autosave);
        assert!(app.services.sync.is_some());
        assert!(app.services.test_account.is_some());
        assert!(app.services.sign_in.is_none());
        assert!(app.services.graph.is_none());
        assert!(app.status_msg.is_some_and(|(message, _)| message.contains("memory only")));
    }
}
