//! Android `eframe` runner (`GameActivity` + `wgpu` Vulkan/GLES).
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use android_activity::AndroidApp;
use android_activity::input::{TextInputState, TextSpan};
use mailcraft_ui_egui::MailApp;
use mailcraft_ui_egui::mobile::{ImeKind, SafeInsets};

use crate::app::{
    ImeSession, begin_ime_focus, build_app, diagnostics_report, end_ime_focus, ime_pad_text, initial_mailbox, insets_from_content_rect,
    note_pad_restored, queue_ime_step, step_ime,
};
use crate::paths::{AndroidPaths, DATA_DIR_ENV, background_saver};
use crate::secrets::{AbstractSocketBridge, store_from_env};
use crate::sync;

/// Snapshot updated by the background bridge/IME watcher thread so the UI thread never blocks on
/// socket I/O and never spins rendering idle frames.
#[derive(Clone, Default)]
struct SharedHostMetrics {
    window_insets: SafeInsets,
    keyboard_inset: f32,
    pixels_per_point: f32,
}

/// IME edits captured by the watcher thread so a slow software-rendered frame cannot lose a
/// Gboard backspace that already deleted a pad character and closed the InputConnection.
#[derive(Default)]
struct SharedIme {
    focused: bool,
    session: ImeSession,
    pending_backspaces: usize,
    pending_text: String,
    /// Bumped when the focused field changes so the watcher can drop stale IME snapshots.
    focus_gen: u64,
}

struct AndroidEframeApp {
    app: MailApp,
    android_app: AndroidApp,
    paths: Option<AndroidPaths>,
    bridge: Option<AbstractSocketBridge>,
    metrics: Arc<Mutex<SharedHostMetrics>>,
    ime: Arc<Mutex<SharedIme>>,
    watcher_stop: Arc<AtomicBool>,
    last_ime_kind: ImeKind,
    last_focused: Option<egui::Id>,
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

