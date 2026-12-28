#!/bin/sh
# Builds an AppImage. Needs desktop-file-utils and appimagetool, or the path of
# the latter in APPIMAGETOOL.
set -eu
cd "$(dirname "$0")/.."

bin=spotiplayer-app

# rustls, so the file does not depend on the system's OpenSSL version.
# The C++ library comes along, for systems with an older one.
export STATIC_STDCXX=1
cargo build --release -p spotiplayer-app --bin "$bin" \
    --no-default-features --features rustls

out="${CARGO_TARGET_DIR:-target}/appimage"
dir="$out/$bin"
rm -rf "$dir"
mkdir -p "$dir/usr/bin"
cp "${CARGO_TARGET_DIR:-target}/release/$bin" "$dir/usr/bin/"
sed -e "s/@BIN@/$bin/" -e "s/@NAME@/spotiplayer/" linux/spotiplayer.desktop.in > "$dir/$bin.desktop"
cp gui/ui/icons/app.svg "$dir/$bin.svg"
ln -s "usr/bin/$bin" "$dir/AppRun"

ARCH=x86_64 "${APPIMAGETOOL:-appimagetool}" --comp zstd \
    --mksquashfs-opt -Xcompression-level --mksquashfs-opt 22 \
    "$dir" "$out/spotiplayer-x86_64.AppImage"
echo "AppImage: $out/spotiplayer-x86_64.AppImage"
