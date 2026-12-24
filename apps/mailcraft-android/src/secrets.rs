//! Android's credential store. The native activity thread has the app's context class loader;
//! `android-activity` has already registered its VM with the same `jni` crate.

use std::cell::Cell;

use jni::{JavaVM, jni_sig, jni_str, refs::LoaderContext};
use mailcraft_ui_egui::{MAX_SECRET_PIECES, SECRET_PIECE_CHARS, SecretStore, StoreTrouble};

// Seal the complete value atomically instead of maintaining a count and independently
// replaceable chunks. Apply the desktop limit to Unicode scalars, not bytes or UTF-16 units.
const MAX_CHARS: usize = SECRET_PIECE_CHARS * MAX_SECRET_PIECES;
const MAX_BYTES: usize = MAX_CHARS * 4;
const LOCKED: i32 = -2;
const REFUSED: &str = "Android could not store the sign-in";

pub fn store() -> Box<dyn SecretStore> {
    Box::new(AndroidStore::default())
}

#[derive(Default)]
struct AndroidStore {
    trouble: Cell<Option<StoreTrouble>>,
}

fn valid_key(key: &str) -> bool {
    key.len() <= 4096 && matches!(key.split_once(':'), Some(("password" | "refresh", address)) if !address.trim().is_empty())
}

fn fits(secret: &str) -> bool {
    !secret.is_empty() && secret.len() <= MAX_BYTES && secret.chars().count() <= MAX_CHARS
}

enum Request<'a> {
    Get,
    Set(&'a str),
    Delete,
}

// A positive result is a byte count (get only), zero is a miss or successful mutation,
// and negatives are store failures. Keep plaintext out of Java strings and error text.
fn invoke(key: &str, request: Request<'_>) -> jni::errors::Result<(i32, Vec<u8>)> {
    JavaVM::singleton()?.attach_current_thread(|env| {
        let class = LoaderContext::None.load_class(env, jni_str!("io.github.billsecond.mailcraft.MailSecrets"), true)?;
        let name = env.new_string(key)?;
        let status = match request {
            Request::Get => {
                let out = env.new_byte_array(MAX_BYTES)?;
                let n =
                    env.call_static_method(&class, jni_str!("get"), jni_sig!("(Ljava/lang/String;[B)I"), &[(&name).into(), (&out).into()])?.i()?;
                if let Ok(len @ 1..=MAX_BYTES) = usize::try_from(n) {
                    let mut buffer = vec![0; len];
                    out.get_region(env, 0, &mut buffer)?;
                    let bytes = buffer.iter().map(|&b| b as u8).collect();
                    buffer.fill(0);
                    out.set_region(env, 0, &buffer)?;
                    return Ok((n, bytes));
                }
                n
            }
            Request::Set(secret) => {
                let value = env.byte_array_from_slice(secret.as_bytes())?;
                env.call_static_method(&class, jni_str!("set"), jni_sig!("(Ljava/lang/String;[B)I"), &[(&name).into(), (&value).into()])?.i()?
            }
            Request::Delete => env.call_static_method(&class, jni_str!("delete"), jni_sig!("(Ljava/lang/String;)I"), &[(&name).into()])?.i()?,
        };
        Ok((status, Vec::new()))
    })
}

impl AndroidStore {
    fn call(&self, key: &str, request: Request<'_>) -> Result<Vec<u8>, String> {
        if !valid_key(key) {
            return Err(REFUSED.into());
        }
        self.checked(invoke(key, request))
    }

    fn checked(&self, result: jni::errors::Result<(i32, Vec<u8>)>) -> Result<Vec<u8>, String> {
        // MailApp may log an error from set. Never interpolate JNI errors or exception text.
        let trouble = match result {
            Ok((status, bytes)) if usize::try_from(status) == Ok(bytes.len()) => return Ok(bytes),
            Ok((LOCKED, _)) => StoreTrouble::Locked,
            _ => StoreTrouble::Unavailable,
        };
        self.trouble.set(Some(trouble));
        Err(REFUSED.into())
    }
}

impl SecretStore for AndroidStore {
    fn get(&self, key: &str) -> Option<String> {
        let bytes = self.call(key, Request::Get).ok()?;
        if bytes.is_empty() {
            return None;
        }
        let value = String::from_utf8(bytes).ok().filter(|s| fits(s));
        if value.is_none() {
            self.delete(key);
        }
        value
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), String> {
        if !fits(secret) {
            return Err("the sign-in is empty or too long for the credential store".into());
        }
        self.call(key, Request::Set(secret)).map(|_| ())
    }

    fn delete(&self, key: &str) {
        let _ = self.call(key, Request::Delete);
    }

    fn take_trouble(&self) -> Option<StoreTrouble> {
        self.trouble.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_password_and_refresh_slots_can_reach_java() {
        assert!(valid_key("password:avery@example.org"));
        assert!(valid_key("refresh:avery@example.org"));
        let store = store();
        for invalid in ["access:avery@example.org", "access_token:avery@example.org", "refresh: ", "password", ""] {
            assert!(store.set(invalid, "synthetic").is_err());
            assert_eq!(store.get(invalid), None);
            store.delete(invalid);
        }
        assert_eq!(store.take_trouble(), None);
    }

    #[test]
    fn limit_is_in_unicode_scalars() {
        let full = "🦀".repeat(MAX_CHARS);
        assert_eq!(full.len(), MAX_BYTES);
        assert!(fits(&full));
        assert!(!fits(&"a".repeat(MAX_CHARS + 1)));
        assert!(!fits(""));
    }

    #[test]
    fn a_miss_is_not_trouble_and_failures_are_taken_once() {
        let store = AndroidStore::default();
        assert!(store.checked(Ok((LOCKED, vec![]))).is_err());
        assert!(store.checked(Ok((0, vec![]))).is_ok());
        assert_eq!(store.take_trouble(), Some(StoreTrouble::Locked));
        assert_eq!(store.take_trouble(), None);
        for result in [Ok((-1, vec![])), Ok((10, vec![])), Err(jni::errors::Error::UninitializedJavaVM)] {
            assert_eq!(store.checked(result), Err(REFUSED.to_string()));
            assert_eq!(store.take_trouble(), Some(StoreTrouble::Unavailable));
            assert_eq!(store.take_trouble(), None);
        }
    }
}
