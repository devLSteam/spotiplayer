#!/usr/bin/env bash
# Releases the version in Cargo.toml, as described under "Release" in CLAUDE.md:
# check, build, verify the APK's certificate, upload, compare, create the release.
# Stops at the first error.
#
#   ./release.sh --dry-run   checks, builds and verifies; publishes nothing
#   ./release.sh             the same, then pushes, uploads and releases
#
# Needs Docker, glab (signed in), the Android SDK with NDK, a JDK 17 and Gradle.
# ANDROID_KEYSTORE has to name the signing key. ANDROID_HOME, ANDROID_NDK_HOME,
# JAVA_HOME and RELEASE_GRADLE_HOME override the defaults below.
set -Eeuo pipefail
trap 'echo "release.sh: failed at line $LINENO: $BASH_COMMAND" >&2' ERR

die() { echo "release.sh: $*" >&2; exit 1; }
step() { printf '\n== %s\n' "$*"; }

dry_run=
case "$#:${1-}" in
    0:) ;;
    1:--dry-run) dry_run=1 ;;
    *) die "usage: release.sh [--dry-run]" ;;
esac

# What only forbids publishing is a warning in a dry run.
publish_check() {
    if [ -n "$dry_run" ]; then
        echo "warning (would stop a release): $*" >&2
    else
        die "$*"
    fi
}

cd "$(dirname "$(readlink -f "$0")")"
repo=$PWD
cache=$repo/.cache
src=$cache/release-src
out=$cache/release-files

project=lsdevteam%2Fspotiplayer
certificate=5a810a118dfc2a491bf762207953a09cebbaeba82e9ff3abd261c22cd26b29bf
files=(
    spotiplayer-android-arm64.apk
    spotiplayer-app-windows-x64.exe
    spotiplayer-windows-x64.exe
    spotiplayer-x86_64.AppImage
    spotiplayer-linux-x64
)

step "Preconditions"
export ANDROID_HOME=${ANDROID_HOME:-$HOME/Android/Sdk}
export ANDROID_NDK_HOME=${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/30.0.16248370}
export JAVA_HOME=${JAVA_HOME:-/usr/lib/jvm/java-17-openjdk}
# Not GRADLE_HOME: systems set that to their own Gradle, which may be too new.
gradle_home=${RELEASE_GRADLE_HOME:-$cache/gradle/gradle-9.5.1}
export PATH=$gradle_home/bin:$PATH
[ -n "${ANDROID_KEYSTORE-}" ] || die "set ANDROID_KEYSTORE"
[ -f "$ANDROID_KEYSTORE" ] || die "ANDROID_KEYSTORE is not a file"
export ANDROID_KEYSTORE=$(readlink -f "$ANDROID_KEYSTORE")
[ -d "$ANDROID_NDK_HOME" ] || die "no NDK at ANDROID_NDK_HOME"
apksigner=$(find "$ANDROID_HOME/build-tools" -name apksigner -type f | sort -V | tail -n 1)
[ -n "$apksigner" ] || die "no apksigner in the Android build tools"
for tool in cargo git gradle docker glab jq curl; do
    command -v "$tool" >/dev/null || die "$tool is missing"
done
docker info >/dev/null 2>&1 || die "Docker is not running"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "no version in Cargo.toml"
tag=v$version
commit=$(git rev-parse HEAD)
echo "version $version, commit $commit"

notes=$(awk -v head="## New in $version" \
    '/^## / { on = ($0 == head); if (on) found = 1 } on; END { exit !found }' release-notes.md) \
    || die "release-notes.md has nothing on $version"
[ "$(grep -m 1 '^## ' release-notes.md)" = "## New in $version" ] \
    || die "$version is not on top of release-notes.md"
grep -q '^- ' <<<"$notes" || die "the notes have no line starting with '- ', the app would show nothing"

[ -z "$(git status --porcelain)" ] \
    || publish_check "uncommitted changes; they are not part of the build"
[ "$(git branch --show-current)" = main ] || publish_check "not on main"

# Fails on a network or sign-in error instead of taking it for "not there".
releases=$(glab api --paginate "projects/$project/releases")
if jq -e --arg tag "$tag" 'any(.[]; .tag_name == $tag)' <<<"$releases" >/dev/null; then
    publish_check "release $tag exists already"
fi
packages=$(glab api --paginate "projects/$project/packages?package_name=spotiplayer&package_type=generic")
if jq -e --arg v "$version" 'any(.[]; .version == $v)' <<<"$packages" >/dev/null; then
    publish_check "the package registry has files for $version already; delete them first"
fi

