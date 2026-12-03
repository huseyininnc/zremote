#!/usr/bin/env bash
# Builds libzremote_mobile.so for the phone and generates its Kotlin bindings.
# Usage: scripts/build-android-lib.sh [debug|release]   (Gradle calls this before each build)
set -euo pipefail

profile="${1:-release}"
root="$(cd "$(dirname "$0")/.." && pwd)"
app="$root/android/app"
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
    ANDROID_NDK_HOME="$(ls -d "$sdk"/ndk/* 2>/dev/null | sort -V | tail -1)"
    [[ -n "$ANDROID_NDK_HOME" ]] || { echo "no NDK under $sdk/ndk; install one with sdkmanager" >&2; exit 1; }
    export ANDROID_NDK_HOME
fi

cd "$root"
flags=()
[[ "$profile" == release ]] && flags+=(--release)
cargo ndk -t arm64-v8a -o "$app/src/main/jniLibs" build -p zremote-mobile "${flags[@]}"

# Bindings come from the library's metadata; a host build of the same crate carries it.
cargo build -q -p zremote-mobile -p uniffi-bindgen
rm -rf "$app/src/generated/kotlin"
cargo run -q -p uniffi-bindgen -- generate \
    --library "$root/target/debug/libzremote_mobile.so" \
    --language kotlin --no-format \
    --out-dir "$app/src/generated/kotlin"
