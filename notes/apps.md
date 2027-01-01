# The apps

`spotiplayer-app` is a single executable for Windows and Linux that does not
need the CLI. Pasted links open as pages with their track list and are kept in
the library, also after a restart. *Check for new tracks* looks through all
playlists, artists and podcasts in it and downloads what is new, if something of
them was downloaded before. On Android, links can be shared to the app from Spotify. It shows the progress of every track, can stop
and retry downloads, remembers its settings and writes title, artist, album, track
number and cover into the files. It shares the sign-in with the CLI.

Ctrl+K opens a box that jumps to any page or anything in the library (`gui/src/jump.rs`); Ctrl+F
is the search.

The app runs once. `spotiplayer-app <link>` opens a link in the one that
runs. *Open Spotify links here* in the settings makes it the app for `spotify:`
links and gives them back when turned off. Media keys and the controls of the
system work through MPRIS on Linux and SMTC on Windows.

Closing the window leaves the app running with an icon next to the clock, or as a
minimized window where the desktop has no such place. *Quit* in the menu of the icon
or Ctrl+Q ends it. *Keep running when closed* in the settings turns this off.

*Start with computer* is off at first. The system keeps it: an entry in
`~/.config/autostart` on Linux, a value below `Run` in the registry on Windows.

`linux/build-appimage.sh` packs it into a single AppImage for Linux.

`spotiplayer-app --demo` runs the app with made-up music and without an
account or network.

F11 shows the player on the whole screen. As there is no graphics card in use, the
visualizer makes its pictures as large as the screen in its own thread
(`gui/src/screen.rs`), so the window only has to copy them.

The app also plays music. `vendor/i-slint-core` is Slint's core with two
fixes for quick swipes; its `CHANGES.md` has the details.

`cargo run -p spotiplayer-app --example screenshots -- <dir>` renders all
pages with sample data.

The UI uses [Slint](https://slint.dev) under its royalty-free license (which
requires the attribution shown in Settings and About), the Figtree font (OFL) and Lucide
icons (ISC).

The AppImage adds itself to the application menu when started
(`~/.local/share/applications`), as taskbars take the icon from there.

## YouTube Music

Takes the place of Spotify for people without Premium (`core/src/youtube.rs`): *Use
without an account* at the first start, or *Use without Spotify* in the settings.
Search, artists, albums, podcasts, playlists and downloads work. Lyrics come from LRCLIB. Canvas,
credits, radio, Jam, Blend, friends, pins and other devices only work with Spotify, so
they are greyed out (`ONLY_SPOTIFY` in `gui/src/menu.rs`, `YouTube.alone` in the
interface). There are no audiobooks, but many are there as albums.

Liked songs, what somebody follows or saved, own playlists and their folders are kept in
`local.json` next to `tokens.json`, and covers in `local-covers` (`core/src/shelf.rs`).
Once somebody logs in to Spotify, YouTube Music is gone from the whole app, and all of
this moves there: each song is searched for, with a pause in between, and has to have
the same title, artist and about the same length. After an error or a restart, it goes
on where it was. What Spotify does not have is named at the end; so are podcasts, which
its search does not find. Downloaded files stay on the disk, but leave the app.

There is no signing in to YouTube, as that would need the cookies of the whole Google
account. Instead, *+ > Link* opens playlists, albums, artists and songs by their link. A
saved playlist stays as it is on YouTube until it moves to Spotify, where it becomes an
own one. Private playlists cannot be opened, but unlisted ones can.

Songs come as AAC with 128 kbit/s. Each is loaded completely before it plays, the next
one ahead of time, and the last 20 are kept in the cache. Google documents none of this:
if it stops to work, `cargo test -p spotiplayer-core youtube -- --ignored` shows where.
A daily check on the developers' server runs these tests (`tools/check-youtube.sh`) and
sends a notification when they fail and again when they pass.

## Chromecast and network players

The menu for devices also shows Chromecast devices and players that speak DLNA (UPnP).
The code is in `player/src/cast*`; in the engine it takes the place of the speaker, so
queue, repeat and statistics work as always. Effects, crossfade, mixes and the
visualizer need the sound here and do not apply.

- Only music from YouTube Music and the user's own files is cast, never anything from
  Spotify, streamed or downloaded. `core/src/casting.rs` decides by the address and
  `Offer::new` in `player/src/cast/serve.rs` is the only way to hand out a file. It ignores
  downloads, and files in the folder for downloads do not count as the user's own. The
  queue skips such songs with a message.
- The device loads the song from a small server in the app. It runs only while casting, at
  the address in the local network, and knows the current and the next song under random
  paths. These addresses do not go into logs.
- Devices are looked for (mDNS and SSDP) while the menu is open.
- Chromecasts have certificates that nobody vouches for, so they are not checked.
- `player/src/cast/tests.rs` has pretended devices on localhost.

## Android

`android/build.sh` builds the same app as an APK for 64-bit ARM phones with
Android 10 or newer. It needs `ANDROID_HOME`, `ANDROID_NDK_HOME` (NDK r30 or
newer), Gradle and the Rust target `aarch64-linux-android`.

On Android the app is a player for the whole library of the account: Home, Search,
Your Library, artists and podcasts, a queue, lyrics, a sleep timer, changes to
playlists, and Spotify Connect to move the music to other devices. Downloaded
tracks play from their files. Streamed music is kept in a cache, whose size can
be chosen in Settings.

