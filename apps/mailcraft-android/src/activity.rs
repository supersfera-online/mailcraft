//! NativeActivity entry point and eframe lifecycle.

use std::{path::PathBuf, sync::Arc};

use mailcraft_ui_egui::{MailApp, tl};

use crate::{picture_cache, storage};

// The export macro hands the AndroidApp to `bevy::android::ANDROID_APP.set`
// immediately before calling main on the same thread. Scope the handoff to
// that thread: a process-global OnceLock would retain the first Activity.
mod bevy {
    pub mod android {
        pub use android_activity;
        use android_activity::AndroidApp;
        use std::cell::Cell;

        thread_local! {
            static ACTIVITY: Cell<Option<AndroidApp>> = const { Cell::new(None) };
        }

        pub struct Handoff;
        pub static ANDROID_APP: Handoff = Handoff;

        impl Handoff {
            pub fn set(&self, app: AndroidApp) {
                ACTIVITY.set(Some(app));
            }

            pub fn take(&self) -> Option<AndroidApp> {
                ACTIVITY.take()
            }
        }
    }
}

#[bevy_derive::bevy_main]
fn main() {
    let Some(activity) = bevy::android::ANDROID_APP.take() else {
        eprintln!("MailCraft could not obtain the Android activity.");
        return;
    };
    if run(activity).is_err() {
        eprintln!("MailCraft could not start its Android window.");
    }
}

/// Run the egui event loop on the activity thread.
pub fn run(activity: android_activity::AndroidApp) -> eframe::Result {
    let dir = storage::private_dir(activity.internal_data_path().as_deref()).ok().filter(|p| std::fs::create_dir_all(p).is_ok());
    // eframe notifies App::save on Android suspension when persistence is enabled.
    // Never serialize egui's memory (including text fields) or window geometry.
    let mut options = eframe::NativeOptions {
        android_app: Some(activity),
        renderer: eframe::Renderer::Wgpu,
        persistence_path: dir.as_ref().map(|p| p.join("window.ron")),
        persist_window: false,
        ..Default::default()
    };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        // Only one backend can connect to an Android native window at once.
        setup.instance_descriptor.backends = if crate::ime::use_vulkan() { eframe::wgpu::Backends::VULKAN } else { eframe::wgpu::Backends::GL };
    }
    eframe::run_native("MailCraft", options, Box::new(move |cc| Ok(Box::new(AndroidApp::open(&cc.egui_ctx, dir)))))
}

struct AndroidApp {
    mail: MailApp,
    dir: Option<PathBuf>,
    pictures: Option<Arc<picture_cache::Cache>>,
}

impl AndroidApp {
    fn open(ctx: &egui::Context, dir: Option<PathBuf>) -> Self {
        let Some(dir) = dir else {
            return Self { mail: crate::create_app(ctx), dir: None, pictures: None };
        };
        let pictures = picture_cache::Cache::at(dir.join(picture_cache::FOLDER));
        let tidy = pictures.clone();
        let _ = std::thread::Builder::new().name("picture tidying".into()).spawn(move || tidy.tidy());
        let mut services = crate::services(ctx);
        services.picture_cache = Some(Box::new(picture_cache::Kept(pictures.clone())));
        let kept = pictures.clone();
        let wake = ctx.clone();
        services.pictures = Some(Box::new(move |url| {
            let cache = kept.clone();
            crate::network::background(&wake, move || picture_cache::picture(&url, Some(&cache)))
        }));
        match storage::open(&dir, services) {
            Ok(mail) => Self { mail, dir: Some(dir), pictures: Some(pictures) },
            Err(_) => Self { mail: crate::create_app(ctx), dir: None, pictures: None },
        }
    }

    fn checkpoint(&mut self) -> bool {
        if let Some(cache) = &self.pictures {
            cache.flush();
        }
        if let Some(dir) = &self.dir {
            if storage::save(&mut self.mail, dir).is_ok() {
                return true;
            }
            self.mail.status(tl!("Could not save the mailbox. Check free space and try again."));
        }
        false
    }
}

impl eframe::App for AndroidApp {
    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn save(&mut self, _: &mut dyn eframe::Storage) {
        self.checkpoint();
    }

    fn on_exit(&mut self) {
        self.checkpoint();
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.mail.logic(ctx);
        if ctx.input(|i| i.viewport().close_requested()) && !self.mail.close_requested() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if self.mail.quit_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        match crate::ime::input(raw, ctx, &mut self.mail) {
            crate::ime::Action::Leave if self.dir.is_none() || self.checkpoint() => crate::ime::leave(),
            crate::ime::Action::Pause => {
                self.checkpoint();
            }
            _ => {}
        }
        self.mail.raw_input_hook(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.mail.ui(ui);
    }
}
