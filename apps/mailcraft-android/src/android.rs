//! Android `eframe` runner (`GameActivity` + `wgpu` Vulkan/GLES).
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use android_activity::AndroidApp;
use android_activity::input::{TextInputState, TextSpan};
use mailcraft_ui_egui::MailApp;
use mailcraft_ui_egui::mobile::{ImeField, ImeKind, SafeInsets};

use crate::app::{
    IME_SNAPSHOT_QUEUE_CAP, ImeSession, ImeSnapshot, await_ime_seed, begin_ime_focus, build_app, diagnostics_report, end_ime_focus, flush_queued_ime,
    ime_plain_text, initial_mailbox, insets_from_content_rect, queue_ime_step, take_ime_snapshots,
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

/// IME snapshots captured by the watcher thread so a slow software-rendered frame cannot lose a
/// Gboard edit. Diffs are applied on the UI thread.
#[derive(Default)]
struct SharedIme {
    focused: bool,
    awaiting_seed: bool,
    session: ImeSession,
    pending_backspaces: usize,
    pending_text: String,
    /// Snapshots tagged with the [`Self::focus_gen`] they were captured under.
    snapshots: Vec<(u64, ImeSnapshot)>,
    /// Last field text and caret written into GameTextInput.
    last_synced_text: String,
    last_synced_cursor: usize,
    last_synced_anchor: usize,
    composing: bool,
    /// True after the first successful `set_text_input_state`. Reading before that is UB on 0.6.1.
    did_set_text_input: bool,
    drain_failed: bool,
    /// Bumped when the focused field changes so stale IME snapshots are dropped.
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
    ime_session_active: bool,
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
        if kind == ImeKind::None || kind == self.last_ime_kind {
            if kind == ImeKind::None {
                self.last_ime_kind = ImeKind::None;
            }
            return;
        }
        self.last_ime_kind = kind;
        if let Some(bridge) = &self.bridge {
            bridge.set_ime_kind(kind);
        }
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

    fn begin_ime_focus_change(&mut self, focused: Option<egui::Id>) {
        self.last_focused = focused;
        let ime = self.ime.clone();
        if let Ok(mut ime) = ime.lock() {
            ime.pending_backspaces = 0;
            ime.pending_text.clear();
            ime.snapshots.clear();
            ime.focus_gen = ime.focus_gen.wrapping_add(1);
            ime.drain_failed = false;
            if focused.is_some() {
                let stale = ime.last_synced_text.clone();
                await_ime_seed(&mut ime.session, &stale);
                ime.focused = true;
                ime.awaiting_seed = true;
            } else {
                self.clear_ime_session(&mut ime);
            }
        }
        if focused.is_none() {
            self.ime_session_active = false;
        }
    }

    fn clear_ime_session(&mut self, ime: &mut SharedIme) {
        ime.focused = false;
        ime.awaiting_seed = false;
        ime.last_synced_text.clear();
        ime.last_synced_cursor = 0;
        ime.last_synced_anchor = 0;
        ime.composing = false;
        ime.snapshots.clear();
        end_ime_focus(&mut ime.session);
        self.android_app.set_text_input_state(TextInputState::default());
        ime.did_set_text_input = true;
        self.android_app.hide_soft_input(true);
        self.ime_session_active = false;
        self.last_ime_kind = ImeKind::None;
    }

    fn note_focus_change(&mut self, ctx: &egui::Context) {
        let focused = ctx.memory(|m| m.focused());
        if focused != self.last_focused {
            self.begin_ime_focus_change(focused);
        }
    }

    fn apply_ime_steps(&mut self, steps: Vec<crate::app::ImeStep>) {
        let Ok(mut ime) = self.ime.lock() else {
            return;
        };
        for step in steps {
            let SharedIme { pending_backspaces, pending_text, .. } = &mut *ime;
            queue_ime_step(pending_backspaces, pending_text, &step);
        }
    }

    fn drain_game_text_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // raw_input_hook runs before logic: notice a field switch before applying snapshots.
        self.note_focus_change(ctx);
        if !self.ime_session_active && self.last_focused.is_none() {
            return;
        }
        let mut snapshots = Vec::new();
        let mut drain_failed = false;
        let mut did_set = false;
        if let Ok(mut ime) = self.ime.lock() {
            let focus_gen = ime.focus_gen;
            snapshots = ime.snapshots.drain(..).filter(|(g, _)| *g == focus_gen).map(|(_, snap)| snap).collect();
            drain_failed = ime.drain_failed;
            did_set = ime.did_set_text_input;
            ime.drain_failed = false;
        }
        if snapshots.is_empty() && drain_failed && did_set {
            let state = self.android_app.text_input_state();
            snapshots.push(ImeSnapshot {
                text: state.text,
                selection_start: Some(state.selection.start),
                selection_end: Some(state.selection.end),
                composing: state.compose_region.is_some(),
            });
        }
        let mut steps = Vec::new();
        if let Ok(mut ime) = self.ime.lock() {
            for snap in snapshots {
                ime.composing = snap.composing;
                ime.session.composing = snap.composing;
                steps.extend(take_ime_snapshots(&mut ime.session, &snap.text));
            }
        }
        if self.ime_session_active {
            self.apply_ime_steps(steps);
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

    fn seed_or_sync_ime_field(&mut self, ctx: &egui::Context) {
        self.note_focus_change(ctx);
        self.sync_ime_kind();
        let Some(field) = self.app.ime_field().cloned() else {
            let ime = self.ime.clone();
            if (self.ime_session_active || ime.lock().ok().is_some_and(|guard| guard.awaiting_seed || guard.focused))
                && let Ok(mut guard) = ime.lock()
            {
                self.clear_ime_session(&mut guard);
            }
            return;
        };
        if self.app.ime_kind() == ImeKind::None {
            let ime = self.ime.clone();
            if let Ok(mut guard) = ime.lock() {
                self.clear_ime_session(&mut guard);
            }
            return;
        }
        let Ok(mut ime) = self.ime.lock() else {
            return;
        };
        if ime.awaiting_seed || !self.ime_session_active {
            begin_ime_focus(&mut ime.session, &field.text);
            ime.awaiting_seed = false;
            ime.focused = true;
            drop(ime);
            self.sync_ime_kind();
            self.write_ime_field(&field, false);
            self.ime_session_active = true;
            let steps = if let Ok(mut ime) = self.ime.lock() { flush_queued_ime(&mut ime.session) } else { Vec::new() };
            self.apply_ime_steps(steps);
            return;
        }
        let text_same = field.text == ime.last_synced_text;
        let caret_same = field.cursor == ime.last_synced_cursor && field.anchor == ime.last_synced_anchor;
        if text_same && caret_same {
            return;
        }
        if ime.composing && text_same {
            // Keep the open compose region; a caret-only rewrite would call restartInput().
            return;
        }
        if field.text == ime.session.last_text && caret_same {
            ime.last_synced_text = field.text;
            ime.last_synced_cursor = field.cursor;
            ime.last_synced_anchor = field.anchor;
            return;
        }
        if field.text == ime.session.last_text && !caret_same && !ime.composing {
            drop(ime);
            self.write_ime_field(&field, false);
            return;
        }
        if ime.composing && field.text != ime.session.last_text {
            // Field itself changed while composing: rewrite and drop the compose region.
            ime.session.last_text = ime_plain_text(&field.text);
            ime.composing = false;
            drop(ime);
            self.write_ime_field(&field, false);
            return;
        }
        if field.text != ime.session.last_text {
            ime.session.last_text = ime_plain_text(&field.text);
            drop(ime);
            self.write_ime_field(&field, false);
        }
    }

    fn write_ime_field(&mut self, field: &ImeField, composing: bool) {
        self.android_app.set_text_input_state(field_input_state(field, composing));
        if let Ok(mut ime) = self.ime.lock() {
            ime.last_synced_text = field.text.clone();
            ime.last_synced_cursor = field.cursor;
            ime.last_synced_anchor = field.anchor;
            ime.did_set_text_input = true;
            ime.session.last_text = ime_plain_text(&field.text);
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
        self.note_focus_change(ctx);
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

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.drain_game_text_input(ctx, raw);
        self.app.raw_input_hook(raw);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.app.ui(ui);
        self.seed_or_sync_ime_field(ui.ctx());
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.flush_state();
    }

    fn on_exit(&mut self) {
        self.watcher_stop.store(true, Ordering::Relaxed);
        self.flush_state();
    }
}

fn field_input_state(field: &ImeField, composing: bool) -> TextInputState {
    let start = field.utf16_at(field.anchor);
    let end = field.utf16_at(field.cursor);
    TextInputState {
        text: field.text.clone(),
        selection: TextSpan { start, end },
        compose_region: if composing { Some(TextSpan { start, end }) } else { None },
    }
}

/// Capture GameTextInput snapshots for the UI thread. Prefer texts recorded on the Android UI
/// thread (`stateChanged`); the watcher never applies diffs and never logs field text.
fn capture_ime_snapshot(ime: &Mutex<SharedIme>, bridge: Option<&AbstractSocketBridge>, last_seq: &mut u64, last_focus_gen: &mut u64) -> bool {
    let (focus_gen, focused) = ime.lock().ok().map(|g| (g.focus_gen, g.focused)).unwrap_or((*last_focus_gen, false));
    if focus_gen != *last_focus_gen {
        *last_focus_gen = focus_gen;
        if let Some(b) = bridge
            && let Some((seq, _)) = b.drain_ime_states(0)
        {
            *last_seq = seq;
        }
        if let Ok(mut guard) = ime.lock() {
            guard.snapshots.clear();
        }
    }
    if !focused {
        return false;
    }
    let mut snapshots: Vec<ImeSnapshot> = Vec::new();
    if let Some(b) = bridge {
        match b.drain_ime_states(*last_seq) {
            Some((seq, states)) => {
                *last_seq = seq;
                snapshots = states;
            }
            None => {
                if let Ok(mut guard) = ime.lock() {
                    guard.drain_failed = true;
                }
                return true;
            }
        }
    } else if let Ok(mut guard) = ime.lock() {
        guard.drain_failed = true;
        return guard.did_set_text_input;
    }
    if snapshots.is_empty() {
        return false;
    }
    let Ok(mut guard) = ime.lock() else {
        return false;
    };
    if !guard.focused || guard.focus_gen != focus_gen {
        return false;
    }
    for snap in snapshots {
        if guard.snapshots.len() >= IME_SNAPSHOT_QUEUE_CAP {
            guard.snapshots.remove(0);
        }
        let mut snap = snap;
        snap.text = ime_plain_text(&snap.text);
        guard.snapshots.push((focus_gen, snap));
    }
    true
}

/// Background watcher that checks `GameTextInput` state and Kotlin `WindowInsetsCompat` off the
/// render thread and requests an egui repaint ONLY when something actually changes.
fn spawn_host_watcher(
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
            let mut changed = capture_ime_snapshot(&ime, bridge.as_ref(), &mut last_seq, &mut last_focus_gen);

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
            spawn_host_watcher(bridge.clone(), metrics.clone(), ime.clone(), cc.egui_ctx.clone(), watcher_stop.clone());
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
                ime_session_active: false,
                saved_prefs_json,
                last_prefs_check: 0.0,
            }))
        }),
    ) {
        log::error!("eframe::run_native exited with error: {e}");
    }
}
