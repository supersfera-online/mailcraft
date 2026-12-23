//! Android `eframe` runner (`GameActivity` + `wgpu` Vulkan/GLES).
#![forbid(unsafe_code)]

use android_activity::AndroidApp;
use mailcraft_ui_egui::MailApp;
use mailcraft_ui_egui::mobile::ImeKind;

use crate::app::{build_app, diagnostics_report, initial_mailbox, insets_from_content_rect};
use crate::paths::{AndroidPaths, DATA_DIR_ENV, background_saver};
use crate::secrets::{AbstractSocketBridge, store_from_env};
use crate::sync;

struct AndroidEframeApp {
    app: MailApp,
    android_app: AndroidApp,
    paths: Option<AndroidPaths>,
    bridge: Option<AbstractSocketBridge>,
    last_ime_kind: ImeKind,
    last_insets_poll: f64,
    saved_prefs_json: String,
    last_prefs_check: f64,
}

impl AndroidEframeApp {
    fn sync_insets(&mut self, ctx: &egui::Context) {
        let content = self.android_app.content_rect();
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect();
        let surface_w = screen.width() * ppp;
        let surface_h = screen.height() * ppp;
        let mut insets = insets_from_content_rect(surface_w, surface_h, content.left, content.top, content.right, content.bottom, ppp);

        let now = mailcraft_ui_egui::now_ms();
        if now - self.last_insets_poll >= 120.0 {
            self.last_insets_poll = now;
            if let Some(bridge) = &self.bridge
                && let Some((win_insets, ime_bottom)) = bridge.query_insets(ppp)
            {
                insets = insets.max_with(win_insets);
                self.app.keyboard_inset = ime_bottom;
            }
        }
        self.app.safe_insets = insets;
    }

    fn sync_ime_kind(&mut self) {
        let kind = self.app.ime_kind();
        if kind != self.last_ime_kind {
            self.last_ime_kind = kind;
            if let Some(bridge) = &self.bridge {
                bridge.set_ime_kind(kind);
            }
        }
    }

    fn flush_state(&mut self) {
        if let Some(paths) = &self.paths {
            if let Err(e) = paths.save_all(&mut self.app) {
                log::error!("saving mailbox on Android lifecycle event failed: {e}");
            } else if let Ok(json) = serde_json::to_string(&self.app.prefs()) {
                self.saved_prefs_json = json;
            }
        } else if let Err(e) = self.app.save_on_exit() {
            log::error!("saving mailbox on Android lifecycle event failed: {e}");
        }
    }

    fn maybe_persist_prefs(&mut self) {
        let Some(paths) = &self.paths else { return };
        let now = mailcraft_ui_egui::now_ms();
        if now - self.last_prefs_check < 2_000.0 {
            return;
        }
        self.last_prefs_check = now;
        if let Ok(text) = serde_json::to_string(&self.app.prefs())
            && text != self.saved_prefs_json
        {
            if let Err(e) = paths.save_prefs(&self.app) {
                log::warn!("couldn't persist Android ui.json: {e}");
            } else {
                self.saved_prefs_json = text;
            }
        }
    }
}

impl eframe::App for AndroidEframeApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_insets(ctx);
        self.app.logic(ctx);
        self.maybe_persist_prefs();
        if self.app.take_ime_dismiss_request() {
            self.android_app.hide_soft_input(true);
        }
        if self.app.take_leave_app_request() {
            self.flush_state();
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.app.raw_input_hook(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.ui(ui);
        self.sync_ime_kind();
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.flush_state();
    }

    fn on_exit(&mut self) {
        self.flush_state();
    }
}

pub fn run(android_app: AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("MailCraft"));
    let paths = AndroidPaths::resolve(android_app.internal_data_path(), std::env::var(DATA_DIR_ENV).ok());
    if let Some(p) = &paths {
        if let Err(e) = p.ensure_dirs() {
            log::warn!("couldn't prepare private storage directory {}: {e}", p.root().display());
        } else {
            log::info!(
                "MailCraft {} starting on Android ({}) with storage {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::ARCH,
                p.root().display()
            );
        }
    } else {
        log::warn!("MailCraft {} starting on Android ({}) without private storage path", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH);
    }

    let mut options = eframe::NativeOptions {
        android_app: Some(android_app.clone()),
        viewport: egui::ViewportBuilder::default().with_title("MailCraft"),
        persistence_path: paths.as_ref().map(AndroidPaths::eframe_state_path),
        ..Default::default()
    };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN | eframe::wgpu::Backends::GL;
    }

    if let Err(e) = eframe::run_native(
        "MailCraft",
        options,
        Box::new(move |cc| {
            let (mailbox, save_path, unavailable) = match &paths {
                Some(p) => p.open_mailbox(),
                None => (initial_mailbox(), None, 0),
            };
            let (secrets_store, bridge) = match store_from_env() {
                Some((s, b)) => (Some(s), Some(b)),
                None => {
                    log::warn!("Android Keystore bridge env vars not present; credentials will not persist");
                    (None, None)
                }
            };
            let services = sync::services(cc.egui_ctx.clone(), secrets_store, None, None, Box::new(diagnostics_report));
            let mut app = build_app(mailbox, save_path, services);
            if let Some(path) = &app.session.path {
                app.services.saver = background_saver(&cc.egui_ctx, path);
            }
            if unavailable > 0 {
                app.status(format!("{unavailable} bodies or attachments are missing from the mailbox's content folder, or damaged."));
            }
            if let Some(p) = &paths {
                p.load_prefs(&mut app);
            }
            let saved_prefs_json = serde_json::to_string(&app.prefs()).unwrap_or_default();
            Ok(Box::new(AndroidEframeApp {
                app,
                android_app,
                paths,
                bridge,
                last_ime_kind: ImeKind::None,
                last_insets_poll: 0.0,
                saved_prefs_json,
                last_prefs_check: 0.0,
            }))
        }),
    ) {
        log::error!("eframe::run_native exited with error: {e}");
    }
}
