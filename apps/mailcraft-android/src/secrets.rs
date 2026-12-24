//! Android Keystore-backed [`SecretStore`] and safe in-process Kotlin bridge.
//!
//! All Android Keystore (AES-256-GCM) operations live on the Kotlin side (`KeystoreSecretStore.kt`).
//! Rust talks to it over an in-process abstract Unix domain socket (`LocalServerSocket`) guarded
//! by kernel `SO_PEERCRED` (matching UID and PID) plus a per-launch 256-bit random token kept only
//! in process memory. Zero `unsafe` code and zero JNI calls exist in our Rust code.
//!
//! Long secrets (such as OAuth refresh tokens) are split at character boundaries using the same
//! `PIECE`/`MAX_PIECES` framing as `apps/mailcraft/src/secrets.rs`.
#![forbid(unsafe_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Mutex;
use std::time::Duration;

use mailcraft_ui_egui::mobile::{ImeKind, SafeInsets};
use mailcraft_ui_egui::{SecretStore, StoreTrouble};
use serde_json::{Value, json};

/// Environment variable holding the abstract Unix socket name of `LocalBridgeServer`.
pub const BRIDGE_SOCKET_ENV: &str = "MAILCRAFT_ANDROID_BRIDGE";
/// Environment variable holding the per-launch 256-bit random bridge token.
pub const BRIDGE_TOKEN_ENV: &str = "MAILCRAFT_ANDROID_BRIDGE_TOKEN";

/// Characters per stored piece (matches `apps/mailcraft/src/secrets.rs`).
pub const PIECE: usize = 1000;
/// Maximum pieces per secret; longer inputs are rejected rather than filling storage.
pub const MAX_PIECES: usize = 16;
/// Maximum JSON reply size read from the local bridge.
const MAX_REPLY_BYTES: u64 = 128 * 1024;
/// Socket I/O timeout so the UI thread never blocks indefinitely on a dead bridge.
const BRIDGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Split `secret` at character boundaries into pieces of at most [`PIECE`] characters.
pub fn pieces(secret: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = secret.chars().collect();
    let cut: Vec<String> = chars.chunks(PIECE).map(|c| c.iter().collect()).collect();
    (cut.len() <= MAX_PIECES).then_some(cut)
}

/// Low-level request/response transport to the Kotlin bridge (mockable for unit tests).
pub trait BridgeTransport: Send + Sync {
    fn call(&self, request: Value) -> Result<Value, String>;
}

/// Safe abstract Unix domain socket client (`std::os::unix::net::UnixStream`).
#[cfg(any(target_os = "linux", target_os = "android"))]
#[derive(Clone)]
pub struct AbstractSocketBridge {
    socket_name: String,
    token: String,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl AbstractSocketBridge {
    pub fn from_env() -> Option<Self> {
        let socket_name = std::env::var(BRIDGE_SOCKET_ENV).ok().filter(|s| !s.is_empty())?;
        let token = std::env::var(BRIDGE_TOKEN_ENV).ok().filter(|s| !s.is_empty())?;
        Some(Self { socket_name, token })
    }

    pub fn new(socket_name: String, token: String) -> Self {
        Self { socket_name, token }
    }

    /// Query live `WindowInsetsCompat` (status bar, gesture bar, display cutout, IME height) in
    /// physical pixels and convert to logical dp insets plus logical keyboard height.
    pub fn query_insets(&self, pixels_per_point: f32) -> Option<(SafeInsets, f32)> {
        if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
            return None;
        }
        let reply = self.call(json!({"op": "insets"})).ok()?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let scale = pixels_per_point.max(0.5);
        let px = |k: &str| reply.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as f32 / scale;
        let insets = SafeInsets { top: px("top"), bottom: px("bottom"), left: px("left"), right: px("right") }.clamped();
        let ime_bottom = mailcraft_ui_egui::mobile::clamp_keyboard_inset(px("imeBottom"));
        Some((insets, ime_bottom))
    }

