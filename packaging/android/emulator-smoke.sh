#!/usr/bin/env bash
# Install and smoke-test the MailCraft debug APK on a running x86_64 Android emulator (API 34+).
set -euo pipefail

APK="${1:-packaging/android/app/build/outputs/apk/debug/app-debug.apk}"
OUT_PNG="${2:-/tmp/mailcraft-emulator-launch.png}"
PKG="io.github.billsecond.mailcraft"

if [ ! -f "$APK" ]; then
    echo "APK not found at $APK; build it with cargo ndk and ./gradlew assembleDebug first." >&2
    exit 1
fi

adb wait-for-device
adb shell svc power stayon true >/dev/null 2>&1 || true
adb shell wm dismiss-keyguard >/dev/null 2>&1 || true
adb logcat -c

adb push "$APK" /data/local/tmp/mailcraft-debug.apk
adb shell pm install -r -t /data/local/tmp/mailcraft-debug.apk
adb shell am force-stop "$PKG"
adb shell am start -W -n "$PKG/.MainActivity"
sleep 8

PID="$(adb shell pidof "$PKG" | tr -d '\r')"
if [ -z "$PID" ]; then
    echo "MailCraft process is not running after launch!" >&2
    adb logcat -d | grep -iE 'MailCraft|AndroidRuntime|FATAL|SIGSEGV|SIGABRT' | tail -n 80 >&2
    exit 1
fi

if adb logcat -d | grep -E "FATAL EXCEPTION.*$PKG|Fatal signal.*$PKG"; then
    echo "Crash detected in logcat for $PKG" >&2
    exit 1
fi

adb exec-out screencap -p > "$OUT_PNG"
echo "OK: MailCraft running (PID $PID), screenshot saved to $OUT_PNG"
