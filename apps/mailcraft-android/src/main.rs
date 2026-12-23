//! MailCraft Android binary stub for desktop workspace checks.
//!
//! The real entry point is [`mailcraft_android::android_main`] inside `libmailcraft_android.so`,
//! built with `cargo ndk` and packaged by `packaging/android/gradlew`.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

fn main() {
    eprintln!(
        "mailcraft-android runs on Android only: build with `cargo ndk -t arm64-v8a -t x86_64 -o packaging/android/app/src/main/jniLibs build -p mailcraft-android --release` and `cd packaging/android && ./gradlew assembleDebug`"
    );
}