    /// Drain GameTextInput snapshots captured on the Android UI thread since `after`.
    /// Returns the latest sequence number and the new snapshots, oldest first.
    pub fn drain_ime_states(&self, after: u64) -> Option<(u64, Vec<crate::app::ImeSnapshot>)> {
        let reply = self.call(json!({"op": "ime.drain", "after": after})).ok()?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let seq = reply.get("seq").and_then(Value::as_u64).unwrap_or(after);
        let mut states = Vec::new();
        if let Some(arr) = reply.get("states").and_then(Value::as_array) {
            for item in arr.iter().take(64) {
                if let Some(text) = item.as_str() {
                    let clipped: String = text.chars().take(mailcraft_ui_egui::mobile::IME_FIELD_TEXT_CAP).collect();
                    states.push(crate::app::ImeSnapshot::from_text(clipped));
                } else if let Some(obj) = item.as_object() {
                    let text = obj.get("text").and_then(Value::as_str).unwrap_or("");
                    let clipped: String = text.chars().take(mailcraft_ui_egui::mobile::IME_FIELD_TEXT_CAP).collect();
                    let compose_start = obj.get("composeStart").and_then(Value::as_i64).unwrap_or(-1);
                    let compose_end = obj.get("composeEnd").and_then(Value::as_i64).unwrap_or(-1);
                    let utf16 = |key: &str| obj.get(key).and_then(Value::as_i64).and_then(|n| usize::try_from(n).ok());
                    states.push(crate::app::ImeSnapshot {
                        text: clipped,
                        selection_start: utf16("selectionStart"),
                        selection_end: utf16("selectionEnd"),
                        composing: compose_start >= 0 && compose_end >= 0 && compose_start != compose_end,
                    });
                }
            }
        }
        Some((seq, states))
    }

