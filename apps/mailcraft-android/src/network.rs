//! Android only drives foreground requests. Mail parsing, TLS and synchronisation
//! are exactly the same as on the desktop. Nothing here runs a listener.
use std::sync::{Arc, atomic::Ordering, mpsc};

use egui::Context;
use mailcraft_ui_egui::Services;

pub(crate) fn background<T: Send + 'static>(ctx: &Context, work: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    let wake = ctx.clone();
    // Dropping the sender also tells the window if the thread couldn't start.
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(work());
        wake.request_repaint();
    });
    rx
}

pub fn connect(ctx: &Context, services: &mut Services) {
    let sync = ctx.clone();
    let cancel = Arc::clone(&services.sync_cancel);
    services.sync = Some(Box::new(move |request| {
        let (tx, rx) = mpsc::sync_channel(8);
        let wake = sync.clone();
        let stop = Arc::clone(&cancel);
        stop.store(false, Ordering::Relaxed);
        let _ = std::thread::Builder::new().name("send/receive".into()).spawn(move || {
            mailcraft_net::sync_with(&request, &stop, &mut |piece| {
                if tx.send(piece).is_err() {
                    stop.store(true, Ordering::Relaxed);
                }
                wake.request_repaint();
            });
        });
        rx
    }));
    let mx = ctx.clone();
    services.lookup_mx = Some(Box::new(move |domain| background(&mx, move || mailcraft_net::lookup_mx(&domain).map_err(|e| e.to_string()))));
    let check = ctx.clone();
    services.test_account =
        Some(Box::new(move |account, secret| background(&check, move || mailcraft_net::test_account(&account, &secret).map_err(|e| e.to_string()))));
    let pictures = ctx.clone();
    services.pictures = Some(Box::new(move |url| background(&pictures, move || mailcraft_net::pictures::fetch(&url).map_err(|e| e.to_string()))));
}
