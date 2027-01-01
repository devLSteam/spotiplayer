//! Decides what happens when. Knows neither the network nor a clock, so all
//! of it can be tested: commands and news from the output go in, actions for
//! the output come out.

use serde::{Deserialize, Serialize};

use crate::queue::{Queue, Repeat};

/// After this much of a track, "previous" starts it over.
const RESTART_AFTER_MS: u32 = 3000;
/// Songs of the list before there is another suggestion.
const BETWEEN_SUGGESTIONS: usize = 3;
/// So many tracks in a row that cannot be played are no coincidence.
const MAX_FAILURES: u32 = 3;

/// Something to play.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub duration_ms: u32,
    /// The download, as the front end calls it. Plays without a network.
    pub file: Option<String>,
    /// Not from the list, but mixed into it.
    #[serde(default)]
    pub suggested: bool,
    /// Part of a story, which plays like an episode and not like a song.
    #[serde(default)]
    pub spoken: bool,
}

/// Where a list comes from, such as "Playlist" and its name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Context {
    pub uri: String,
    pub kind: String,
    pub title: String,
}

impl Context {
    /// Of a part of a song that is only heard in between, see [`Command::Clip`].
    fn clip() -> Self {
        Self {
            uri: "spotiplayer:clip".into(),
            ..Default::default()
        }
    }

    pub fn is_clip(&self) -> bool {
        self.uri == "spotiplayer:clip"
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Stopped,
    /// Going to play as soon as there is enough.
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Debug)]
pub enum Command {
    /// Plays a list, from the given item or from anywhere.
    Open {
        context: Context,
        items: Vec<Item>,
        start: Option<usize>,
        /// Where to go on in the first one.
        position_ms: u32,
    },
    /// As [`Command::Open`], but waits for the user, such as after a restart.
    Restore {
        context: Context,
        items: Vec<Item>,
        start: usize,
        position_ms: u32,
    },
    Play,
    Pause,
    Toggle,
    Next,
    /// Starts the track over first if it already plays for a while.
    Previous,
    /// The track before, in any case.
    Back,
    Seek(u32),
    /// Forwards or backwards, for podcasts.
    Skip(i32),
    SetShuffle(bool),
    SetRepeat(Repeat),
    Enqueue(Vec<Item>),
    /// As [`Command::Enqueue`], but before everything else that comes.
    EnqueueNext(Vec<Item>),
    JumpTo(usize),
    RemoveNext(usize),
    MoveNext(usize, usize),
    /// Puts the tracks with these addresses in place of the first `among`
    /// that come next. The first `queued` of them play before the list.
    Arrange {
        next: Vec<String>,
        queued: usize,
        among: usize,
    },
    /// Mixes these into the list, in place of earlier suggestions.
    Suggest(Vec<Item>),
    /// Downloads that came or went: address and file.
    SetFile(String, Option<String>),
    /// The names of items that were only known by their address.
    Describe(Vec<Item>),
    /// Pause at the end of the current track.
    StopAfterTrack(bool),
    Stop,
    /// Plays this from a place in it. Everything else waits until
    /// [`Command::EndClip`] and then goes on where it was.
    Clip(Item, u32),
    EndClip,
}

/// What the output has to say, always about one track.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Playing(u32),
    Paused(u32),
    /// It got to the place it was sent to.
    Seeked(u32),
    /// It is time to get the next track.
    NearEnd,
    Ended,
    Unavailable,
    /// Spotify refuses to give out more keys for now.
    Refused,
    /// It must not be handed to other devices.
    Barred,
    /// The output is gone, with the reason.
    Broken(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Load {
        item: Item,
        play: bool,
        position_ms: u32,
        /// The user wants to hear this now, not after what is buffered.
        now: bool,
    },
    Preload(Item),
    Play,
    Pause,
    Stop,
    Seek(u32),
    /// Something to show has changed.
    Changed,
    /// What comes next has changed.
    QueueChanged,
    Error(String),
}

/// What waits while a clip plays.
struct Aside {
    queue: Queue<Item>,
    context: Context,
    position_ms: u32,
    played: bool,
    stop_after: bool,
}

