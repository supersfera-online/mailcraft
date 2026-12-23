//! Android `eframe` runner (`GameActivity` + `wgpu` Vulkan/GLES).
#![forbid(unsafe_code)]

use android_activity::AndroidApp;
use mailcraft_ui_egui::MailApp;

use crate::app::{build_app, diagnostics_report, initial_mailbox, insets_from_content_rect};
use crate::sync;

struct AndroidEframeApp {
    app: MailApp,
    android_app: AndroidApp,
}

impl AndroidEframeApp {
    fn sync_insets(&mut self, ctx: &egui::Context) {
        let content = self.android_app.content_rect();
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect();
        let surface_w = screen.width() * ppp;
        let surface_h = screen.height() * ppp;
        let insets = insets_from_content_rect(surface_w, surface_h, content.left, content.top, content.right, content.bottom, ppp);
        self.app.safe_insets = insets;
    }

    fn flush_state(&mut self) {
        if let Err(e) = self.app.save_on_exit() {
            log::error!("saving mailbox on Android lifecycle event failed: {e}");
        }
    }
}

impl eframe::App for AndroidEframeApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_insets(ctx);
        self.app.logic(ctx);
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
    log::info!("MailCraft {} starting on Android ({})", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH);

    let mut options = eframe::NativeOptions {
        android_app: Some(android_app.clone()),
        viewport: egui::ViewportBuilder::default().with_title("MailCraft"),
        ..Default::default()
    };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
        create.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN | eframe::wgpu::Backends::GL;
    }

    if let Err(e) = eframe::run_native(
        "MailCraft",
        options,
        Box::new(move |cc| {
            let services = sync::services(cc.egui_ctx.clone(), None, None, None, Box::new(diagnostics_report));
            let app = build_app(initial_mailbox(), None, services);
            Ok(Box::new(AndroidEframeApp { app, android_app }))
        }),
    ) {
        log::error!("eframe::run_native exited with error: {e}");
    }
}
