# Working on it

The interface, code, comments and commit messages are in English.

## Building

```sh
cargo build --release                          # command line
cargo build --release -p spotiplayer-app   # app
```

Both use the system TLS stack. To build without OpenSSL, add
`--no-default-features --features rustls`.

Works on Windows (MSVC, schannel) and Linux (OpenSSL via native-tls; the
system needs `libssl-dev` and `pkg-config`, and `libasound2-dev` for the app). The librespot fork is vendored
under `vendor/`, so a fresh clone builds as-is; the fork's `build.rs` wants a
git worktree and falls back to defaults with a warning otherwise.

The app needs a C++ compiler for OpenH264, which decodes Canvas videos, and uses
`nasm` if there is one, which makes it faster.

At runtime the Windows program needs nothing extra (schannel is built in); the
Linux one uses the system TLS library (`libssl3`), which ships with most
distributions — the AppImage carries its own.

To make a release, raise the version in `Cargo.toml`, adjust `release-notes.md`,
build the files (`cargo build --release`, `linux/build-appimage.sh`,
`android/build.sh`) and add them to a new release with the tag `v<version>`.
The APK is signed with the keystore at the path in
`ANDROID_KEYSTORE`, in the format of the Android debug key (alias
`androiddebugkey`, password `android`). Keep a copy of it; without the same key,
updates cannot be installed over older versions.

## Before a commit

```sh
cargo fmt
cargo clippy --all-targets
cargo test --workspace
```

`spotiplayer-app --demo` runs the app with made-up music, without an account
or network. Never commit tokens, keys, or music.

## Website

`docs/` is the website, plain files without a build step. To put it online, start the
job `pages` by hand under *Build > Pipelines*; *Deploy > Pages* has its address.
The address of the downloads is at the top of `docs/site.js`. To look at it
here, run `python3 -m http.server -d docs`.

## Further reading

- [Design](notes/design.md)
- [The apps](notes/apps.md)
- [Command line and downloads](notes/downloads.md)
