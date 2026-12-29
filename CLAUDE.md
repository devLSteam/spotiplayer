# Notes for Claude

- User interface, code, comments and commit messages are in English.
- The app was called spotidownloader before. What installed apps depend on keeps that
  name: the app ID `app.spotidownloader`, the folders for settings and music, `APP_ID`
  on desktops and the mark in backups. With another ID or signing key, Android would
  not install updates over the app.
- Spotify Premium only. Nothing that gets around ads, Premium or blocks. Ask
  Spotify for little: bundle, cache, wait when it says so.
- Never commit or log tokens, keys, music, or personal data such as names, e-mail
  addresses and paths of a user's computer.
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
cargo test --workspace
```

`spotiplayer-app --demo` shows the app with made-up music, without an account.
