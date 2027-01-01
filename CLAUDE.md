# Notes for Claude

- User interface, code, comments and commit messages are in English.
- The app was called spotidownloader before. What installed apps depend on keeps that
  name: the app ID `app.spotidownloader`, the folders for settings and music, `APP_ID`
  on desktops and the mark in backups. With another ID or signing key, Android would
  not install updates over the app.
- Spotify Premium only. Nothing that gets around ads, Premium or blocks of Spotify.
  Ask Spotify for little: bundle, cache, wait when it says so.
- Without Spotify, music comes from YouTube Music (`core/src/youtube.rs`). Its addresses
  (`spotify:yt-…`) never go to Spotify.
- Never commit or log tokens, keys, music, or personal data such as names, e-mail
  addresses and paths of a user's computer. This repository is public.
- The interface does not explain what is obvious.

## Where things are

`core/` sign-in, metadata, downloads, Connect; `player/` queue and playback; `gui/` the
Slint app for all systems (`src/platform/` has what differs); `cli/`; `android/`;
`docs/` the website; `notes/` how things work; `supabase/` the tables behind the
account, `tools/metrics.html` numbers for the developers.

In `gui/src`, `lib.rs` starts everything, `controller.rs` holds what all share,
`callbacks.rs` ties settings and downloads to the window. Folders are topics:
`pages/`, `library/`, `playback/`, `worker/` (background tasks), `cloud/` (account and
syncing, see `notes/account.md`). New data that the user would miss on another device
gets a slot in `cloud/slots.rs`.
`vendor/` holds changed copies of librespot and Slint's core.

Phones and desktops share the same pages. Nothing is built twice.

## Checks

```sh
cargo fmt -p spotiplayer-app -p spotiplayer-core -p spotiplayer-player
cargo clippy --all-targets -p spotiplayer-app -p spotiplayer-core -p spotiplayer-player
CARGO_PROFILE_TEST_OPT_LEVEL=1 cargo test --workspace
```

Unoptimized, `never_flashes` in `gui/src/visuals.rs` takes minutes. It protects people
who are sensitive to flashing light: never loosen or skip it.

`spotiplayer-app --demo` shows the app with made-up music, without an account. It is
also the way to look at changes. The programs for Android and Linux are built with
`--no-default-features --features rustls`, so try network code with these, too.

## GitHub and GitLab

Code goes to https://github.com/devLSteam/spotiplayer. From there
`.github/workflows/mirror.yml` copies every push and release to GitLab, so do not push to
GitLab by hand. `import.yml`, started by hand, gets releases that only GitLab has. Both run
`tools/mirror.sh`. Merge with a push, not on the website, which may put the e-mail address of
the account into the commit.

## Release

With the version and the news on main (step 2), start `.github/workflows/release.yml` on
GitHub. It checks, builds everything at once, releases and copies that to GitLab. A pull
request that changes this file only tries the builds.

By hand, if GitHub is not available:

1. Finish all checks first. A release build takes about 5 GB of memory and more than
   10 minutes per system, so do not run it next to the tests.
2. Raise the version in `Cargo.toml`, let Cargo adjust `Cargo.lock`, and put the news on
   top of `release-notes.md`. A build to try out never has the number of a coming
   release, or it will not notice the update.
3. Commit and push, then build all files from exactly this commit: `android/build.sh`
   (with `ANDROID_KEYSTORE`), `linux/build-appimage.sh` and
   `cargo build --release` with `-p spotiplayer` and `-p spotiplayer-app`.
4. Check the APK with `apksigner verify --print-certs`. The SHA-256 of the certificate is
   `5a810a118dfc2a491bf762207953a09cebbaeba82e9ff3abd261c22cd26b29bf`; with any other,
   nobody can update.
5. Upload the files to the package registry (`packages/generic/spotiplayer/<version>/`)
   and create the release `v<version>` with a link to each. App and website find them by
   these names: `spotiplayer-android-arm64.apk`, `spotiplayer-app-windows-x64.exe`,
   `spotiplayer-windows-x64.exe`, `spotiplayer-x86_64.AppImage`, `spotiplayer-linux-x64`.
   The app shows the lines of the description that begin with `- `.
6. Download the files again and compare them.

## Website

`docs/` is at https://spotiplayer.pages.dev, on Cloudflare Pages (project
`spotiplayer`, branch `main`). A push does not deploy it; upload the folder:
`npx wrangler pages deploy docs --project-name spotiplayer --branch main`.

- `vote.html` and `vote.js` are the page where guests vote. App and page talk over
  Supabase Realtime (`core/src/party.rs`, `core/src/realtime.rs`); change both together.
- No screenshots of the app, no Spotify logo or artwork, no sentences that describe, no
  3D sound, nothing about downloads as a selling point. The grain stands still and
  nothing flickers.

## Supabase

Only the publishable key is in the app and on the website. Secret and service keys never
get into the repository, the app or a log. Changes to the tables go to `supabase/`, too.
