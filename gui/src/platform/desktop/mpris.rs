//! Shows what plays on the desktop of Linux and takes its media keys, see
//! <https://specifications.freedesktop.org/mpris-spec/latest/>.

use std::collections::HashMap;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{fdo, interface};

use super::super::{NowPlaying, Remote};

const NAME: &str = "org.mpris.MediaPlayer2.spotidownloader";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// Smaller jumps are not worth telling.
const JUMP_MS: u32 = 1000;

/// Shows each state until there are no more. Blocking.
pub fn run(states: Receiver<Option<NowPlaying>>, command: fn(Remote)) {
    if let Err(e) = zbus::block_on(serve(states, command)) {
        log::warn!("no media keys: {e}");
    }
}

async fn serve(states: Receiver<Option<NowPlaying>>, command: fn(Remote)) -> zbus::Result<()> {
    let connection = zbus::connection::Builder::session()?
        .serve_at(PATH, App)?
        .serve_at(PATH, Player::new(command))?
        .build()
        .await?;
    // Another one may run, such as the demo.
    let flags = fdo::RequestNameFlags::DoNotQueue.into();
    if connection
        .request_name_with_flags(NAME, flags)
        .await
        .is_err()
    {
        let name = format!("{NAME}.instance{}", std::process::id());
        connection.request_name(name).await?;
    }
    let player = connection
        .object_server()
        .interface::<_, Player>(PATH)
        .await?;
    // The connection has a thread of its own, so this one may wait.
    for now in states {
        let (changed, jump) = player.get_mut().await.change(now);
        let emitter = player.signal_emitter();
        if !changed.is_empty() {
            let name = PLAYER.try_into()?;
            fdo::Properties::properties_changed(emitter, name, changed, Default::default()).await?;
        }
        if let Some(position) = jump {
            Player::seeked(emitter, position).await?;
        }
    }
    Ok(())
}

struct App;

#[interface(name = "org.mpris.MediaPlayer2")]
impl App {
    fn raise(&self) {
        let _ = slint::invoke_from_event_loop(super::raise);
    }