#[derive(Default)]
pub struct Machine {
    aside: Option<Aside>,
    queue: Queue<Item>,
    context: Context,
    status: Status,
    /// When the output last said so.
    position_ms: u32,
    /// The output has the current item.
    loaded: bool,
    failures: u32,
    stop_after: bool,
    actions: Vec<Action>,
}

impl Machine {
    pub fn item(&self) -> Option<&Item> {
        self.queue.current()
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn position_ms(&self) -> u32 {
        self.position_ms
    }

    pub fn queue(&self) -> &Queue<Item> {
        &self.queue
    }

    pub fn stops_after_track(&self) -> bool {
        self.stop_after
    }

    /// What plays when this track is over, if anything does.
    pub fn follows(&self) -> Option<&Item> {
        self.queue.peek().filter(|_| !self.stop_after)
    }

    fn wants_sound(&self) -> bool {
        matches!(self.status, Status::Loading | Status::Playing)
    }

    /// `position_ms` is where the output is right now.
    pub fn command(&mut self, command: Command, position_ms: u32) -> Vec<Action> {
        self.position_ms = position_ms;
        match &command {
            Command::Clip(..)
            | Command::EndClip
            | Command::Play
            | Command::Pause
            | Command::Toggle
            | Command::Seek(_)
            | Command::SetFile(..)
            | Command::Describe(_) => {}
            Command::Open { .. } | Command::Restore { .. } | Command::Stop => self.put_back(false),
            // All others are about what waits.
            _ => self.put_back(true),
        }
        match command {
            Command::Clip(item, from_ms) => {
                let played = self.wants_sound();
                if self.aside.is_none() {
                    self.aside = Some(Aside {
                        queue: std::mem::take(&mut self.queue),
                        context: std::mem::take(&mut self.context),
                        position_ms,
                        played,
                        stop_after: std::mem::take(&mut self.stop_after),
                    });
                }
                self.queue = Queue::default();
                self.queue.open(vec![item], Some(0));
                self.context = Context::clip();
                self.failures = 0;
                self.load(true, from_ms, true);
                self.actions.push(Action::QueueChanged);
            }
            Command::EndClip => self.put_back(true),
            Command::Open {
                context,
                items,
                start,
                position_ms,
            } => {
                if items.is_empty() {
                    return Vec::new();
                }
                self.context = context;
                self.queue.open(items, start);
                self.failures = 0;
                self.load(true, position_ms, true);
                self.actions.push(Action::QueueChanged);
            }
            Command::Restore {
                context,
                items,
                start,
                position_ms,
            } => {
                if items.is_empty() {
                    return Vec::new();
                }
                self.context = context;
                self.queue.open(items, Some(start));
                self.status = Status::Paused;
                self.loaded = false;
                self.position_ms = position_ms;
                self.actions.extend([Action::Changed, Action::QueueChanged]);
            }
            Command::Play => self.play(),
            Command::Pause => self.pause(),
            Command::Toggle if self.wants_sound() => self.pause(),
            Command::Toggle => self.play(),
            Command::Next => {
                self.failures = 0;
                let play = self.wants_sound();
                if self.queue.advance(false).is_some() {
                    self.load(play, 0, true);
                    self.actions.push(Action::QueueChanged);
                } else {
                    self.finish();
                }
            }
            Command::Previous => {
                let play = self.wants_sound();
                if self.position_ms > RESTART_AFTER_MS {
                    self.seek(0);
                } else if self.queue.back().is_some() {
                    self.load(play, 0, true);
                    self.actions.push(Action::QueueChanged);
                }
            }
            Command::Back => {
                let play = self.wants_sound();
                if self.queue.back().is_some() {
                    self.load(play, 0, true);
                    self.actions.push(Action::QueueChanged);
                }
            }
            Command::Seek(position) => self.seek(position),
            Command::Skip(ms) => self.seek(self.position_ms.saturating_add_signed(ms)),
            Command::SetShuffle(shuffle) => {
                self.queue.set_shuffle(shuffle);
                self.next_changed();
            }
            Command::SetRepeat(repeat) => {
                self.queue.set_repeat(repeat);
                self.next_changed();
            }
            Command::Enqueue(items) => {
                let idle = self.item().is_none();
                items.into_iter().for_each(|item| self.queue.enqueue(item));
                if idle && self.queue.advance(false).is_some() {
                    self.load(true, 0, true);
                }
                self.next_changed();
            }
            Command::EnqueueNext(items) => {
                let idle = self.item().is_none();
                self.queue.enqueue_next(items);
                if idle && self.queue.advance(false).is_some() {
                    self.load(true, 0, true);
                }
                self.next_changed();
            }
            Command::JumpTo(index) => {
                if self.queue.jump(index).is_some() {
                    self.failures = 0;
                    self.load(true, 0, true);
                    self.actions.push(Action::QueueChanged);
                }
            }
            Command::Suggest(items) => {
                self.queue.leave_out(|item| item.suggested);
                self.queue.mix_in(items, BETWEEN_SUGGESTIONS);
                self.next_changed();
            }
            Command::RemoveNext(index) => {
                self.queue.remove(index);
                self.next_changed();
            }
            Command::MoveNext(from, to) => {
                self.queue.reorder(from, to);
                self.next_changed();
            }
            Command::Arrange {
                next,
                queued,
                among,
            } => {
                let known = |uri: String| {
                    let known = self.queue.upcoming().find(|item| item.uri == uri);
                    known.cloned().unwrap_or(Item {
                        uri,
                        ..Default::default()
                    })
                };
                let next = next.into_iter().map(known).collect();
                let same = |a: &Item, b: &Item| a.uri == b.uri;
                self.queue.arrange(next, queued, among, same);
                if self.item().is_none() && self.queue.advance(false).is_some() {
                    self.load(true, 0, true);
                }
                self.next_changed();
            }
            Command::SetFile(uri, file) => self.queue.for_each(|item| {
                if item.uri == uri {
                    item.file.clone_from(&file);
                }
            }),
            Command::Describe(known) => {
                self.queue.for_each(|item| {
                    if let Some(known) = known.iter().find(|known| known.uri == item.uri) {
                        *item = Item {
                            file: item.file.take(),
                            spoken: item.spoken,
                            ..known.clone()
                        };
                    }
                });
                self.next_changed();
            }
            Command::StopAfterTrack(stop) => {
                self.stop_after = stop;
                self.actions.push(Action::Changed);
            }
            Command::Stop => {
                self.status = Status::Stopped;
                self.queue = Queue::default();
                self.context = Context::default();
                self.position_ms = 0;
                self.loaded = false;
                self.actions
                    .extend([Action::Stop, Action::Changed, Action::QueueChanged]);
            }
        }
        std::mem::take(&mut self.actions)
    }

    /// The sound is at this place now, for whoever counts from there.
    pub fn moved(&mut self, position_ms: u32) -> Vec<Action> {
        self.position_ms = position_ms;
        vec![Action::Changed]
    }

    /// Loads the current item again if it is supposed to be loaded.
    pub fn reload(&mut self, position_ms: u32) -> Vec<Action> {
        if self.wants_sound() {
            self.load(true, position_ms, true);
        } else {
            // Loads again when the user goes on.
            self.loaded = false;
            self.actions.push(Action::Stop);
        }
        std::mem::take(&mut self.actions)
    }

    /// Takes what the output says about the track with this address. News
    /// about others come too late and do not matter any more.
    pub fn news(&mut self, uri: &str, news: News) -> Vec<Action> {
        if self.item().is_none_or(|item| item.uri != uri) || !self.loaded {
            return Vec::new();
        }
        match news {
            News::Playing(position) => {
                self.failures = 0;
                self.position_ms = position;
                // The user may have paused in the meantime.
                if self.wants_sound() {
                    self.status = Status::Playing;
                    self.actions.push(Action::Changed);
                }
            }
            News::Paused(position) => {
                self.position_ms = position;
                if !self.wants_sound() {
                    self.actions.push(Action::Changed);
                }
            }
            News::Seeked(position) => self.position_ms = position,
            News::NearEnd => {
                if !self.stop_after {
                    self.actions
                        .extend(self.queue.peek().cloned().map(Action::Preload));
                }
            }
            News::Ended if self.aside.is_some() => self.put_back(true),
            News::Ended => {
                let stop = std::mem::take(&mut self.stop_after);
                if self.queue.advance(true).is_some() {
                    self.load(!stop, 0, false);
                    self.actions.push(Action::QueueChanged);
                } else {
                    self.finish();
                }
            }
            News::Unavailable => {
                self.failures += 1;
                let title = self.item().map(|item| item.title.clone());
                let title = title.unwrap_or_default();
                if self.failures >= MAX_FAILURES || self.queue.peek().is_none() {
                    self.fail(format!("Cannot play {title}"));
                } else if self.queue.advance(false).is_some() {
                    self.actions.push(Action::Error(format!(
                        "Cannot play {title}, so it was skipped"
                    )));
                    let play = self.wants_sound();
                    self.load(play, 0, false);
                    self.actions.push(Action::QueueChanged);
                } else {
                    self.fail(format!("Cannot play {title}"));
                }
            }
            // Going on to the next track would only make it worse.
            News::Refused => {
                self.fail("Spotify wants a break. Try again in a few minutes.".into());
            }
            News::Broken(reason) => self.fail(reason),
            News::Barred => self.skip_barred(),
        }
        // A clip that cannot be played is over, too.
        if self.aside.is_some() && self.status == Status::Paused && !self.loaded {
            self.put_back(true);
        }
        std::mem::take(&mut self.actions)
    }

    /// Ends a clip, if there is one. What waited goes on if it played before
    /// and `play` allows it.
    fn put_back(&mut self, play: bool) {
        let Some(aside) = self.aside.take() else {
            return;
        };
        self.queue = aside.queue;
        self.context = aside.context;
        self.stop_after = aside.stop_after;
        self.failures = 0;
        if self.item().is_some() {
            self.load(play && aside.played, aside.position_ms, true);
        } else {
            self.status = Status::Stopped;
            self.loaded = false;
            self.position_ms = 0;
            self.actions.extend([Action::Stop, Action::Changed]);
        }
        self.actions.push(Action::QueueChanged);
    }

    /// Goes on to the next song that may be cast.
    fn skip_barred(&mut self) {
        let title = self.item().map(|item| item.title.clone());
        // With repeat it would go around forever.
        let most = self.queue.upcoming().count() + 1;
        for skipped in 1..=most {
            let ends = self.stop_after || self.queue.peek().is_none();
            if ends || self.queue.advance(false).is_none() {
                break;
            }
            if self.item().is_some_and(crate::cast::may) {
                let what = match skipped {
                    1 => format!("{} was", title.unwrap_or_default()),
                    _ => format!("{skipped} were"),
                };
                let reason = format!("Songs from Spotify cannot be cast, so {what} skipped");
                self.actions.push(Action::Error(reason));
                self.load(self.wants_sound(), 0, false);
                self.actions.push(Action::QueueChanged);
                return;
            }
        }
        self.fail("Songs from Spotify cannot be cast".into());
        self.actions.push(Action::QueueChanged);
    }

    /// The device that played is gone. Waits at this place for the user.
    pub fn left(&mut self, position_ms: u32) -> Vec<Action> {
        if self.item().is_some() {
            self.position_ms = position_ms;
            self.status = Status::Paused;
            self.loaded = false;
            self.actions.extend([Action::Stop, Action::Changed]);
        }
        std::mem::take(&mut self.actions)
    }

    fn load(&mut self, play: bool, position_ms: u32, now: bool) {
        let Some(item) = self.item().cloned() else {
            return;
        };
        self.position_ms = position_ms;
        if play {
            self.status = Status::Loading;
            self.loaded = true;
            self.actions.push(Action::Load {
                item,
                play,
                position_ms,
                now,
            });
        } else {
            // Nothing is asked of Spotify before it is needed.
            self.status = Status::Paused;
            self.loaded = false;
            self.actions.push(Action::Stop);
        }
        self.actions.push(Action::Changed);
    }

    fn play(&mut self) {
        if self.wants_sound() || self.item().is_none() {
            return;
        }
        self.failures = 0;
        if self.loaded {
            self.status = Status::Playing;
            self.actions.extend([Action::Play, Action::Changed]);
        } else {
            self.load(true, self.position_ms, true);
        }
    }

    fn pause(&mut self) {
        if self.wants_sound() {
            self.status = Status::Paused;
            self.actions.extend([Action::Pause, Action::Changed]);
        }
    }

    fn seek(&mut self, position_ms: u32) {
        let Some(item) = self.item() else {
            return;
        };
        // Close to the end, some decoders fail instead of ending.
        let last = match item.duration_ms {
            0 => u32::MAX,
            duration => duration.saturating_sub(500),
        };
        self.position_ms = position_ms.min(last);
        if self.loaded {
            self.actions.push(Action::Seek(self.position_ms));
        }
        self.actions.push(Action::Changed);
    }

    /// The list is over. Playing again starts its last track over.
    fn finish(&mut self) {
        self.status = Status::Paused;
        self.loaded = false;
        self.position_ms = 0;
        self.actions.extend([Action::Stop, Action::Changed]);
    }

    fn fail(&mut self, reason: String) {
        self.failures = 0;
        self.status = Status::Paused;
        self.loaded = false;
        self.actions
            .extend([Action::Stop, Action::Error(reason), Action::Changed]);
    }

    fn next_changed(&mut self) {
        self.actions.extend([Action::Changed, Action::QueueChanged]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(n: usize) -> Item {
        Item {
            uri: format!("spotify:track:{n}"),
            title: n.to_string(),
            duration_ms: 100_000,
            ..Default::default()
        }
    }

    fn open(start: usize) -> Command {
        Command::Open {
            context: Context::default(),
            items: (0..4).map(item).collect(),
            start: Some(start),
            position_ms: 0,
        }
    }

    fn playing(start: usize) -> Machine {
        let mut machine = Machine::default();
        machine.command(open(start), 0);
        machine.news(&item(start).uri, News::Playing(0));
        assert_eq!(machine.status(), Status::Playing);
        machine
    }

    fn loaded(actions: &[Action]) -> Option<(&str, bool, u32)> {
        actions.iter().find_map(|action| match action {
            Action::Load {
                item,
                position_ms,
                now,
                ..
            } => Some((item.title.as_str(), *now, *position_ms)),
            _ => None,
        })
    }

    #[test]
    fn gives_up_on_a_queued_song_that_repeats() {
        let mut machine = Machine::default();
        machine.command(Command::SetRepeat(Repeat::One), 0);
        machine.command(Command::Enqueue(vec![item(0)]), 0);
        machine.command(Command::Next, 0);
        machine.command(Command::Play, 0);
        machine.news(&item(0).uri, News::Unavailable);
        assert_eq!(machine.status(), Status::Paused);
    }

    #[test]
    fn goes_on_after_a_clip() {
        let mut machine = playing(1);
        machine.command(Command::Enqueue(vec![item(9)]), 10);
        machine.command(Command::StopAfterTrack(true), 10);
        let next: Vec<_> = machine.queue.upcoming().cloned().collect();
        let actions = machine.command(Command::Clip(item(7), 30_000), 42_000);
        assert_eq!(loaded(&actions), Some(("7", true, 30_000)));
        assert!(machine.context().is_clip() && !machine.stops_after_track());
        // Another one does not change what waits.
        machine.command(Command::Clip(item(8), 5000), 31_000);
        machine.news(&item(8).uri, News::Playing(5000));
        machine.command(Command::Seek(9000), 6000);
        assert_eq!(machine.item(), Some(&item(8)));
        let actions = machine.command(Command::EndClip, 12_000);
        assert_eq!(loaded(&actions), Some(("1", true, 42_000)));
        assert!(!machine.context().is_clip() && machine.stops_after_track());
        assert!(machine.queue.upcoming().eq(&next));
        assert!(machine.command(Command::EndClip, 50_000).is_empty());
    }

    #[test]
    fn stays_quiet_after_a_clip_if_it_was() {
        let mut machine = playing(1);
        machine.command(Command::Pause, 42_000);
        machine.command(Command::Clip(item(7), 0), 42_000);
        machine.news(&item(7).uri, News::Playing(0));
        let actions = machine.news(&item(7).uri, News::Ended);
        assert_eq!(loaded(&actions), None);
        assert!(actions.contains(&Action::Stop));
        assert_eq!(
            (machine.status(), machine.position_ms()),
            (Status::Paused, 42_000)
        );
        // Without anything before.
        let mut machine = Machine::default();
        machine.command(Command::Clip(item(7), 0), 0);
        machine.command(Command::EndClip, 0);
        assert!(machine.item().is_none());
        assert_eq!(machine.status(), Status::Stopped);
    }

    #[test]
    fn other_commands_end_a_clip() {
        let mut machine = playing(1);
        machine.command(Command::Clip(item(7), 0), 42_000);
        let actions = machine.command(Command::Next, 3000);
        assert!(actions.contains(&Action::QueueChanged));
        assert_eq!(machine.item(), Some(&item(2)));
        machine.command(Command::Clip(item(7), 0), 42_000);
        machine.command(open(3), 0);
        assert_eq!(machine.item(), Some(&item(3)));
        // One that cannot be played does not hold up the music.
        machine.command(Command::Clip(item(7), 0), 1000);
        machine.news(&item(7).uri, News::Unavailable);
        assert_eq!(machine.item(), Some(&item(3)));
        assert_eq!(machine.status(), Status::Loading);
    }

    #[test]
    fn learns_names_later() {
        let mut machine = Machine::default();
        let unknown = |uri: &str| Item {
            uri: uri.into(),
            file: Some("file".into()),
            ..Default::default()
        };
        let open = Command::Open {
            context: Context::default(),
            items: vec![unknown("a"), unknown("b")],
            start: Some(0),
            position_ms: 0,
        };
        machine.command(open, 0);
        let known = Item {
            uri: "a".into(),
            title: "A".into(),
            ..Default::default()
        };
        let actions = machine.command(Command::Describe(vec![known]), 700);
        assert_eq!(actions, [Action::Changed, Action::QueueChanged]);
        let item = machine.item().unwrap();
        assert_eq!(
            (item.title.as_str(), item.file.as_deref()),
            ("A", Some("file"))
        );
        assert_eq!(machine.position_ms(), 700);
    }

    #[test]
    fn keeps_what_it_knows_of_a_new_arrangement() {
        let mut machine = playing(0);
        let next = ["new", "spotify:track:2"].map(String::from).to_vec();
        let arrange = Command::Arrange {
            next,
            queued: 1,
            among: 50,
        };
        let actions = machine.command(arrange, 0);
        assert!(actions.contains(&Action::QueueChanged));
        assert_eq!(loaded(&actions), None, "what plays goes on");
        let next: Vec<_> = machine.queue.upcoming().cloned().collect();
        assert_eq!((next[0].uri.as_str(), next.len()), ("new", 2));
        assert_eq!(next[1], item(2));
    }

    #[test]
    fn goes_through_a_list_without_a_gap() {
        let mut machine = playing(2);
        let actions = machine.news(&item(2).uri, News::NearEnd);
        assert_eq!(actions, [Action::Preload(item(3))]);
        let actions = machine.news(&item(2).uri, News::Ended);
        assert_eq!(loaded(&actions), Some(("3", false, 0)));
        assert_eq!(machine.status(), Status::Loading);
        assert!(machine.news(&item(2).uri, News::Playing(7)).is_empty());
        machine.news(&item(3).uri, News::Playing(0));
        assert!(machine.news(&item(3).uri, News::NearEnd).is_empty());
        let actions = machine.news(&item(3).uri, News::Ended);
        assert!(actions.contains(&Action::Stop));
        assert_eq!(machine.status(), Status::Paused);
        assert_eq!(
            loaded(&machine.command(Command::Toggle, 0)),
            Some(("3", true, 0))
        );
    }

    #[test]
    fn previous_restarts_first() {
        let mut machine = playing(1);
        let actions = machine.command(Command::Previous, 5000);
        assert_eq!(actions, [Action::Seek(0), Action::Changed]);
        let actions = machine.command(Command::Previous, 1000);
        assert_eq!(loaded(&actions), Some(("0", true, 0)));
    }

    #[test]
    fn goes_back_in_any_case() {
        let mut machine = playing(1);
        let actions = machine.command(Command::Back, 5000);
        assert_eq!(loaded(&actions), Some(("0", true, 0)));
    }

    #[test]
    fn seeks_within_the_track() {
        let mut machine = playing(0);
        machine.command(Command::Seek(999_999), 0);
        assert_eq!(machine.position_ms(), 99_500);
        machine.command(Command::Skip(-15_000), 10_000);
        assert_eq!(machine.position_ms(), 0);
        machine.command(Command::Skip(15_000), 10_000);
        assert_eq!(machine.position_ms(), 25_000);
    }

    #[test]
    fn pausing_wins_over_late_news() {
        let mut machine = Machine::default();
        machine.command(open(0), 0);
        machine.command(Command::Pause, 0);
        assert!(machine.news(&item(0).uri, News::Playing(0)).is_empty());
        assert_eq!(machine.status(), Status::Paused);
        let actions = machine.command(Command::Play, 0);
        assert_eq!(actions[0], Action::Play);
    }

    #[test]
    fn skips_what_cannot_be_played_but_not_forever() {
        let mut machine = playing(0);
        let next = machine.news(&item(0).uri, News::Unavailable);
        assert_eq!(loaded(&next), Some(("1", false, 0)));
        machine.news(&item(1).uri, News::Unavailable);
        let last = machine.news(&item(2).uri, News::Unavailable);
        assert_eq!(loaded(&last), None);
        assert_eq!(machine.status(), Status::Paused);
    }

    #[test]
    fn asks_for_no_more_keys_after_a_refusal() {
        let mut machine = playing(0);
        let actions = machine.news(&item(0).uri, News::Refused);
        assert_eq!(loaded(&actions), None);
        assert_eq!(machine.status(), Status::Paused);
        assert_eq!(machine.item(), Some(&item(0)));
    }

    #[test]
    fn restores_without_loading() {
        let mut machine = Machine::default();
        let restore = Command::Restore {
            context: Context::default(),
            items: (0..4).map(item).collect(),
            start: 1,
            position_ms: 42_000,
        };
        assert_eq!(loaded(&machine.command(restore, 0)), None);
        let actions = machine.command(Command::Play, machine.position_ms());
        assert_eq!(loaded(&actions), Some(("1", true, 42_000)));
    }

    #[test]
    fn skipping_while_paused_stays_quiet() {
        let mut machine = playing(0);
        machine.command(Command::Pause, 10);
        assert_eq!(loaded(&machine.command(Command::Next, 10)), None);
        assert_eq!(machine.item(), Some(&item(1)));
        assert_eq!(machine.status(), Status::Paused);
    }

    #[test]
    fn sleeps_after_the_track() {
        let mut machine = playing(0);
        machine.command(Command::StopAfterTrack(true), 0);
        assert!(machine.news(&item(0).uri, News::NearEnd).is_empty());
        assert_eq!(loaded(&machine.news(&item(0).uri, News::Ended)), None);
        assert_eq!(machine.status(), Status::Paused);
        assert_eq!(machine.item(), Some(&item(1)));
        assert!(!machine.stops_after_track());
    }

    #[test]
    fn a_finished_download_is_used_from_then_on() {
        let mut machine = playing(0);
        machine.command(Command::SetFile(item(1).uri, Some("a.ogg".into())), 0);
        let next = machine.queue().peek().unwrap();
        assert_eq!(next.file.as_deref(), Some("a.ogg"));
    }
}