# The checks run on the working tree, the build on the commit. Both are the same
# in a release, where the tree has to be clean.
step "Checks"
cargo fmt --check -p spotiplayer-app -p spotiplayer-core -p spotiplayer-player
cargo clippy --locked --all-targets -p spotiplayer-app -p spotiplayer-core -p spotiplayer-player
CARGO_PROFILE_TEST_OPT_LEVEL=1 cargo test --locked --workspace

step "Sources of $commit"
rm -rf "$src" "$out"
mkdir -p "$src" "$out" "$cache/linux" "$cache/cargo2"
# -m: with the commit's times, Cargo would take changed files for unchanged ones.
git archive "$commit" | tar -x -m -C "$src"

step "Android"
CARGO_TARGET_DIR=$cache/release-android "$src/android/build.sh"
cp "$src/android/app/build/outputs/apk/release/app-release.apk" "$out/spotiplayer-android-arm64.apk"

step "APK certificate"
certs=$("$apksigner" verify --print-certs "$out/spotiplayer-android-arm64.apk")
found=$(sed -n 's/^.*certificate SHA-256 digest: //p' <<<"$certs")
[ "$found" = "$certificate" ] || die "wrong certificate (${found:-none}), nobody could update"
echo "$found"

step "Linux and Windows (Ubuntu 24.04)"
docker run --rm -v "$src":/src:ro -v "$cache/linux":/target \
    -v "$cache/cargo2":/root/.cargo/registry -v "$out":/out \
    -e OWNER="$(id -u):$(id -g)" ubuntu:24.04 sh -euc '
# Also after a failure, so no files of root stay behind.
trap "chown -R $OWNER /out /target /root/.cargo/registry" EXIT
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq build-essential pkg-config libasound2-dev libssl-dev libfontconfig1-dev \
    nasm curl ca-certificates git file desktop-file-utils squashfs-tools mingw-w64 >/dev/null
# Not piped into sh, where a failed download would go unnoticed.
curl -fsSL -o /tmp/rustup.sh https://sh.rustup.rs
sh /tmp/rustup.sh -y --profile minimal --default-toolchain 1.100.1 -t x86_64-pc-windows-gnu >/dev/null
. /root/.cargo/env
curl -fsSL -o /usr/local/bin/appimagetool https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
chmod +x /usr/local/bin/appimagetool
export APPIMAGE_EXTRACT_AND_RUN=1 CARGO_TARGET_DIR=/target
cd /src
linux/build-appimage.sh
cp /target/appimage/spotiplayer-x86_64.AppImage /out/
cargo build --release --locked -p spotiplayer --no-default-features --features rustls
cp /target/release/spotiplayer /out/spotiplayer-linux-x64
cargo build --release --locked --target x86_64-pc-windows-gnu -p spotiplayer -p spotiplayer-app
cp /target/x86_64-pc-windows-gnu/release/spotiplayer.exe /out/spotiplayer-windows-x64.exe
cp /target/x86_64-pc-windows-gnu/release/spotiplayer-app.exe /out/spotiplayer-app-windows-x64.exe
'

step "Files"
for file in "${files[@]}"; do
    [ -s "$out/$file" ] || die "$file was not built"
done
(cd "$out" && sha256sum "${files[@]}")

base=https://gitlab.com/api/v4/projects/$project/packages/generic/spotiplayer/$version
links=$(for file in "${files[@]}"; do
    jq -n --arg name "$file" --arg url "$base/$file" '{name: $name, url: $url, link_type: "package"}'
done | jq -s -c .)

if [ -n "$dry_run" ]; then
    step "Dry run: nothing published. A release would now:"
    echo "git push origin $commit:main"
    for file in "${files[@]}"; do echo "upload   $base/$file"; done
    echo "download each again and compare"
    echo "create release $tag with these notes:"
    echo "$notes"
    exit 0
fi

step "Push"
git push origin "$commit:main"

step "Upload"
for file in "${files[@]}"; do
    echo "$file"
    glab api --method PUT "projects/$project/packages/generic/spotiplayer/$version/$file" \
        --input "$out/$file" >/dev/null
done

# Before the release exists, so the app never offers a broken file. Without
# signing in, like the app and the website.
step "Download and compare"
down=$cache/release-download
rm -rf "$down"
mkdir -p "$down"
for file in "${files[@]}"; do
    curl -fsSL -o "$down/$file" "$base/$file"
    cmp "$out/$file" "$down/$file"
    echo "$file is identical"
done

step "Release $tag"
glab release create "$tag" --ref "$commit" --name "spotiplayer $version" \
    --notes "$notes" --assets-links "$links" --no-update
echo "released $tag"
