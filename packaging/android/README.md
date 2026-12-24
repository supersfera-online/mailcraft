# MailCraft for Android

Gradle packages prebuilt Rust libraries, a small `NativeActivity` subclass and
the launcher icon. The icon is generated under `app/build` from MailCraft's
[original artwork](../../assets/app-icon/README.md). No Android Studio project
generation or system-wide Gradle installation is needed.

## Build a debug APK

Install JDK 17 and the Android SDK. Set `ANDROID_HOME` to the SDK root, then
install the following SDK packages and Rust targets. The commands below start
at the repository root.

```sh
sdkmanager 'platform-tools' 'platforms;android-37.0' 'build-tools;37.0.0' 'ndk;27.3.13750724'
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.3.13750724"
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk --locked
```

Build the Rust libraries first, then package them:

```sh
cargo ndk -t arm64-v8a -t x86_64 --platform 26 -o packaging/android/app/src/main/jniLibs \
    build -p mailcraft-android
cd packaging/android
./gradlew assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n io.github.billsecond.mailcraft/.MainActivity
```

Use `gradlew.bat` on Windows. `assembleDebug` can test packaging alone, but
an APK without `libmailcraft_android.so` for the device ABI cannot launch.
Rebuild the native libraries after Rust changes: Gradle does not run Cargo
and `clean` does not remove `app/src/main/jniLibs`.

## Mail and privacy

The Android app uses the same command registry, mail renderer and foreground
IMAP/SMTP worker as the other hosts. It does not start the control server,
schedule background jobs or request notification permission. Microsoft
sign-in is unavailable on Android. TLS uses the `webpki-roots` Mozilla roots
built into `mailcraft-net`, not user-installed device CAs. STARTTLS is required
when selected. Remote pictures are fetched only with the owner's permission.

Mail, drafts, `ui.json` and the picture cache live under `files/mailcraft`.
The Android host has no file logger and uses no external storage. Suspension
checkpoints the open draft and mailbox; the normal Android process-death
limitations apply if the process dies before it receives a lifecycle event.
Android backup is disabled. Remembered passwords and refresh tokens, only
when enabled, are sealed in `noBackupFilesDir` using non-exportable Android
Keystore AES-GCM keys. Access tokens are not eligible. Uninstalling the app
clears local data; use only test mail while evaluating the port.

`bevy_derive` supplies the Android entry export only, not a second UI or a
game engine. It passes the activity through a thread-local handoff consumed
by `eframe`. Review the generated entry point before upgrading this macro.

## Emulator walkthrough (synthetic mail only)

Use a **debug Rust build** as above, an API 34+ x86_64 emulator, and no real
credentials. In a terminal at the repository root, run:

```sh
cargo test -p mailcraft-android --test foreground emulator_servers -- --ignored --nocapture
```

Run the two printed `adb reverse` commands in another terminal. This maps
device loopback to the fake IMAP and SMTP servers' ephemeral **host loopback**
ports. The emulator's `10.0.2.2` alias is not a loopback IP, so MailCraft
correctly refuses unencrypted mail to that address.

1. In Add Account, enter `ada@example.org`, choose manual setup and IMAP.
   Use `127.0.0.1` for both servers, ports `1143` and `1025`. Select None
   after entering each loopback address. The synthetic challenge is the
   local part of the example address spelled backwards.
2. Run Send/Receive, open “Lunch on Friday”, reply, send and sync again.
   Check Sent. Enter in the host terminal shows the delivery count.
3. Start a draft, go Home, reopen and verify Drafts after process restart.
   With remembering enabled, Send/Receive should not ask again.
4. Type `q` in the server terminal; remove the two forwards with
   `adb reverse --remove tcp:1143` and `adb reverse --remove tcp:1025`.

## Release signing

Keep the release keystore outside the checkout. Supply these
environment variables from a local secret manager or protected CI environment:

- `MAILCRAFT_ANDROID_KEYSTORE`: absolute path to the keystore
- `MAILCRAFT_ANDROID_KEYSTORE_PASSWORD`: keystore password
- `MAILCRAFT_ANDROID_KEY_ALIAS`: signing key alias
- `MAILCRAFT_ANDROID_KEY_PASSWORD`: signing key password

From the repository root, rebuild both ABIs for release. `CARGO_NDK_PLATFORM`
sets the same minimum API level as `--platform 26` above.

```sh
export CARGO_NDK_PLATFORM=26
cargo ndk -t arm64-v8a -t x86_64 -o packaging/android/app/src/main/jniLibs build -p mailcraft-android --release
cd packaging/android
./gradlew assembleRelease
```

With signing configured, the APK is
`app/build/outputs/apk/release/app-release.apk`. Without any signing variables
Gradle builds an unsigned APK, never a release signed with the debug key.
A partial configuration fails the build.
Do not commit keys, put passwords in Gradle files, or pass them on a command line.

## Verify the wrapper

The [Gradle wrapper](https://docs.gradle.org/9.9.4/userguide/gradle_wrapper.html)
is generated by Gradle 9.9.4 (Gradle contributors, Apache-2.0). Compare
`sha256sum gradle/wrapper/gradle-wrapper.jar` from this directory with the
[published wrapper checksum](https://services.gradle.org/distributions/gradle-9.9.4-wrapper.jar.sha256)
before first use. The wrapper checks the downloaded distribution against
`distributionSha256Sum` in `gradle/wrapper/gradle-wrapper.properties`.
