//! NativeActivity entry point and eframe lifecycle.

use mailcraft_ui_egui::MailApp;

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
    let mut options = eframe::NativeOptions { android_app: Some(activity), renderer: eframe::Renderer::Wgpu, ..Default::default() };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        // Only one backend can connect to an Android native window at once.
        setup.instance_descriptor.backends = if crate::ime::use_vulkan() { eframe::wgpu::Backends::VULKAN } else { eframe::wgpu::Backends::GL };
    }
    eframe::run_native("MailCraft", options, Box::new(|cc| Ok(Box::new(AndroidApp(crate::create_app(&cc.egui_ctx))))))
}

struct AndroidApp(MailApp);

impl eframe::App for AndroidApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.0.logic(ctx);
        if ctx.input(|i| i.viewport().close_requested()) && !self.0.close_requested() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        if self.0.quit_requested {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        crate::ime::input(raw, ctx, &mut self.0);
        self.0.raw_input_hook(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.ui(ui);
    }
}
