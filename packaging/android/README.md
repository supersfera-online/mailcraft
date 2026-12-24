# MailCraft for Android

MailCraft on Android runs the same Rust engine, network stack (`mailcraft-net`), and egui interface (`mailcraft-ui-egui`) inside a thin `GameActivity` Gradle shell.

## Prerequisites

- Stable Rust >= 1.90 with Android targets:
  ```sh
  rustup target add aarch64-linux-android x86_64-linux-android
  ```
- [`cargo-ndk`](https://github.com/bbqsrc/cargo-ndk):
  ```sh
  cargo install cargo-ndk --locked
  ```
- JDK 17 or 21 (`JAVA_HOME`)
- Android SDK (`ANDROID_HOME`) with:
  - `platforms;android-35`
  - `build-tools;35.0.0`
  - `ndk;27.2.12479018` (NDK r27 or newer, set `ANDROID_NDK_HOME` if needed)

## Build commands

From the repository root:

```sh
cargo ndk -t arm64-v8a -t x86_64 -o packaging/android/app/src/main/jniLibs build -p mailcraft-android --release
cd packaging/android && ./gradlew assembleDebug
```

The debug APK is written to:

```text
packaging/android/app/build/outputs/apk/debug/app-debug.apk
```

## Release signing

Release builds remain unsigned unless signing credentials are provided via environment variables:

- `MAILCRAFT_ANDROID_KEYSTORE`
- `MAILCRAFT_ANDROID_KEYSTORE_PASSWORD`
- `MAILCRAFT_ANDROID_KEY_ALIAS`
- `MAILCRAFT_ANDROID_KEY_PASSWORD`

Alternatively, copy `keystore.properties.example` to `packaging/android/keystore.properties` (gitignored). Never commit keystores or passwords.

## Privacy, storage and TLS notes

- **Storage**: Mailbox, `ui.json`, logs, and picture cache live strictly in the app's private internal storage (`Context.getFilesDir()/mailcraft`), never shared/external storage. Cloud backup is disabled (`android:allowBackup="false"`).
- **Credentials**: Remembered passwords are encrypted with a non-exportable AES-256-GCM key in the Android Keystore; plaintext credentials never touch files or logs.
- **TLS**: Uses `rustls` with compiled-in Mozilla roots (`webpki-roots`), matching the desktop build. User-installed device CAs are not trusted. Unencrypted connections are permitted only to loopback (`127.0.0.1`, `::1`, `localhost`) when testing against a local fake server. Forward host ports onto the emulator with `adb reverse` so the app can reach that server as loopback.
- **Permissions**: `INTERNET` only (`usesCleartextTraffic="false"`).

## Testing on an x86_64 emulator (API 34+)

Create an x86_64 AVD (API 34+) and launch it (with KVM where available, or software TCG fallback via `ANDROID_I_WANT_MY_TCG=yes -accel off -gpu swiftshader_indirect` on hosts without `/dev/kvm`):

```sh
avdmanager create avd --force -n mailcraft_api34 -k "system-images;android-34;google_apis;x86_64" --device pixel_6
emulator -avd mailcraft_api34 -gpu swiftshader_indirect -no-audio -no-boot-anim
```

Once booted, run the smoke check:

```sh
chmod +x packaging/android/emulator-smoke.sh
./packaging/android/emulator-smoke.sh
```

To test IMAP/SMTP against a local fake server running on the host without touching any real mailbox, forward the host ports onto the emulator's loopback interface so MailCraft's loopback-only unencrypted test rule applies unchanged:

```sh
adb reverse tcp:1143 tcp:1143
adb reverse tcp:1025 tcp:1025
```