The words of the lyrics fill up as they are sung. Spotify only sends when lines
begin. The times of words come from [LRCLIB](https://lrclib.net), which gets the title
and the artist of the song when its lyrics are in sight. They are laid over the lines
of Spotify; lines that do not fit, and songs that nobody timed there, are estimated
from their syllables. The delay of the sound output is taken into account. Songs
without lyrics at Spotify are looked up at LRCLIB as well, with album and length.
Answers are kept for a month.

Playlists may contain files of the user, of which Spotify only keeps the tags. They
play from the folder under *Local files* in the settings, if title, artist and
length (give or take two seconds) match. A file without a title goes by its name.

Settings also has fonts (your own `.ttf` and `.otf` files, too), colors and haptic
feedback. The debug mode there, or five taps on the version, shows frame rate,
memory and processor load on top of every page. A tap on that tells all about the
song, its lyrics and its canvas, without anything secret, and copies it.

New in 2.1: crossfade and an equalizer, a widget, folders and covers of
playlists, playlists that stay offline by themselves, songs and artists that never
play, your own listening statistics, lossless streaming, pinned
playlists, private sessions, shared playlists and Blend, credits, profiles and
friends, Canvas, audiobooks, and Jam as an experiment. Lists that were
opened before are kept, so they are there at once and also without a connection.
Songs show their tempo and playlists can be sorted by it, Smart Shuffle mixes
songs that fit into a playlist, and settings and statistics can be saved in a file.

Several devices in one Wi-Fi can play in time: choose *Play in time with other
devices* in the menu for devices, *Let others play along* on the one that plays,
and join it on the others. The devices talk on port 47831 (TCP and UDP) and only
while this is on. If one is heard too late, such as with headphones on Bluetooth,
the same menu moves it in steps of 10 ms.

*Let guests vote* in the Jam shows a code. Whoever scans it gets a page of the website
(`docs/vote.html`), votes on what comes next and suggests songs, from any network and
without an account. Page and app (`core/src/party.rs`) reach each other over Supabase
Realtime: guests speak on `votes:<key>`, which only the app hears, and the app answers on
`party:<key>`. The key is new each time and cannot be guessed. The database keeps nothing
of it, and nothing is open unless the voting is on. One browser has one vote for each
song. If the website moves, `PAGE` in `party.rs` has to follow.
Spotify is asked for at most one search a second, and answers are kept.

For Android Auto, allow *Unknown sources* in its developer settings, as the app is
not from the Play Store. If the app was closed, the car may ask to open it on the
phone once.

Files go to `Music/spotidownloader` unless another folder is chosen in Settings.
A notification keeps sign-in and downloads running in the background.

The APKs from releases all have the same signature. Any other build is signed with
the debug key of the machine that built it; to switch between them, uninstall the
old app first.

## Sign-in

The first run opens a browser for OAuth Authorization Code + PKCE (spotifast's
playback client, `streaming` scope). Tokens are cached in
`%APPDATA%\spotidownloader\tokens.sealed` (`~/spotidownloader/tokens.sealed` on
Linux) and refreshed automatically; use
`--login` to sign in again from scratch. App and CLI take turns with a lock file, so only
one of them renews a token.

`core/src/vault.rs` seals this file, the session of the account (`cloud.sealed`) and the
keys of paired devices (`partners.sealed`). `Secret::new(path)` is all that something new
needs. librespot stores no sign-in.

- Linux: the Secret Service keeps a random key, the files are encrypted with it.
- Windows: DPAPI. Android: an AES key in the Keystore that cannot be exported (`Keys.java`).
- Without any of them there is a plain file (`.json`) that only the user can read, and one
  line in the log. It moves as soon as sealing works, and is removed only after the sealed
  one was read back. If both are there, the plain one is newer.
- A locked keyring is an error, not a sign-out: nothing is overwritten or removed. The
  system asks to unlock it once per start, and nobody waits longer than 30 seconds for it.
- If the key is gone for good, the user has to sign in again. Versions before this one
  cannot read sealed files either.
- The demo and tests use plain files and never touch the keyring.

## Updates

`gui/src/update.rs` asks for the latest release 8 seconds after the start and every hour, on
phones also when the user comes back, and sends nothing but the question. "Later" lasts a day.
It asks GitHub first, by the number of the repository, which stays the same when it is renamed
and which nobody else can take over. If that gives no answer, such as when the repository is
gone, it asks GitLab. Files come from the same two places in the same order.

- Windows and the AppImage: the file is fetched next to the program, takes its place and
  starts. Windows keeps the old one as `.old` until the next start.
- Android: the system installs the APK, asks the user, and refuses one with another key. The
  first time it wants to know whether the app may install anything.
- Programs that somebody built themselves open the page of the release.

Files have to keep their names in the release and, at GitLab, lie in the package `spotiplayer`
with the number of the version. The release has to be published last. The popup shows the points below
the first `##` of its notes, up to the first colon or full stop.

## ListenBrainz

Off until the user pastes their token under Account. `core/src/listenbrainz.rs` has
the rules and the API, `gui/src/scrobble.rs` the thread that sends. A song counts after
half of it or 4 minutes of heard time; podcasts, episodes, audiobooks and audio dramas
never do, and nothing does in a private session or on another device. What could not be
sent waits in `scrobbles.json` (at most 2000). The token is in `listenbrainz.json`,
neither synced nor in backups nor logged; removing it also empties the queue.