    /// Inform Kotlin's `GameActivity` which soft keyboard input type should be active.
    pub fn set_ime_kind(&self, kind: ImeKind) {
        let label = match kind {
            ImeKind::None => return,
            ImeKind::Normal => "normal",
            ImeKind::Email => "email",
            ImeKind::Password => "password",
        };
        let _ = self.call(json!({"op": "ime.kind", "kind": label}));
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl BridgeTransport for AbstractSocketBridge {
    fn call(&self, mut request: Value) -> Result<Value, String> {
        #[cfg(target_os = "android")]
        use std::os::android::net::SocketAddrExt as _;
        #[cfg(target_os = "linux")]
        use std::os::linux::net::SocketAddrExt as _;
        use std::os::unix::net::{SocketAddr, UnixStream};

        if let Some(obj) = request.as_object_mut() {
            obj.insert("token".into(), Value::String(self.token.clone()));
        }
        let addr = SocketAddr::from_abstract_name(self.socket_name.as_bytes()).map_err(|e| format!("invalid bridge socket name: {e}"))?;
        let mut stream = UnixStream::connect_addr(&addr).map_err(|e| format!("couldn't connect to Android Keystore bridge: {e}"))?;
        let _ = stream.set_read_timeout(Some(BRIDGE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(BRIDGE_TIMEOUT));

        let mut payload = serde_json::to_string(&request).map_err(|e| format!("bridge serialize failed: {e}"))?;
        payload.push('\n');
        stream.write_all(payload.as_bytes()).map_err(|e| format!("bridge write failed: {e}"))?;
        stream.flush().map_err(|e| format!("bridge flush failed: {e}"))?;

        let mut line = String::new();
        let mut reader = BufReader::new(stream.take(MAX_REPLY_BYTES));
        reader.read_line(&mut line).map_err(|e| format!("bridge read failed: {e}"))?;
        serde_json::from_str::<Value>(&line).map_err(|e| format!("bridge reply was not valid JSON: {e}"))
    }
}

/// [`SecretStore`] backed by Android Keystore (via [`BridgeTransport`]).
pub struct AndroidKeystoreStore<T: BridgeTransport> {
    bridge: T,
    trouble: Mutex<Option<StoreTrouble>>,
}

impl<T: BridgeTransport> AndroidKeystoreStore<T> {
    pub fn new(bridge: T) -> Self {
        Self { bridge, trouble: Mutex::new(None) }
    }

    fn note_trouble(&self, kind: StoreTrouble) {
        if let Ok(mut kept) = self.trouble.lock() {
            *kept = Some(kind);
        }
    }

    fn note_from_reply(&self, reply: &Value) {
        match reply.get("trouble").and_then(Value::as_str) {
            Some("locked") => self.note_trouble(StoreTrouble::Locked),
            Some("unavailable") => self.note_trouble(StoreTrouble::Unavailable),
            _ => {}
        }
    }

    fn raw_get(&self, entry_key: &str) -> Option<String> {
        match self.bridge.call(json!({"op": "secret.get", "key": entry_key})) {
            Ok(reply) if reply.get("ok").and_then(Value::as_bool) == Some(true) => reply.get("value").and_then(Value::as_str).map(str::to_string),
            Ok(reply) => {
                self.note_from_reply(&reply);
                None
            }
            Err(_) => {
                self.note_trouble(StoreTrouble::Unavailable);
                None
            }
        }
    }

    fn raw_set(&self, entry_key: &str, value: &str) -> Result<(), String> {
        match self.bridge.call(json!({"op": "secret.set", "key": entry_key, "value": value})) {
            Ok(reply) if reply.get("ok").and_then(Value::as_bool) == Some(true) => Ok(()),
            Ok(reply) => {
                self.note_from_reply(&reply);
                let msg = reply.get("error").and_then(Value::as_str).unwrap_or("Android Keystore refused");
                Err(format!("Android Keystore refused: {msg}"))
            }
            Err(e) => {
                self.note_trouble(StoreTrouble::Unavailable);
                Err(e)
            }
        }
    }

    fn raw_delete(&self, entry_key: &str) {
        match self.bridge.call(json!({"op": "secret.delete", "key": entry_key})) {
            Ok(reply) if reply.get("ok").and_then(Value::as_bool) == Some(true) => {}
            Ok(reply) => self.note_from_reply(&reply),
            Err(_) => self.note_trouble(StoreTrouble::Unavailable),
        }
    }

    fn count(&self, key: &str) -> Option<usize> {
        self.raw_get(&format!("{key}#n"))?.parse::<usize>().ok().filter(|n| (1..=MAX_PIECES).contains(n))
    }
}

impl<T: BridgeTransport> SecretStore for AndroidKeystoreStore<T> {
    fn get(&self, key: &str) -> Option<String> {
        let mut secret = String::new();
        for i in 0..self.count(key)? {
            secret.push_str(&self.raw_get(&format!("{key}#{i}"))?);
        }
        Some(secret)
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), String> {
        let parts = pieces(secret).ok_or("secret is too long for the credential store")?;
        self.delete(key);
        for (i, piece) in parts.iter().enumerate() {
            self.raw_set(&format!("{key}#{i}"), piece)?;
        }
        self.raw_set(&format!("{key}#n"), &parts.len().to_string())
    }

    fn delete(&self, key: &str) {
        let n = self.count(key).unwrap_or(0);
        for i in 0..n {
            self.raw_delete(&format!("{key}#{i}"));
        }
        self.raw_delete(&format!("{key}#n"));
    }

    fn take_trouble(&self) -> Option<StoreTrouble> {
        self.trouble.lock().ok()?.take()
    }
}

/// Build the Android Keystore-backed [`SecretStore`] when the Kotlin bridge environment variables
/// are present.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn store_from_env() -> Option<(Box<dyn SecretStore>, AbstractSocketBridge)> {
    let bridge = AbstractSocketBridge::from_env()?;
    let store = Box::new(AndroidKeystoreStore::new(bridge.clone()));
    Some((store, bridge))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct MockBridge {
        entries: Mutex<HashMap<String, String>>,
        fail_trouble: Mutex<Option<&'static str>>,
    }

    impl BridgeTransport for MockBridge {
        fn call(&self, req: Value) -> Result<Value, String> {
            if let Some(t) = *self.fail_trouble.lock().unwrap() {
                return Ok(json!({"ok": false, "trouble": t, "error": format!("simulated {t}")}));
            }
            let op = req["op"].as_str().unwrap_or("");
            let key = req["key"].as_str().unwrap_or("").to_string();
            let mut map = self.entries.lock().unwrap();
            match op {
                "secret.get" => Ok(match map.get(&key) {
                    Some(v) => json!({"ok": true, "value": v}),
                    None => json!({"ok": true, "value": null}),
                }),
                "secret.set" => {
                    map.insert(key, req["value"].as_str().unwrap_or("").to_string());
                    Ok(json!({"ok": true}))
                }
                "secret.delete" => {
                    map.remove(&key);
                    Ok(json!({"ok": true}))
                }
                _ => Ok(json!({"ok": false, "error": "unknown op"})),
            }
        }
    }

    #[test]
    fn long_secrets_split_at_char_boundaries_and_round_trip() {
        let secret: String = "pässwörd-ñ-".chars().cycle().take(PIECE * 2 + 19).collect();
        let cut = pieces(&secret).unwrap();
        assert_eq!(cut.len(), 3);
        assert!(cut.iter().all(|p| p.chars().count() <= PIECE));
        assert_eq!(cut.concat(), secret);
        assert!(pieces(&"x".repeat(PIECE * MAX_PIECES + 1)).is_none());

        let store = AndroidKeystoreStore::new(MockBridge::default());
        store.set("refresh:alice@example.org", &secret).unwrap();
        assert_eq!(store.get("refresh:alice@example.org").as_deref(), Some(secret.as_str()));
        // Replacing with a shorter secret deletes old trailing pieces cleanly.
        store.set("refresh:alice@example.org", "short-pw").unwrap();
        assert_eq!(store.get("refresh:alice@example.org").as_deref(), Some("short-pw"));
        store.delete("refresh:alice@example.org");
        assert_eq!(store.get("refresh:alice@example.org"), None);
        assert_eq!(store.take_trouble(), None);
    }

    #[test]
    fn keystore_unavailable_and_locked_report_trouble_once() {
        let mock = MockBridge::default();
        *mock.fail_trouble.lock().unwrap() = Some("locked");
        let store = AndroidKeystoreStore::new(mock);
        assert!(store.set("password:alice@example.org", "pw").is_err());
        assert_eq!(store.take_trouble(), Some(StoreTrouble::Locked));
        assert_eq!(store.take_trouble(), None);

        let mock2 = MockBridge::default();
        *mock2.fail_trouble.lock().unwrap() = Some("unavailable");
        let store2 = AndroidKeystoreStore::new(mock2);
        assert_eq!(store2.get("password:alice@example.org"), None);
        assert_eq!(store2.take_trouble(), Some(StoreTrouble::Unavailable));
        assert_eq!(store2.take_trouble(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn abstract_unix_socket_bridge_round_trips_secret_and_insets() {
        use std::os::linux::net::SocketAddrExt as _;
        use std::os::unix::net::{SocketAddr, UnixListener};

        let sock_name = format!("mailcraft-test-bridge-{}", std::process::id());
        let token = "test-256-bit-token-placeholder".to_string();
        let addr = SocketAddr::from_abstract_name(sock_name.as_bytes()).unwrap();
        let listener = UnixListener::bind_addr(&addr).unwrap();
        let expected_token = token.clone();
        let server = std::thread::spawn(move || {
            let mut db: HashMap<String, String> = HashMap::new();
            for stream in listener.incoming().take(8).flatten() {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let reply = if req["token"].as_str() != Some(expected_token.as_str()) {
                    json!({"ok": false, "error": "unauthorized"})
                } else {
                    match req["op"].as_str().unwrap_or("") {
                        "secret.set" => {
                            db.insert(req["key"].as_str().unwrap().into(), req["value"].as_str().unwrap().into());
                            json!({"ok": true})
                        }
                        "secret.get" => match db.get(req["key"].as_str().unwrap()) {
                            Some(v) => json!({"ok": true, "value": v}),
                            None => json!({"ok": true, "value": null}),
                        },
                        "secret.delete" => {
                            db.remove(req["key"].as_str().unwrap());
                            json!({"ok": true})
                        }
                        "insets" => json!({"ok": true, "top": 96, "bottom": 72, "left": 0, "right": 0, "imeBottom": 600}),
                        "ime.drain" => json!({"ok": true, "seq": 2, "states": ["\u{200b}", "a"]}),
                        _ => json!({"ok": false, "error": "unknown"}),
                    }
                };
                let mut w = &stream;
                let _ = writeln!(w, "{reply}");
            }
        });

        let bridge = AbstractSocketBridge::new(sock_name, token);
        let (insets, ime) = bridge.query_insets(3.0).unwrap();
        assert_eq!(insets, SafeInsets { top: 32.0, bottom: 24.0, left: 0.0, right: 0.0 });
        assert_eq!(ime, 200.0);
        let (seq, states) = bridge.drain_ime_states(0).unwrap();
        assert_eq!(seq, 2);
        assert_eq!(states, vec![crate::app::ImeSnapshot::from_text("\u{200b}"), crate::app::ImeSnapshot::from_text("a")]);

        let store = AndroidKeystoreStore::new(bridge);
        store.set("password:alice@example.org", "s3cr3t").unwrap();
        assert_eq!(store.get("password:alice@example.org").as_deref(), Some("s3cr3t"));
        let _ = server.join();
    }
}