    fn quit(&self) {
        let _ = slint::quit_event_loop();
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> &str {
        "spotidownloader"
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        super::APP_ID
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<&str> {
        vec!["spotify"]
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<&str> {
        Vec::new()
    }
}

struct Player {
    now: Option<NowPlaying>,
    /// When the position was as it says.
    since: Instant,
    /// Tells songs apart, also the same one played again.
    track: u32,
    command: fn(Remote),
}

fn micros(ms: u32) -> i64 {
    i64::from(ms) * 1000
}

fn millis(micros: i64) -> u32 {
    (micros / 1000).clamp(0, u32::MAX.into()) as u32
}

impl Player {
    fn new(command: fn(Remote)) -> Self {
        Self {
            now: None,
            since: Instant::now(),
            track: 0,
            command,
        }
    }

    fn position_ms(&self) -> u32 {
        let Some(now) = &self.now else { return 0 };
        if !now.playing {
            return now.position_ms;
        }
        let passed = self.since.elapsed().as_millis() as u32;
        let end = now.duration_ms.max(now.position_ms);
        now.position_ms.saturating_add(passed).min(end)
    }

    fn track_path(&self) -> ObjectPath<'static> {
        let path = format!("/org/mpris/MediaPlayer2/Track/{}", self.track);
        ObjectPath::try_from(path).expect("only letters, digits and slashes")
    }

    fn status(&self) -> &'static str {
        match &self.now {
            Some(now) if now.playing => "Playing",
            Some(_) => "Paused",
            None => "Stopped",
        }
    }

    fn data(&self) -> HashMap<&'static str, Value<'static>> {
        let mut data = HashMap::new();
        let Some(now) = &self.now else { return data };
        data.insert("mpris:trackid", self.track_path().into());
        data.insert("xesam:title", now.title.clone().into());
        data.insert("xesam:artist", vec![now.artist.clone()].into());
        if !now.album.is_empty() {
            data.insert("xesam:album", now.album.clone().into());
        }
        if now.duration_ms > 0 {
            data.insert("mpris:length", micros(now.duration_ms).into());
        }
        let cover = now.cover.as_ref();
        if let Some(url) = cover.and_then(|file| url::Url::from_file_path(file).ok()) {
            data.insert("mpris:artUrl", String::from(url).into());
        }
        data
    }

    /// All that is told when it changes.
    fn properties(&self) -> HashMap<&'static str, Value<'static>> {
        let there = self.now.is_some();
        HashMap::from([
            ("PlaybackStatus", self.status().into()),
            ("Metadata", self.data().into()),
            ("CanGoNext", there.into()),
            ("CanGoPrevious", there.into()),
            ("CanPlay", there.into()),
            ("CanPause", there.into()),
            ("CanSeek", self.can_seek().into()),
        ])
    }

    /// Returns what is new, and the position if that jumped.
    fn change(
        &mut self,
        now: Option<NowPlaying>,
    ) -> (HashMap<&'static str, Value<'static>>, Option<i64>) {
        let (old, mut expected) = (self.properties(), self.position_ms());
        let song = |now: &Option<NowPlaying>| {
            let now = now.as_ref()?;
            Some((now.title.clone(), now.artist.clone(), now.album.clone()))
        };
        if song(&self.now) != song(&now) {
            self.track = self.track.wrapping_add(1);
            expected = 0;
        }
        self.now = now;
        self.since = Instant::now();
        let mut new = self.properties();
        new.retain(|name, value| old.get(name) != Some(value));
        let position = self.position_ms();
        let jumped = self.now.is_some() && position.abs_diff(expected) > JUMP_MS;
        (new, jumped.then(|| micros(position)))
    }

    fn send(&self, command: Remote) {
        if self.now.is_some() {
            (self.command)(command);
        }
    }

    fn duration_ms(&self) -> u32 {
        self.now.as_ref().map_or(0, |now| now.duration_ms)
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn next(&self) {
        self.send(Remote::Next);
    }

    fn previous(&self) {
        self.send(Remote::Previous);
    }

    fn play(&self) {
        self.send(Remote::Play);
    }

    fn pause(&self) {
        self.send(Remote::Pause);
    }

    fn stop(&self) {
        self.send(Remote::Pause);
    }

    fn play_pause(&self) {
        let playing = self.now.as_ref().is_some_and(|now| now.playing);
        self.send(if playing { Remote::Pause } else { Remote::Play });
    }

    /// By so many microseconds. Past the end is the next song.
    fn seek(&self, offset: i64) {
        let to = micros(self.position_ms()).saturating_add(offset);
        if self.can_seek() && to > micros(self.duration_ms()) {
            self.send(Remote::Next);
        } else {
            self.send(Remote::Seek(millis(to)));
        }
    }

    fn set_position(&self, track: ObjectPath<'_>, position: i64) {
        let within = (0..=micros(self.duration_ms())).contains(&position);
        // The song may have ended in the meantime.
        if within && track == self.track_path() {
            self.send(Remote::Seek(millis(position)));
        }
    }

    fn open_uri(&self, uri: String) {
        super::received(uri);
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        self.status()
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let owned = |(name, value): (&str, Value<'static>)| {
            Some((name.to_string(), OwnedValue::try_from(value).ok()?))
        };
        self.data().into_iter().filter_map(owned).collect()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(self.position_ms())
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.now.is_some()
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.now.is_some()
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.now.is_some()
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.now.is_some()
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.duration_ms() > 0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_only_what_changed() {
        let mut player = Player::new(|_| {});
        let song = NowPlaying {
            title: "Song".into(),
            artist: "Somebody".into(),
            album: String::new(),
            duration_ms: 200_000,
            position_ms: 0,
            playing: true,
            cover: None,
        };
        let names = |changed: HashMap<&'static str, Value>| {
            let mut names: Vec<_> = changed.into_keys().collect();
            names.sort();
            names
        };
        let (changed, jump) = player.change(Some(song.clone()));
        assert_eq!((changed.len(), jump), (7, None));
        let (changed, jump) = player.change(Some(song.clone()));
        assert_eq!((changed.len(), jump), (0, None));

        let paused = NowPlaying {
            playing: false,
            position_ms: 90_000,
            ..song.clone()
        };
        let (changed, jump) = player.change(Some(paused));
        assert_eq!(names(changed), ["PlaybackStatus"]);
        assert_eq!(jump, Some(90_000_000));

        let track = player.track;
        let covered = NowPlaying {
            cover: Some("/tmp/a b.jpg".into()),
            playing: false,
            position_ms: 90_000,
            ..song
        };
        let (changed, jump) = player.change(Some(covered));
        assert_eq!((names(changed), jump), (vec!["Metadata"], None));
        assert_eq!(player.track, track);
        let url = Value::from("file:///tmp/a%20b.jpg");
        assert_eq!(player.data()["mpris:artUrl"], url);

        let (changed, _) = player.change(None);
        assert_eq!(changed["PlaybackStatus"], Value::from("Stopped"));
    }
}
