//! Background network services for Android (`mailcraft-net` over `rustls` + `webpki-roots`).
//!
//! Mirrors `apps/mailcraft/src/main.rs`'s `Services` wiring for Send/Receive, account verification,
//! MX lookup, and on-demand remote pictures, while leaving desktop-only services (native file
//! dialogs, loopback Microsoft OAuth) disabled on Android.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel, sync_channel};

use mailcraft_ui_egui::{PictureCache, SecretStore, Services};

/// Spawn `work` on a named background thread, sending its result back and waking egui.
fn background<T: Send + 'static>(ctx: &egui::Context, name: &str, work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (tx, rx) = channel();
    let wake = ctx.clone();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = tx.send(work());
        wake.request_repaint();
    });
    if let Err(e) = spawned {
        log::error!("couldn't start {name}: {e}");
    }
    rx
}

/// Wire Android [`Services`] to `mailcraft-net` on background threads.
pub fn services(
    ctx: egui::Context,
    secrets: Option<Box<dyn SecretStore>>,
    picture_fetcher: Option<Box<dyn Fn(String) -> Receiver<Result<Vec<u8>, String>>>>,
    picture_cache: Option<Box<dyn PictureCache>>,
    diagnostics: Box<dyn Fn() -> String>,
) -> Services {
    let (sync_ctx, mx_ctx, test_ctx, pic_ctx) = (ctx.clone(), ctx.clone(), ctx.clone(), ctx);
    let sync_cancel = Arc::new(AtomicBool::new(false));
    let cancel = sync_cancel.clone();

    let pictures = picture_fetcher.unwrap_or_else(|| {
        Box::new(move |url| background(&pic_ctx, "picture", move || mailcraft_net::pictures::fetch(&url).map_err(|e| e.to_string())))
    });

    Services {
        sync: Some(Box::new(move |request| {
            let (tx, rx) = sync_channel(8);
            let (wake, cancel) = (sync_ctx.clone(), cancel.clone());
            cancel.store(false, Ordering::Relaxed);
            let spawned = std::thread::Builder::new().name("send/receive".into()).spawn(move || {
                mailcraft_net::sync_with(&request, &cancel, &mut |piece| {
                    if tx.send(piece).is_err() {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    wake.request_repaint();
                });
            });
            if let Err(e) = spawned {
                log::error!("couldn't start Send/Receive: {e}");
            }
            rx
        })),
        sync_cancel,
        lookup_mx: Some(Box::new(move |domain| {
            background(&mx_ctx, "mail exchangers", move || mailcraft_net::lookup_mx(&domain).map_err(|e| e.to_string()))
        })),
        test_account: Some(Box::new(move |account, secret| {
            background(&test_ctx, "account check", move || mailcraft_net::test_account(&account, &secret).map_err(|e| e.to_string()))
        })),
        pictures: Some(pictures),
        picture_cache,
        secrets,
        diagnostics: Some(diagnostics),
        // Microsoft loopback OAuth (`http://localhost`) is intentionally disabled on Android.
        sign_in: None,
        graph: None,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use mailcraft_model::sync::SyncRequest;
    use mailcraft_model::{Account, AccountKind, Security, Server};

    use super::*;
    use crate::app::diagnostics_report;

    #[test]
    fn android_services_wire_mailcraft_net_and_disable_desktop_only_hooks() {
        let ctx = egui::Context::default();
        let svc = services(ctx, None, None, None, Box::new(diagnostics_report));
        assert!(svc.sync.is_some());
        assert!(svc.lookup_mx.is_some());
        assert!(svc.test_account.is_some());
        assert!(svc.pictures.is_some());
        assert!(svc.diagnostics.is_some());
        assert!(svc.file_dialog.is_none());
        assert!(svc.clipboard.is_none());
        assert!(svc.sign_in.is_none());
        assert!(svc.graph.is_none());
    }

    #[test]
    fn sync_runs_on_background_thread_and_reports_unreachable_loopback_error() {
        let ctx = egui::Context::default();
        let svc = services(ctx, None, None, None, Box::new(diagnostics_report));
        // Bind and immediately drop a loopback socket so we get a guaranteed closed port.
        let closed_port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        let account = Account {
            id: 1,
            name: "Test".into(),
            email: "alice@example.org".into(),
            kind: AccountKind::Imap,
            incoming: Some(Server { host: "127.0.0.1".into(), port: closed_port, security: Security::None }),
            outgoing: Some(Server { host: "127.0.0.1".into(), port: closed_port, security: Security::None }),
            ..Default::default()
        };
        let req = SyncRequest { account, password: "pw".into(), ..Default::default() };
        svc.sync_cancel.store(true, Ordering::Relaxed);
        let rx = (svc.sync.as_ref().unwrap())(req);
        // Starting a new sync clears the previous cancel flag.
        assert!(!svc.sync_cancel.load(Ordering::Relaxed));
        let mut pieces = Vec::new();
        for piece in rx {
            pieces.push(piece);
        }
        assert!(!pieces.is_empty());
        assert!(pieces.iter().any(|p| !p.errors.is_empty()));
    }
}
