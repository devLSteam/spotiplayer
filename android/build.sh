#!/bin/sh
# Builds the APK. Needs ANDROID_HOME, ANDROID_NDK_HOME (NDK r30 or newer), Gradle
# 8.13+ and a JDK 17+. The optional argument is the Rust target, by default 64-bit ARM.
set -eu
cd "$(dirname "$0")/.."

target="${1:-aarch64-linux-android}"
case "$target" in
    aarch64-linux-android) abi=arm64-v8a ;;
    x86_64-linux-android) abi=x86_64 ;;
    *) echo "unsupported target: $target" >&2; exit 1 ;;
esac

tools="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
env_target=$(echo "$target" | tr - _)
export "CC_$env_target=$tools/${target}29-clang"
export "CXX_$env_target=$tools/${target}29-clang++"
export "AR_$env_target=$tools/llvm-ar"
export "CARGO_TARGET_$(echo "$env_target" | tr a-z A-Z)_LINKER=$tools/${target}29-clang"
# A missing symbol would otherwise only show up as a crash when the app starts;
# older NDKs lack some that the prebuilt Skia library needs.
export "CARGO_TARGET_$(echo "$env_target" | tr a-z A-Z)_RUSTFLAGS=-C link-arg=-Wl,--no-undefined"

cargo build --release --lib -p spotidownloader-app --target "$target" \
    --no-default-features --features rustls

libs="android/app/src/main/jniLibs"
rm -rf "$libs"
mkdir -p "$libs/$abi"
"$tools/llvm-strip" -o "$libs/$abi/libspotidownloader_app.so" \
    "${CARGO_TARGET_DIR:-target}/$target/release/libspotidownloader_app.so"

gradle -p android --no-daemon assembleRelease
echo "APK: android/app/build/outputs/apk/release/app-release.apk"
