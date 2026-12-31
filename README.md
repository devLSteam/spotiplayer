<p align="center"><img src="gui/ui/icons/app.svg" width="96" alt=""></p>
<h1 align="center">spotiplayer</h1>
<p align="center">A player and downloader for Spotify Premium on Android, Windows and Linux.</p>

![The app on a computer](notes/img/desktop.webp)

<p align="center">
  <img src="notes/img/home.webp" width="19%" alt="Home">
  <img src="notes/img/player.webp" width="19%" alt="Player">
  <img src="notes/img/lyrics.webp" width="19%" alt="Lyrics">
  <img src="notes/img/downloads.webp" width="19%" alt="Downloads">
  <img src="notes/img/listening.webp" width="19%" alt="Your listening">
</p>

## Features

- **Downloads** of songs, albums, playlists, artists, podcasts and liked songs, as
  Spotify streams them (Ogg, MP3 or FLAC), with cover, tags and lyrics
- **Player** for the whole library, with queue, lyrics, visualizer, crossfade, equalizer,
  Smart Shuffle, sleep timer and lossless streaming
- **Sound** studio with slowed, nightcore and reverb, and 3D sound for headphones
- **Audio dramas** that remember their place
- **Together** with Spotify Connect, Jam (experimental) and devices that play in time
- **Notes** with a line and a song that friends see for a day
- **Chats** with songs, reactions, comments on moments of a song, a song of the day and a weekly comparison with friends
- **Voting** on the next song in the browser of any phone, without an account
- **DJ desk** for this device or, from the phone, for the computer
- **Account** (optional) that keeps devices the same and lets the computer download for the phone
- **Statistics** of what you hear that stay on the device
- **Android** widgets and Android Auto

## Install

Get the file for your system from the [releases](https://gitlab.com/lsdevteam/spotiplayer/-/releases). Spotify needs
Premium; without it, the app plays music from YouTube Music.

| System | App | Command line |
|---|---|---|
| Android 10+ (arm64) | `spotiplayer-android-arm64.apk` | |
| Windows x64 | `spotiplayer-app-windows-x64.exe` | `spotiplayer-windows-x64.exe` |
| Linux x64 (glibc 2.39+) | `spotiplayer-x86_64.AppImage` | `spotiplayer-linux-x64` |

## Build

```sh
cargo build --release -p spotiplayer-app   # app
cargo build --release                          # command line
```

[CONTRIBUTING.md](CONTRIBUTING.md) has what is needed for it, Android and releases.

## Structure

| Folder | |
|---|---|
| `core/` | Sign-in, metadata, downloads, library, Spotify Connect |
| `player/` | Queue and playback |
| `gui/` | The app, made with Slint |
| `cli/` | The command line program |
| `android/`, `linux/` | Packaging |
| `docs/` | The website, <https://spotiplayer.pages.dev> |
| `supabase/` | Tables and functions behind the account and the usage statistics |
| `tools/` | `metrics.html`: numbers for the developers |
| `notes/` | How things work |
| `vendor/` | Changed copies of librespot and Slint's core |

## Good to know

Once a day, the app reports which of its features are used, without saying by whom or what
is played, and at which place in its code it failed. It says so at the first start, and Settings > About turns it off.
Details are in [notes/usage.md](notes/usage.md).

Not made or endorsed by Spotify. Its terms do not allow saving music as files, and many
downloads in a short time can get an account limited or blocked.

Built on [librespot](https://github.com/librespot-org/librespot) (MIT),
[Slint](https://slint.dev) (royalty-free license), Figtree (OFL) and Lucide (ISC).

## License

[MIT](LICENSE). What it is built on keeps its own licenses.