        if let Ok(mut m) = self.metrics.lock() {
            m.pixels_per_point = ppp;
            insets = insets.max_with(m.window_insets);
            self.app.keyboard_inset = m.keyboard_inset;
        }
        self.app.safe_insets = insets;
    }

    fn sync_ime_kind(&mut self) {
        let kind = self.app.ime_kind();
        if kind != self.last_ime_kind {
            self.last_ime_kind = kind;
            if let Some(bridge) = self.bridge.clone() {
                let _ = std::thread::Builder::new().name("ime-kind".into()).spawn(move || {
                    bridge.set_ime_kind(kind);
                });
            }
        }
    }

    fn ime_pad_state() -> TextInputState {
        pad_state()
    }

    fn emit_backspaces(raw: &mut egui::RawInput, count: usize) {
        for _ in 0..count {
            raw.events.push(egui::Event::Key {
                key: egui::Key::Backspace,
                physical_key: Some(egui::Key::Backspace),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            raw.events.push(egui::Event::Key {
                key: egui::Key::Backspace,
                physical_key: Some(egui::Key::Backspace),
                pressed: false,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }

    fn sync_ime_focus(&mut self, ctx: &egui::Context) {
        let focused = ctx.memory(|m| m.focused());
        if focused != self.last_focused {
            self.last_focused = focused;
            if let Ok(mut ime) = self.ime.lock() {
                ime.pending_backspaces = 0;
                ime.pending_text.clear();
                ime.focus_gen = ime.focus_gen.wrapping_add(1);
                if focused.is_some() {
                    let current = self.android_app.text_input_state().text;
                    begin_ime_focus(&mut ime.session, &current);
                    ime.focused = true;
                    self.android_app.set_text_input_state(Self::ime_pad_state());
                } else {
                    ime.focused = false;
                    end_ime_focus(&mut ime.session);
                    self.android_app.set_text_input_state(TextInputState::default());
                }
            }
        }
    }

    fn drain_game_text_input(&mut self, raw: &mut egui::RawInput) {
        if self.last_focused.is_none() {
            return;
        }
        let (backspaces, text) = if let Ok(mut ime) = self.ime.lock() {
            let backspaces = ime.pending_backspaces;
            let text = std::mem::take(&mut ime.pending_text);
            ime.pending_backspaces = 0;
            (backspaces, text)
        } else {
            return;
        };
        Self::emit_backspaces(raw, backspaces);
        if !text.is_empty() {
            raw.events.push(egui::Event::Text(text));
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
        self.sync_ime_focus(ctx);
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
        self.drain_game_text_input(raw);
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
        self.watcher_stop.store(true, Ordering::Relaxed);
        self.flush_state();
    }
}

fn pad_state() -> TextInputState {
    let text = ime_pad_text();
    let end = text.len();
    TextInputState { text, selection: TextSpan { start: end, end }, compose_region: None }
}

/// Apply IME snapshots: queue field edits and rewrite the pad when Gboard has nearly
/// deleted it. Prefer snapshots captured on the Android UI thread (`stateChanged`); fall
/// back to `GameActivity_getTextInputState` when the bridge has nothing new.
fn capture_ime_snapshot(
    android_app: &AndroidApp,
    ime: &Mutex<SharedIme>,
    bridge: Option<&AbstractSocketBridge>,
    last_seq: &mut u64,
    last_focus_gen: &mut u64,
) -> bool {
    let (focus_gen, focused) = ime.lock().ok().map(|g| (g.focus_gen, g.focused)).unwrap_or((*last_focus_gen, false));
    if focus_gen != *last_focus_gen {
        *last_focus_gen = focus_gen;
        if let Some(b) = bridge
            && let Some((seq, _)) = b.drain_ime_states(0)
        {
            *last_seq = seq;
        }
    }
    if !focused {
        return false;
    }
    let mut snapshots: Vec<String> = Vec::new();
    let mut drained = false;
    if let Some(b) = bridge
        && let Some((seq, states)) = b.drain_ime_states(*last_seq)
    {
        *last_seq = seq;
        snapshots = states;
        drained = true;
    }
    if !drained {
        snapshots.push(android_app.text_input_state().text);
    }
    if snapshots.is_empty() {
        return false;
    }
    let Ok(mut guard) = ime.lock() else {
        return false;
    };
    if !guard.focused {
        return false;
    }
    let mut changed = false;
    let mut restore_pad = false;
    for raw in snapshots {
        let step = step_ime(&mut guard.session, &raw);
        changed |= step.backspaces > 0 || !step.text.is_empty();
        restore_pad |= step.restore_pad;
        {
            let SharedIme { pending_backspaces, pending_text, session, .. } = &mut *guard;
            queue_ime_step(pending_backspaces, pending_text, &step);
            if step.restore_pad {
                note_pad_restored(session, &raw);
            }
        }
    }
    if restore_pad {
        drop(guard);
        android_app.set_text_input_state(pad_state());
        changed = true;
    }
    changed
}

/// Background watcher that checks `GameTextInput` state and Kotlin `WindowInsetsCompat` off the
/// render thread and requests an egui repaint ONLY when something actually changes.
fn spawn_host_watcher(
    android_app: AndroidApp,
    bridge: Option<AbstractSocketBridge>,
    metrics: Arc<Mutex<SharedHostMetrics>>,
    ime: Arc<Mutex<SharedIme>>,
    ctx: egui::Context,
    stop: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new().name("android-host-watcher".into()).spawn(move || {
        let mut tick: u32 = 0;
        let mut last_seq: u64 = 0;
        let mut last_focus_gen: u64 = 0;
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            tick = tick.wrapping_add(1);
            let mut changed = capture_ime_snapshot(&android_app, &ime, bridge.as_ref(), &mut last_seq, &mut last_focus_gen);

            // Query Kotlin WindowInsetsCompat roughly every 320 ms (32 ticks).
            if tick.is_multiple_of(32)
                && let Some(b) = &bridge
            {
                let ppp = metrics.lock().map(|m| m.pixels_per_point).unwrap_or(0.0);
                if ppp > 0.0
                    && let Some((win_insets, kb_inset)) = b.query_insets(ppp)
                    && let Ok(mut m) = metrics.lock()
                    && (m.window_insets != win_insets || (m.keyboard_inset - kb_inset).abs() > 0.5)
                {
                    m.window_insets = win_insets;
                    m.keyboard_inset = kb_inset;
                    changed = true;
                }
            }

            if changed {
                ctx.request_repaint();
            }
        }
    });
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
            let metrics = Arc::new(Mutex::new(SharedHostMetrics::default()));
            let ime = Arc::new(Mutex::new(SharedIme::default()));
            let watcher_stop = Arc::new(AtomicBool::new(false));
            spawn_host_watcher(android_app.clone(), bridge.clone(), metrics.clone(), ime.clone(), cc.egui_ctx.clone(), watcher_stop.clone());
            Ok(Box::new(AndroidEframeApp {
                app,
                android_app,
                paths,
                bridge,
                metrics,
                ime,
                watcher_stop,
                last_ime_kind: ImeKind::None,
                last_focused: None,
                saved_prefs_json,
                last_prefs_check: 0.0,
            }))
        }),
    ) {
        log::error!("eframe::run_native exited with error: {e}");
    }
}
