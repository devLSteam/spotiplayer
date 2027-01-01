# Command line and downloads

## Usage

```powershell
spotiplayer [options] <spotify-uri>...

  -o, --output <dir>   where to save files (default: ./downloads)
  -f, --format <fmt>   best | ogg | mp3 | flac (default: best)
  -q, --quality <q>    best | 320 | 160 | 96: highest kbit/s, not for flac (default: best)
  -l, --login          force a fresh browser sign-in
  -n, --limit <n>      stop after n tracks per playlist/album (default: all)
  -d, --delay          pause a random 3-5 seconds between tracks (be nice to Spotify)
  -p, --pattern <p>    folders and file names, e.g. "{artist}/{album}/{number} {title}"
                       also: {album_artist} {collection} {disc}
  -a, --again          download tracks again that are already there
      --no-lyrics      do not save lyrics
      --no-m3u         do not write a playlist file for playlists
  -v, --verbose        verbose logging
```

Examples:

```powershell
spotiplayer spotify:track:2Fxmhks0bxGSBdJ94vMwNU
spotiplayer -f flac -o music spotify:playlist:37i9dQZF1DXcBWIGoYBM5M
spotiplayer spotify:album:2noRn2Aes5aoNVsU6iWThc
```

Both native `spotify:type:id` URIs and `open.spotify.com` links (including
`/intl-de/`, `/user/.../playlist/...` and `/embed/...` variants) are accepted;
link-style inputs are converted to native URIs before parsing. Tracks, albums,
playlists, artists (all albums and singles), podcasts (`show`), episodes and the
Liked Songs (`spotify:collection:tracks`) work.

Tracks and episodes are saved as `<Artist> - <Title>.<ext>` in the output
directory. Playlists and albums get a subdirectory named after them; album
tracks are prefixed with their track number. The albums of an artist are below a
folder for the artist. Unavailable tracks are retried
via their alternatives (the same fallback the player uses) and skipped with a
message otherwise.

Title, artist, album, album artist, track number, year, ISRC and the cover art
are written into every file, and the genre if Spotify sends one. Albums also get the cover art saved as `cover.jpg` or
`cover.png` next to the audio, for players that look for an image in the
folder. The cover file is written once per album and kept as it is. On Android
this needs a folder chosen in Settings, as apps may only create audio files in
the shared `Music` folder.

Tracks whose file is already there are skipped, so running a playlist again only
fetches what is new. A file counts as the same track if name, format and length
match; the quality is not compared (`-a` downloads anyway).

A song that is in several lists, such as an album and the Liked Songs, is only
downloaded once by the apps. The other lists use the file of the first, in its
folder, if it still exists and has the format from the settings. Turning off
*Skip existing tracks* downloads it for each list.

Playlists also get a `.m3u8` file with the tracks in their order. Lyrics, if
Spotify or [LRCLIB](https://lrclib.net) has any, are written into the tags, and time-synced ones also into a
`.lrc` file next to the audio. On Android both files need a chosen folder, too.

A pattern (`-p`, or *Folders and file names* in the apps) replaces the names
above. `/` separates folders; the file name must contain `{title}`. With a
pattern, the playlist file is saved directly in the output directory.

The apps can open the folder of a collection, tell when all downloads are
finished, and warn if the free space will probably not suffice. On Android they
can wait for Wi-Fi.

The fetch layer's default 8-second wait for a CDN range was too tight and
showed up as `Deadline expired before operation could complete { wait timeout
exceeded }`. The tool now allows 30 seconds per range (down from the 60 of
1.3.x — longer waits only hide dead connections) and retries a failed
download up to 3 times with a short backoff.

Unfinished downloads are kept in the folder `.spotidownloader` of the output
directory, and go on there the next time. After a week they are removed.

### Going easy on Spotify

Many downloads in a short time can get an account limited or blocked, and
nothing here can rule that out. The apps pause 3-5 seconds between tracks, or as
long as the settings say (`-d`
on the command line), ask for the details of 50 tracks at once, and do not ask
at all for tracks they know to be there. When Spotify answers that there were
too many requests, the apps wait 2, 5 and then 15 minutes and stop after that;
the command line program stops right away. They also stop when Spotify sends no
key for three tracks in a row.

## How it works

Where the audio is decrypted:

- `librespot-audio/src/decrypt.rs` — `AudioDecrypt::new(key, reader)` wraps any
  reader in AES-128-CTR (fixed IV); `None` key passes the file through
  unencrypted, because some files are not encrypted.
- `librespot-core/src/audio_key.rs` — `AudioKeyManager::request(track, file)`
  fetches the per-track key over the session control channel.
- `librespot-audio/src/fetch/mod.rs` — `AudioFile::open` streams the encrypted
  file from the CDN.
- Spotify prefixes OGG Vorbis streams with a custom packet holding
  loudness-normalisation data; the real stream starts at byte `0xa7` (167).
  The player skips exactly that many bytes (`SPOTIFY_OGG_HEADER_END`), so this
  tool seeks past those bytes before writing. MP3 and FLAC start at byte 0.

Instead of feeding the decoder, the tool copies the decrypted bytes straight
into an output file.
