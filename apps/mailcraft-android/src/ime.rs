//! Android-only, called from eframe's raw_input_hook on android_main.
use std::{sync::Arc, time::Duration};

use egui::{Context, Event, ImeEvent, Key, RawInput, SafeAreaInsets, epaint::MarginF32};
use jni::{
    Env, JValue, JavaVM,
    errors::Result,
    jni_sig, jni_str,
    objects::{JClass, JString},
    refs::LoaderContext,
};
use mailcraft_ui_egui::MailApp;

pub fn use_vulkan() -> bool {
    activity(|env, class| env.call_static_method(class, jni_str!("useVulkan"), jni_sig!("()Z"), &[])?.z()).unwrap_or(false)
}

fn activity<T>(call: impl FnOnce(&mut Env<'_>, &JClass<'_>) -> Result<T>) -> Result<T> {
    // android-activity sets android_main's context class loader to the app's loader.
    JavaVM::singleton()?.attach_current_thread(|env| {
        let class = LoaderContext::default().load_class(env, jni_str!("io.github.billsecond.mailcraft.MainActivity"), false)?;
        call(env, &class)
    })
}

pub fn input(raw: &mut RawInput, ctx: &Context, app: &mut MailApp) {
    let purpose = match app.mobile_keyboard(ctx) {
        "text" => 1,
        "email" => 2,
        "password" => 3,
        "body" => 4,
        _ => 0,
    };
    let focused = ctx.memory(|m| m.focused()).filter(|_| purpose != 0);
    let id = focused.map_or(0, |id| id.value() as i64);
    // A user can dismiss the keyboard without changing egui's focus.
    let retap = raw.events.iter().any(|event| {
        let Event::PointerButton { pos, pressed: true, .. } = event else { return false };
        focused.and_then(|id| ctx.read_response(id)).is_some_and(|r| r.interact_rect.contains(*pos))
    });
    // The Java input connection and predictive Back don't wake winit. Schedule
    // during the pass, since egui resets its repaint deadline at begin_pass.
    if ctx.cumulative_pass_nr() == 0 {
        ctx.on_end_pass(
            "android_input",
            Arc::new(|ui| {
                let ctx = ui.ctx();
                ctx.request_repaint_after(Duration::from_millis(if ctx.egui_wants_keyboard_input() { 32 } else { 150 }));
            }),
        );
    }
    let packet = activity(|env, class| {
        let args = [JValue::Int(purpose), JValue::Long(id), JValue::Bool(retap)];
        let value = env.call_static_method(class, jni_str!("pollInput"), jni_sig!("(IJZ)Ljava/lang/String;"), &args)?;
        JString::cast_local(env, value.l()?)?.try_to_string(env)
    })
    .unwrap_or_default();

    // Header in physical pixels, then NUL-separated events (including multiline commits).
    let mut events = packet.split('\0');
    if let Some(header) = events.next() {
        let scale = raw.viewports.get(&raw.viewport_id).and_then(|v| v.native_pixels_per_point);
        let ppp = scale.map_or_else(|| ctx.pixels_per_point(), |s| s * ctx.zoom_factor());
        if let Some(insets) = safe_area(header, ppp) {
            raw.safe_area_insets = Some(insets);
        }
    }

    // On older Android releases the native input queue can consume Back before
    // Activity.onBackPressed sees it. Coalesce the two paths.
    let mut back = false;
    raw.events.retain(|event| {
        if let Event::Key { key: Key::BrowserBack, pressed, repeat, .. } = event {
            back |= *pressed && !repeat;
            false
        } else {
            true
        }
    });
    if events.clone().any(|event| event == "P") {
        if let Err(error) = app.save_on_exit() {
            app.status(error);
        }
        return;
    }
    if back || events.clone().any(|event| event == "B") {
        if !app.mobile_back(ctx) {
            if let Err(error) = app.save_on_exit() {
                app.status(error);
                return;
            }
            let _ = activity(|env, class| env.call_static_method(class, jni_str!("leaveTask"), jni_sig!("()V"), &[])?.v());
        }
        return;
    }
    if purpose != 0 {
        for event in events.take(128) {
            push(&mut raw.events, event);
        }
    }
}

fn safe_area(header: &str, ppp: f32) -> Option<SafeAreaInsets> {
    let mut values = header.split(',');
    let mut edge = || Some(f32::from(values.next()?.parse::<u16>().ok()?) / ppp.max(0.1));
    Some(SafeAreaInsets(MarginF32 { left: edge()?, top: edge()?, right: edge()?, bottom: edge()? }))
}

fn push(events: &mut Vec<Event>, event: &str) {
    if let Some(text) = event.strip_prefix('T') {
        events.push(Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None }));
    } else if let Some(text) = event.strip_prefix('C') {
        events.push(Event::Ime(ImeEvent::Commit(text.into())));
    } else {
        // Both TextEdit and the rich composer understand these keys.
        for code in event.bytes().take(128) {
            let key = match code {
                b'D' => Key::Backspace,
                b'F' => Key::Delete,
                b'E' => Key::Enter,
                _ => return,
            };
            for pressed in [true, false] {
                events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
            }
        }
    }
}
