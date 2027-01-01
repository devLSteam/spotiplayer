//! What friends do with each other: chats with songs and invites, reactions to
//! what somebody hears, a song of the day, and who listens how much. Who the
//! friends are is known to [`crate::notes`]. UI thread only.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike, Local};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use spotiplayer_core::browse::Entry;
use spotiplayer_core::cloud::Cloud as Server;
use spotiplayer_core::notes::can_share;
use spotiplayer_core::people::user_name;
use spotiplayer_core::social::{
    compare, Chat, DaySongs, Favourite, Letter as Draft, Message, Moment, Taste, What, AT_ONCE,
    LONGEST_MESSAGE, REACTIONS,
};
use spotiplayer_core::{Error, Result};

use crate::account::{load, now, save};
use crate::covers::{self, EntryModel};
use crate::diary::{moment, numbers, Diary, Range};
use crate::notes::{as_song, explain, friend, row, song_row, Song};
use crate::worker::duration;
use crate::{
    boards, cloud, demo, jam, look, notes, pages, people, playback, recap, App, Controller, Feel,
    Letter, Social, SocialPage,
};

const FILE: &str = "social.json";
/// While a chat is open.
const GLANCE: Duration = Duration::from_secs(4);
/// How often to look for messages, in seconds.
const EVERY: i64 = 30;
/// How often what was heard is told to friends.
const RETELL: i64 = 6 * 60 * 60;
/// The number of a message that is being sent.
const ON_ITS_WAY: i64 = i64::MAX;
/// Messages closer together belong together.
const TOGETHER: i64 = 10 * 60;
/// Artists that friends get to know.
const FAVOURITES: usize = 50;

/// What stays on this device.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// The last message the user was told about.
    told: i64,
    compares: bool,
    /// When friends were told last.
    compared_at: i64,
}

#[derive(Clone, Debug, Default)]
struct Open {
    /// Their name at Spotify.
    with: String,
    /// Before the first message there is no chat.
    chat: Option<Chat>,
    /// The oldest first.
    messages: Vec<Message>,
    /// It is being sent.
    pending: Option<Message>,
    /// The last one that was shown.
    known: i64,
    /// There may be older ones.
    earlier: bool,
}

#[derive(Default)]
struct State {
    kept: Kept,
    chats: Vec<Chat>,
    open: Open,
    attached: Option<Song>,
    /// The place in it, and whether the message is about that.
    moment_ms: u32,
    at_moment: bool,
    moments: Vec<Moment>,
    days: DaySongs,
    tastes: Vec<Taste>,
    blocked: Vec<String>,
    asked_at: i64,
    asking: bool,
    /// Counts what changed, so that late answers are left out.
    round: u64,
    /// The song and the place where moments were looked for last.
    heard: (String, u32),
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    static CHATS: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static PERSON: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static LETTERS: Rc<VecModel<Letter>> = Rc::default();
    static COVERS: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static ATTACHED: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static FRIENDS: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static BLOCKED: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static DAY_SONG: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static DAY_SONGS: Rc<EntryModel> = EntryModel::new(covers::WIDE);
    static DAY_PEOPLE: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static RANKING: Rc<EntryModel> = EntryModel::new(covers::ROW);
    static MATCHES: Rc<VecModel<SharedString>> = Rc::default();
}

fn with<T>(act: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(act)
}

fn names(friends: &[Entry]) -> Vec<String> {
    friends.iter().map(|f| user_name(&f.uri)).collect()
}

fn keep(change: impl FnOnce(&mut Kept)) {
    let kept = with(|state| {
        change(&mut state.kept);
        state.kept.clone()
    });
    save(FILE, &kept);
}

/// The name of a song, as far as it is known.
fn song_of(uri: &str) -> Song {
    notes::song(uri).unwrap_or_else(|| Song {
        entry: Entry {
            uri: uri.into(),
            kind: spotiplayer_core::browse::Kind::Track,
            title: "Song".into(),
            ..Default::default()
        },
        duration_ms: 0,
    })
}

/// A message in one line.
fn sum_up(message: &Message) -> String {
    let song = message.track.as_deref().map(|uri| song_of(uri).entry.title);
    let song = song.unwrap_or_default();
    let text = match message.kind {
        What::Text => message.text.clone(),
        What::Song if message.text.is_empty() => format!("♫ {song}"),
        What::Song | What::Moment => format!("♫ {song}: {}", message.text),
        What::Reaction => format!("{} to {song}", message.text),
        What::Jam => "Invite to a Jam".into(),
    };
    match message.mine {
        true => format!("You: {text}"),
        false => text,
    }
}

fn show_chats(app: &App) {
    let ui = app.global::<Social>();
    let (rows, unread) = with(|state| {
        let rows = state.chats.iter().map(|chat| {
            let ago = boards::ago(now() - chat.last.made_at);
            let text = match (chat.accepted, chat.asked) {
                (false, false) => format!("Wants to write to you • {ago}"),
                _ => format!("{} • {ago}", sum_up(&chat.last)),
            };
            let mut row = row(friend(&chat.with), text, false);
            row.busy = chat.unread > 0;
            row
        });
        let unread = state.chats.iter().filter(|chat| chat.unread > 0).count();
        (rows.collect(), unread)
    });
    CHATS.with(|model| model.set(rows));
    ui.set_unread(unread as i32);
}

/// How messages look. Those after the `known` one just came.
fn letters(messages: &[Message], read: i64, known: i64, now: i64) -> Vec<Letter> {
    let last_mine = messages.iter().rfind(|m| m.mine).map(|message| message.id);
    let letter = |(i, message): (usize, &Message)| {
        let next = messages.get(i + 1);
        let apart = next.is_none_or(|next| {
            next.mine != message.mine || next.made_at - message.made_at > TOGETHER
        });
        let before = i.checked_sub(1).map(|i| &messages[i]);
        let first = before.is_none_or(|before| {
            before.mine != message.mine || message.made_at - before.made_at > TOGETHER
        });
        let mark = match last_mine == Some(message.id) {
            false => 0,
            true if message.id == ON_ITS_WAY => 1,
            true if message.id > read => 2,
            true => 3,
        };
        let song = message.track.as_deref().map(|uri| song_of(uri).entry);
        let about = match (&song, message.kind) {
            (Some(_), What::Moment) => format!("At {}", duration(message.at_ms)),
            (Some(song), _) => song.subtitle.clone(),
            (None, _) => String::new(),
        };
        Letter {
            mine: message.mine,
            text: message.text.as_str().into(),
            time: boards::ago(now - message.made_at).into(),
            first,
            last: apart,
            mark,
            fresh: message.id == ON_ITS_WAY || known > 0 && message.id > known,
            song: song.map(|song| song.title).unwrap_or_default().into(),
            about: about.into(),
            big: message.kind == What::Reaction,
            jam: message.kind == What::Jam,
        }
    };
    messages.iter().enumerate().map(letter).collect()
}

fn show_open(app: &App, to_end: bool) {
    let ui = app.global::<Social>();
    let (person, letters, covers) = with(|state| {
        let open = &mut state.open;
        let mut messages = open.messages.clone();
        let known = open.known;
        open.known = messages.last().map_or(0, |message| message.id);
        messages.extend(open.pending.clone());
        let chat = open.chat.as_ref();
        ui.set_earlier(open.earlier);
        ui.set_request(chat.is_some_and(|chat| !chat.accepted && !chat.asked));
        ui.set_waiting(chat.is_some_and(|chat| !chat.accepted && chat.asked));
        let cover = |message: &Message| {
            let song = message.track.as_deref().map(song_of).unwrap_or_default();
            row(song.entry, String::new(), false)
        };
        (
            row(friend(&open.with), String::new(), false),
            letters(&messages, chat.map_or(0, |chat| chat.read), known, now()),
            messages.iter().map(cover).collect(),
        )
    });
    let hears = people::activity_of(&person.entry.uri)
        .filter(|activity| activity.playing && can_share(&activity.track))
        .map(|activity| format!("{} • {}", activity.title, activity.artist));
    ui.set_hears(hears.unwrap_or_default().into());
    PERSON.with(|model| model.set(vec![person]));
    // The covers first, as the letters look them up by their place.
    COVERS.with(|model| model.set(covers));
    LETTERS.with(|model| {
        // One by one, so that those that stay do not appear anew.
        while model.row_count() > letters.len() {
            model.remove(model.row_count() - 1);
        }
        for (i, letter) in letters.into_iter().enumerate() {
            match model.row_data(i) {
                Some(old) if old == letter => {}
                Some(_) => model.set_row_data(i, letter),
                None => model.push(letter),
            }
        }
    });
    if to_end {
        ui.set_newest(ui.get_newest().wrapping_add(1));
    }
}

fn show_attached(app: &App) {
    let ui = app.global::<Social>();
    let playing = playback::current().is_some_and(|item| can_share(&item.uri));
    ui.set_can_attach(playing);
    let song = with(|state| {
        ui.set_at_moment(state.at_moment && state.attached.is_some());
        ui.set_moment(match state.moment_ms {
            0 => SharedString::default(),
            at => duration(at).into(),
        });
        state.attached.clone()
    });
    ATTACHED.with(|model| model.set(song.map(song_row).into_iter().collect()));
}

fn attach(app: &App, song: Option<Song>, at_ms: u32, at_moment: bool) {
    with(|state| {
        state.attached = song;
        state.moment_ms = at_ms;
        state.at_moment = at_moment;
    });
    show_attached(app);
}

fn show_friends() {
    let friends = notes::friends().unwrap_or_default().into_iter();
    let rows = friends.map(|friend| row(friend, String::new(), false));
    FRIENDS.with(|model| model.set(rows.collect()));
    let blocked = with(|state| state.blocked.clone()).into_iter();
    let rows = blocked.map(|name| row(friend(&name), String::new(), false));
    BLOCKED.with(|model| model.set(rows.collect()));
}

fn show_day(app: &App) {
    let ui = app.global::<Social>();
    let mut days = with(|state| state.days.clone());
    if days.own.is_none() {
        days.songs.clear();
    }
    let text = match (&days.own, days.count) {
        (None, 0) | (Some(_), 0) => "No songs yet".to_string(),
        (None, 1) => "1 song".into(),
        (None, n) => format!("{n} songs"),
        (Some(_), _) => String::new(),
    };
    ui.set_day_state(text.into());
    let own = days.own.iter().map(|uri| song_row(song_of(uri)));
    DAY_SONG.with(|model| model.set(own.collect()));
    let people = days
        .songs
        .iter()
        .map(|song| row(friend(&song.by), String::new(), false));
    DAY_PEOPLE.with(|model| model.set(people.collect()));
    let songs = days.songs.iter().map(|song| song_row(song_of(&song.track)));
    DAY_SONGS.with(|model| model.set(songs.collect()));
}

/// The minutes since Monday, and the favourites of the last weeks.
fn own_taste(diary: &Diary, today: i64, weekday: i64, week: String) -> Taste {
    let days = diary.days.range(today - weekday..=today);
    let ms: u64 = days
        .flat_map(|(_, songs)| songs.values())
        .map(|h| h.ms)
        .sum();
    let artists = numbers(diary, Range::Month, today).artists.into_iter();
    let artists = artists.filter(|artist| artist.uri.starts_with("spotify:artist:"));
    Taste {
        week,
        minutes: ((ms / 60_000) as u32).min(7 * 24 * 60),
        artists: artists
            .take(FAVOURITES)
            .map(|artist| Favourite {
                uri: artist.uri,
                // The server only takes so much.
                name: artist.name.chars().take(60).collect(),
            })
            .collect(),
        ..Default::default()
    }
}

fn taste_now() -> Taste {
    let day = Local::now().date_naive();
    let weekday = i64::from(day.weekday().num_days_from_monday());
    let monday = day - chrono::Days::new(weekday as u64);
    own_taste(&recap::kept(), moment(now()).0, weekday, monday.to_string())
}

fn time_of(minutes: u32) -> String {
    match minutes {
        ..60 => format!("{minutes} min"),
        _ => format!("{} h {} min", minutes / 60, minutes % 60),
    }
}

/// How well it fits, and because of whom.
fn describe(own: &[Favourite], other: &[Favourite]) -> (String, String) {
    let (score, common) = compare(own, other);
    let names: Vec<&str> = common.iter().take(3).map(|a| a.name.as_str()).collect();
    (format!("{score} %"), names.join(", "))
}

/// Everybody by their minutes; the user has no name.
fn rank(own: Taste, others: Vec<Taste>) -> Vec<(Taste, String, String)> {
    let favourites = own.artists.clone();
    let week = own.week.clone();
    let mut all = vec![(own, String::new(), String::new())];
    all.extend(others.into_iter().map(|mut taste| {
        // Not heard anything in this one yet.
        if taste.week != week {
            taste.minutes = 0;
        }
        let (score, artists) = describe(&favourites, &taste.artists);
        (taste, score, artists)
    }));
    all.sort_by_key(|(taste, ..)| std::cmp::Reverse(taste.minutes));
    all
}

fn show_week(app: &App) {
    let (on, tastes) = with(|state| (state.kept.compares, state.tastes.clone()));
    app.global::<Social>().set_compares(on);
    if !on {
        return;
    }
    let all = rank(taste_now(), tastes);
    let matches: Vec<SharedString> = all.iter().map(|(_, score, _)| score.into()).collect();
    MATCHES.with(|model| model.set_vec(matches));
    let rows = all.into_iter().map(|(taste, _, artists)| {
        let person = match taste.by.is_empty() {
            true => Entry {
                title: "You".into(),
                ..Default::default()
            },
            false => friend(&taste.by),
        };
        let text = match artists.is_empty() {
            true => time_of(taste.minutes),
            false => format!("{} • {artists}", time_of(taste.minutes)),
        };
        row(person, text, false)
    });
    RANKING.with(|model| model.set(rows.collect()));
}

/// Works at the server. The demo has none, there everything succeeds.
fn work<T: Send + 'static>(
    c: &Rc<Controller>,
    app: &App,
    pretend: T,
    work: impl FnOnce(&Server) -> Result<T> + Send + 'static,
    done: impl FnOnce(&App, T) + Send + 'static,
) {
    if demo::active() {
        return done(app, pretend);
    }
    let Some(server) = cloud::server() else {
        return;
    };
    let ui = app.global::<Social>();
    if ui.get_busy() {
        return;
    }
    ui.set_busy(true);
    ui.set_problem(SharedString::default());
    // What was asked before does not know of this.
    let round = with(|state| {
        state.round += 1;
        state.asking = false;
        state.round
    });
    let work = move || work(&server);
    c.worker.handle().blocking(work, move |app, result| {
        let ui = app.global::<Social>();
        ui.set_busy(false);
        let pending = with(|state| state.open.pending.take());
        if with(|state| state.round) != round {
            return;
        }
        match result {
            Ok(answer) => done(app, answer),
            Err(e) => {
                log::warn!("cannot do this with friends: {e}");
                tell_problem(app, &e);
                if let Some(message) = pending {
                    // Nothing that was written is lost.
                    if message.kind != What::Reaction && message.kind != What::Jam {
                        ui.set_text(message.text.into());
                    }
                    show(app, true);
                }
            }
        }
    });
}

fn tell_problem(app: &App, error: &Error) {
    let ui = app.global::<Social>();
    match ui.get_open() {
        true => ui.set_problem(explain(error).into()),
        false => app.set_message(explain(error).into()),
    }
}

/// What a look at the server brings.
struct Found {
    chats: Vec<Chat>,
    /// Of the chat that is open, if there was something new.
    messages: Option<(String, Vec<Message>)>,
    moments: Option<Vec<Moment>>,
    days: Option<DaySongs>,
    tastes: Option<Vec<Taste>>,
    blocked: Option<Vec<String>>,
}

/// What to look for.
struct Wanted {
    follows: Vec<String>,
    /// Whom the user writes with, and the last message that is known.
    open: Option<(String, i64)>,
    /// The last message of all.
    last: i64,
    moments: bool,
    days: bool,
    tastes: bool,
    blocked: bool,
}

fn look_up(server: &Server, wanted: &Wanted) -> Result<Found> {
    let chats = server.see_chats(&wanted.follows)?;
    let new = chats.iter().any(|chat| chat.last.id > wanted.last);
    let mut messages = None;
    if let Some((name, last)) = &wanted.open {
        let chat = chats.iter().find(|chat| chat.with == *name);
        if let Some(chat) = chat.filter(|chat| chat.last.id != *last) {
            messages = Some((name.clone(), server.see_messages(&chat.id, None)?));
        }
        // Who asks does not learn that it was read.
        if let Some(chat) = chat.filter(|chat| chat.accepted && chat.unread > 0) {
            server.read_chat(&chat.id, chat.last.id)?;
        }
    }
    Ok(Found {
        messages,
        moments: match new || wanted.moments {
            true => Some(server.see_moments()?),
            false => None,
        },
        days: match wanted.days {
            true => Some(server.see_day_songs(&wanted.follows)?),
            false => None,
        },
        tastes: match wanted.tastes {
            true => Some(server.see_tastes(&wanted.follows)?),
            false => None,
        },
        blocked: match wanted.blocked {
            true => Some(server.see_blocked()?),
            false => None,
        },
        chats,
    })
}

/// Looks for messages, unless that was done within this many seconds.
pub fn refresh(c: &Rc<Controller>, app: &App, fresh: i64) {
    let Some(friends) = notes::friends() else {
        return;
    };
    let ui = app.global::<Social>();
    if demo::active() {
        // What was tried out in the demo stays.
        let first = with(|state| std::mem::replace(&mut state.asked_at, now()) == 0);
        if first {
            let (chats, moments, days, tastes) = demo::social();
            let found = Found {
                chats,
                messages: None,
                moments: Some(moments),
                days: Some(days),
                tastes: Some(tastes),
                blocked: None,
            };
            take(c, app, found);
        }
        return;
    }
    let Some(server) = cloud::server() else {
        return;
    };
    let page = ui.get_open().then(|| ui.get_page());
    let ready = with(|state| {
        if state.asking || ui.get_busy() || now() - state.asked_at < fresh {
            return None;
        }
        let first = state.asked_at == 0;
        state.asking = true;
        state.asked_at = now();
        let open = page.filter(|page| *page == SocialPage::Chat).map(|_| {
            let last = state.open.messages.last().map_or(0, |message| message.id);
            (state.open.with.clone(), last)
        });
        let wanted = Wanted {
            follows: names(&friends),
            open,
            last: state.chats.iter().map(|c| c.last.id).max().unwrap_or(0),
            moments: first,
            days: page == Some(SocialPage::Today),
            tastes: page == Some(SocialPage::Week) && state.kept.compares,
            blocked: page == Some(SocialPage::Pick),
        };
        Some((state.round, wanted))
    });
    let Some((round, wanted)) = ready else { return };
    let look = move || look_up(&server, &wanted);
    c.worker.handle().blocking(look, move |app, found| {
        if with(|state| state.round) != round {
            return;
        }
        with(|state| state.asking = false);
        match found {
            Ok(found) => playback::with_controller(|c| take(c, app, found)),
            Err(e) => log::debug!("cannot look for messages: {e}"),
        }
    });
}

fn take(c: &Rc<Controller>, app: &App, found: Found) {
    let ui = app.global::<Social>();
    let chatting = ui.get_open() && ui.get_page() == SocialPage::Chat;
    let mut new = false;
    with(|state| {
        state.chats = found.chats;
        let with = state.open.with.clone();
        if chatting {
            // It is read now.
            let mut chats = state.chats.iter_mut();
            if let Some(chat) = chats.find(|chat| chat.with == with && chat.accepted) {
                chat.unread = 0;
            }
        }
        state.open.chat = state.chats.iter().find(|chat| chat.with == with).cloned();
        if let Some((_, messages)) = found.messages.filter(|(name, _)| *name == with) {
            // Older ones that were looked up stay.
            let first = messages.first().map_or(0, |message| message.id);
            let last = state.open.messages.last().map_or(0, |message| message.id);
            new = messages.last().is_some_and(|message| message.id > last);
            if state.open.messages.is_empty() {
                state.open.earlier = messages.len() == AT_ONCE;
            }
            state.open.messages.retain(|message| message.id < first);
            state.open.messages.extend(messages);
        }
        if let Some(moments) = found.moments {
            state.moments = moments;
        }
        if let Some(days) = found.days {
            state.days = days;
        }
        if let Some(blocked) = found.blocked {
            state.blocked = blocked;
        }
        if let Some(tastes) = found.tastes {
            state.tastes = tastes;
        }
    });
    show(app, new);
    find_songs(c);
    find_people(c);
    tell_new(app);
}

fn show(app: &App, to_end: bool) {
    show_chats(app);
    let ui = app.global::<Social>();
    if !ui.get_open() {
        return;
    }
    match ui.get_page() {
        SocialPage::Chat | SocialPage::More => {
            show_open(app, to_end);
            show_attached(app);
        }
        SocialPage::Today => {
            show_day(app);
            show_attached(app);
        }
        SocialPage::Week => show_week(app),
        SocialPage::Pick => show_friends(),
        SocialPage::Chats => {}
    }
}

/// Titles and pictures of those who are no friends.
fn find_people(c: &Rc<Controller>) {
    if demo::active() {
        return;
    }
    let names = with(|state| {
        let chats = state.chats.iter().map(|chat| chat.with.clone());
        let open = std::iter::once(state.open.with.clone());
        chats.chain(open).chain(state.blocked.clone()).collect()
    });
    let names = notes::unknown(names);
    if names.is_empty() {
        return;
    }
    c.worker.ask(
        move |source| async move { Ok(notes::find_people(&source, names).await) },
        |app, people| {
            let Ok(people) = people else { return };
            if !people.is_empty() {
                notes::keep_people(people);
                show(app, false);
            }
        },
    );
}

/// Names and covers of the songs that are shown without them.
fn find_songs(c: &Rc<Controller>) {
    let mut tracks: Vec<String> = with(|state| {
        let last = state.chats.iter().map(|chat| &chat.last);
        let messages = last.chain(&state.open.messages);
        let messages = messages.filter_map(|message| message.track.clone());
        let days = state.days.songs.iter().map(|song| song.track.clone());
        messages.chain(days).chain(state.days.own.clone()).collect()
    });
    tracks.sort();
    tracks.dedup();
    tracks.retain(|uri| can_share(uri) && notes::song(uri).is_none());
    if tracks.is_empty() {
        return;
    }
    c.worker.ask(
        move |source| async move { Ok(notes::find_songs(&source, &tracks).await) },
        |app, songs| {
            let Ok(songs) = songs else { return };
            if !songs.is_empty() {
                notes::keep_songs(songs);
                show(app, false);
            }
        },
    );
}

/// The newest message nobody was told about.
fn untold(chats: &[Chat], told: i64) -> Option<&Chat> {
    let new = chats.iter().filter(|c| c.unread > 0 && c.last.id > told);
    new.filter(|chat| !chat.last.mine).max_by_key(|c| c.last.id)
}

fn tell_new(app: &App) {
    let (text, last) = with(|state| {
        let text = untold(&state.chats, state.kept.told).map(|chat| {
            let name = friend(&chat.with).title;
            match chat.accepted {
                true => format!("{name}: {}", sum_up(&chat.last)),
                false => format!("{name} wants to write to you"),
            }
        });
        let last = state.chats.iter().map(|chat| chat.last.id).max();
        (text, last.unwrap_or(0).max(state.kept.told))
    });
    if with(|state| state.kept.told) != last {
        keep(|kept| kept.told = last);
    }
    // Who reads the messages sees the new one there.
    let text = text.filter(|_| !app.global::<Social>().get_open());
    if let Some(text) = text {
        app.set_notice(text.into());
        look::play(Feel::Step);
    }
}

/// Moments between these places.
fn passed<'a>(moments: &'a [Moment], uri: &str, from: u32, to: u32) -> Vec<&'a Moment> {
    let here = moments.iter().filter(|moment| moment.track == uri);
    here.filter(|moment| moment.at_ms > from && moment.at_ms <= to)
        .collect()
}

/// Shows what friends said about the place that plays.
fn look_at_moments(app: &App) {
    if with(|state| state.moments.is_empty()) {
        return;
    }
    let Some(item) = playback::current() else {
        return;
    };
    let at = playback::position_ms();
    let text = with(|state| {
        let (uri, before) = std::mem::replace(&mut state.heard, (item.uri.clone(), at));
        // From the start of a song, but not over a jump.
        let from = if uri == item.uri { before } else { 0 };
        if at <= from || at - from > 3000 {
            return None;
        }
        let said = passed(&state.moments, &item.uri, from, at);
        let said = said
            .iter()
            .map(|m| format!("{}: {}", friend(&m.by).title, m.text));
        Some(said.collect::<Vec<_>>().join(" • ")).filter(|text| !text.is_empty())
    });
    if let Some(text) = text {
        app.set_notice(text.into());
    }
}

fn turn(c: &Rc<Controller>, app: &App, page: SocialPage) {
    let ui = app.global::<Social>();
    ui.set_page(page);
    ui.set_problem(SharedString::default());
    ui.set_open(true);
    show(app, page == SocialPage::Chat);
    refresh(c, app, 0);
}

/// Opens the chat with somebody, also if there is none yet.
pub fn open_chat(c: &Rc<Controller>, app: &App, uri: &str) {
    if !notes::is_connected(app) {
        return;
    }
    let name = user_name(uri);
    with(|state| {
        // Another look has to bring the messages of this one.
        state.round += 1;
        state.asking = false;
        if state.open.with != name {
            let chat = state.chats.iter().find(|chat| chat.with == name).cloned();
            state.open = Open {
                messages: match demo::active() {
                    true => demo::messages(&name),
                    false => Vec::new(),
                },
                with: name,
                chat,
                ..Default::default()
            };
            app.global::<Social>().set_text(SharedString::default());
        }
        if demo::active() {
            let with = state.open.with.clone();
            let mut chats = state.chats.iter_mut();
            if let Some(chat) = chats.find(|c| c.with == with && c.accepted) {
                chat.unread = 0;
            }
        }
    });
    people::load_friends(c, app);
    turn(c, app, SocialPage::Chat);
    find_songs(c);
    find_people(c);
}

/// From the menu of a song. With a place, the message is about that.
pub fn send_song(app: &App, item: &spotiplayer_player::Item, at: Option<u32>) {
    if !notes::is_connected(app) {
        return;
    }
    attach(app, Some(as_song(item)), at.unwrap_or(0), at.is_some());
    playback::with_controller(|c| turn(c, app, SocialPage::Pick));
}

fn say(c: &Rc<Controller>, app: &App, draft: Draft, done: impl FnOnce(&App) + Send + 'static) {
    let to = with(|state| state.open.with.clone());
    let pretend = now();
    let (name, sent) = (to.clone(), draft.clone());
    let send = move |server: &Server| server.send_message(&to, &sent);
    if !demo::active() && cloud::server().is_some() && !app.global::<Social>().get_busy() {
        let message = Message {
            id: ON_ITS_WAY,
            mine: true,
            kind: draft.kind,
            text: draft.text.clone(),
            track: draft.track.clone(),
            at_ms: draft.at_ms,
            made_at: now(),
        };
        with(|state| state.open.pending = Some(message));
        show(app, true);
    }
    work(c, app, pretend, send, move |app, id| {
        with(|state| {
            if state.open.with != name {
                return;
            }
            let message = Message {
                id,
                mine: true,
                kind: draft.kind,
                text: draft.text,
                track: draft.track,
                at_ms: draft.at_ms,
                made_at: now(),
            };
            if let Some(chat) = &mut state.open.chat {
                // An answer lets the other one in.
                chat.accepted |= !chat.asked;
                chat.last = message.clone();
            }
            state.open.messages.push(message);
        });
        done(app);
        show(app, true);
        playback::with_controller(|c| refresh(c, app, 0));
    });
}

/// What the user wants to send, if that is something.
fn draft(text: &str, song: Option<&Song>, at_moment: bool, at_ms: u32) -> Option<Draft> {
    let text = text.trim().to_string();
    let track = song.map(|song| song.entry.uri.clone());
    let kind = match (&track, at_moment) {
        (None, _) => What::Text,
        (Some(_), true) => What::Moment,
        (Some(_), false) => What::Song,
    };
    if text.is_empty() && kind != What::Song {
        return None;
    }
    Some(Draft {
        kind,
        text,
        track,
        at_ms: if kind == What::Moment { at_ms } else { 0 },
    })
}

fn send(c: &Rc<Controller>, app: &App) {
    let ui = app.global::<Social>();
    if ui.get_busy() {
        return;
    }
    let text = ui.get_text();
    let draft = with(|state| {
        let song = state.attached.as_ref();
        draft(&text, song, state.at_moment, state.moment_ms)
    });
    let Some(draft) = draft else { return };
    if draft.text.chars().count() > LONGEST_MESSAGE {
        let text = format!("Up to {LONGEST_MESSAGE} letters");
        return ui.set_problem(text.into());
    }
    crate::usage::used("chat");
    say(c, app, draft, |app| {
        if let Some(song) = with(|state| state.attached.take()) {
            notes::keep_songs(vec![(song.entry.uri.clone(), song)]);
        }
        attach(app, None, 0, false);
    });
    ui.set_text(SharedString::default());
}

fn react(c: &Rc<Controller>, app: &App, emoji: &str) {
    let name = with(|state| state.open.with.clone());
    let Some(activity) = people::activity_of(&friend(&name).uri) else {
        return;
    };
    let draft = Draft {
        kind: What::Reaction,
        text: emoji.into(),
        track: Some(activity.track),
        at_ms: 0,
    };
    say(c, app, draft, |_| {});
}

fn invite(c: &Rc<Controller>, app: &App) {
    let name = with(|state| state.open.with.clone());
    jam::for_invite(c, app, move |app, link| {
        // Somebody else may be open by now.
        if with(|state| state.open.with != name) {
            return;
        }
        let draft = Draft {
            kind: What::Jam,
            text: link,
            ..Default::default()
        };
        playback::with_controller(|c| say(c, app, draft, |_| {}));
    });
}

fn play(c: &Rc<Controller>, app: &App, uri: &str, at_ms: u32) {
    app.global::<Social>().set_open(false);
    // A bit earlier, to hear what comes there.
    let at_ms = at_ms.saturating_sub(5000);
    pages::play_address_from(c, app, uri, &song_of(uri).entry.title, at_ms);
}

fn tap(c: &Rc<Controller>, app: &App, index: usize) {
    let message = with(|state| state.open.messages.get(index).cloned());
    let Some(message) = message else { return };
    match (message.kind, message.track) {
        (What::Jam, _) if !message.mine => {
            app.global::<Social>().set_open(false);
            jam::join_now(c, app, message.text);
        }
        (_, Some(track)) => play(c, app, &track, message.at_ms),
        _ => {}
    }
}

fn remove(c: &Rc<Controller>, app: &App, index: usize) {
    let message = with(|state| state.open.messages.get(index).cloned());
    let Some(id) = message.filter(|m| m.mine).map(|m| m.id) else {
        return;
    };
    let delete = move |server: &Server| server.delete_message(id);
    work(c, app, (), delete, move |app, ()| {
        with(|state| state.open.messages.retain(|message| message.id != id));
        app.set_notice("Message deleted".into());
        show(app, false);
    });
}

fn load_earlier(c: &Rc<Controller>, app: &App) {
    let from = with(|state| {
        let first = state.open.messages.first()?.id;
        Some((state.open.chat.as_ref()?.id.clone(), first))
    });
    let Some((chat, first)) = from else { return };
    let id = chat.clone();
    let see = move |server: &Server| server.see_messages(&chat, Some(first));
    work(c, app, Vec::new(), see, move |app, mut messages| {
        with(|state| {
            if state.open.chat.as_ref().is_some_and(|chat| chat.id == id) {
                state.open.earlier = messages.len() == AT_ONCE;
                messages.append(&mut state.open.messages);
                state.open.messages = messages;
            }
        });
        show(app, false);
        playback::with_controller(find_songs);
    });
}

/// The chat is over, for whatever reason.
fn leave(app: &App, said: &str, blocked: bool) {
    with(|state| {
        let open = std::mem::take(&mut state.open);
        state.chats.retain(|chat| chat.with != open.with);
        state.moments.retain(|moment| moment.by != open.with);
        if blocked {
            state.blocked.insert(0, open.with);
        }
    });
    app.set_notice(said.into());
    playback::with_controller(|c| turn(c, app, SocialPage::Chats));
}

fn delete_chat(c: &Rc<Controller>, app: &App) {
    let id = with(|state| Some(state.open.chat.as_ref()?.id.clone()));
    let Some(id) = id else {
        return leave(app, "Chat deleted", false);
    };
    let delete = move |server: &Server| server.delete_chat(&id);
    work(c, app, (), delete, |app, ()| {
        leave(app, "Chat deleted", false)
    });
}

fn block(c: &Rc<Controller>, app: &App) {
    let name = with(|state| state.open.with.clone());
    let block = move |server: &Server| server.set_blocked(&name, true);
    work(c, app, (), block, |app, ()| leave(app, "Blocked", true));
}

fn unblock(c: &Rc<Controller>, app: &App, uri: &str) {
    let name = user_name(uri);
    let them = name.clone();
    let allow = move |server: &Server| server.set_blocked(&them, false);
    work(c, app, (), allow, move |app, ()| {
        with(|state| state.blocked.retain(|blocked| *blocked != name));
        show(app, false);
        playback::with_controller(|c| refresh(c, app, 0));
    });
}

fn report(c: &Rc<Controller>, app: &App) {
    let id = with(|state| Some(state.open.chat.as_ref()?.id.clone()));
    let Some(id) = id else {
        return app
            .global::<Social>()
            .set_problem("There are no messages to report".into());
    };
    let report = move |server: &Server| server.report_chat(&id);
    work(c, app, (), report, |app, ()| {
        leave(app, "Reported and blocked", true)
    });
}

fn accept(c: &Rc<Controller>, app: &App) {
    let id = with(|state| Some(state.open.chat.as_ref()?.id.clone()));
    let Some(id) = id else { return };
    let accept = move |server: &Server| server.accept_chat(&id);
    work(c, app, (), accept, |app, ()| {
        with(|state| {
            let with = state.open.with.clone();
            let chats = state.chats.iter_mut().filter(|chat| chat.with == with);
            for chat in chats.chain(&mut state.open.chat) {
                chat.accepted = true;
            }
        });
        show(app, true);
        playback::with_controller(|c| refresh(c, app, 0));
    });
}

/// Of today, instead of the one before.
pub fn share_day_song(c: &Rc<Controller>, app: &App, song: Song) {
    if !notes::is_connected(app) {
        return;
    }
    let friends = names(&notes::friends().unwrap_or_default());
    crate::usage::used("day_song");
    let uri = song.entry.uri.clone();
    let share = move |server: &Server| server.share_day_song(&uri, &friends);
    work(c, app, (), share, move |app, ()| {
        with(|state| state.days.own = Some(song.entry.uri.clone()));
        notes::keep_songs(vec![(song.entry.uri.clone(), song)]);
        app.set_notice("This is your song of the day".into());
        look::play(Feel::Done);
        show(app, false);
        playback::with_controller(|c| refresh(c, app, 0));
    });
}

/// Tells friends what was heard, if the user wants that.
fn tell_taste(c: &Rc<Controller>, app: &App, fresh: i64) {
    let kept = with(|state| state.kept.clone());
    if !kept.compares || now() - kept.compared_at < fresh {
        return;
    }
    let Some(friends) = notes::friends() else {
        return;
    };
    let (own, friends) = (taste_now(), names(&friends));
    let share = move |server: &Server| server.share_taste(&own, &friends);
    work(c, app, (), share, |app, ()| {
        keep(|kept| kept.compared_at = now());
        playback::with_controller(|c| refresh(c, app, 0));
    });
}

fn toggle_compare(c: &Rc<Controller>, app: &App) {
    if with(|state| state.kept.compares) {
        work(c, app, (), Server::hide_taste, |app, ()| {
            keep(|kept| kept.compares = false);
            show_week(app);
        });
    } else {
        crate::usage::used("compare");
        keep(|kept| {
            kept.compares = true;
            kept.compared_at = 0;
        });
        show_week(app);
        tell_taste(c, app, 0);
    }
}

/// Another account, or none.
pub fn forget(app: &App) {
    with(|state| {
        let round = state.round + 1;
        // Others are not to take part because this one did.
        *state = State {
            round,
            ..Default::default()
        };
    });
    app.global::<Social>().set_open(false);
    show_chats(app);
}

/// The server has said who the user is, maybe after the messages were opened.
pub fn known(app: &App) {
    let ui = app.global::<Social>();
    if ui.get_open() && !notes::is_connected(app) {
        ui.set_open(false);
    }
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let ui = app.global::<Social>();
    ui.set_chats(ModelRc::from(CHATS.with(Rc::clone)));
    ui.set_person(ModelRc::from(PERSON.with(Rc::clone)));
    ui.set_letters(ModelRc::from(LETTERS.with(Rc::clone)));
    ui.set_covers(ModelRc::from(COVERS.with(Rc::clone)));
    ui.set_attached(ModelRc::from(ATTACHED.with(Rc::clone)));
    ui.set_friends(ModelRc::from(FRIENDS.with(Rc::clone)));
    ui.set_blocked(ModelRc::from(BLOCKED.with(Rc::clone)));
    ui.set_day_song(ModelRc::from(DAY_SONG.with(Rc::clone)));
    ui.set_day_songs(ModelRc::from(DAY_SONGS.with(Rc::clone)));
    ui.set_day_people(ModelRc::from(DAY_PEOPLE.with(Rc::clone)));
    ui.set_ranking(ModelRc::from(RANKING.with(Rc::clone)));
    ui.set_matches(ModelRc::from(MATCHES.with(Rc::clone)));
    let reactions = REACTIONS.map(SharedString::from);
    ui.set_reactions(ModelRc::from(Rc::new(VecModel::from(reactions.to_vec()))));
    with(|state| state.kept = load(FILE));
    on!(ui.on_show, controller, |c, app| {
        people::load_friends(&c, &app);
        notes::opened(&c, &app);
        // Right after the start nobody knows yet, see `known`.
        if !notes::is_known() || notes::is_connected(&app) {
            attach(&app, None, 0, false);
            turn(&c, &app, SocialPage::Chats)
        }
    });
    on!(ui.on_back, controller, |c, app| {
        let ui = app.global::<Social>();
        match ui.get_page() {
            SocialPage::More => turn(&c, &app, SocialPage::Chat),
            SocialPage::Chat | SocialPage::Pick => {
                attach(&app, None, 0, false);
                turn(&c, &app, SocialPage::Chats)
            }
            _ => ui.set_open(false),
        }
    });
    on!(ui.on_turn, controller, |c, app, page| {
        turn(&c, &app, page);
        if page == SocialPage::Week {
            tell_taste(&c, &app, 60)
        }
    });
    on!(ui.on_write_to, controller, |c, app, person| open_chat(
        &c,
        &app,
        &person.uri
    ));
    on!(ui.on_unblock, controller, |c, app, person| unblock(
        &c,
        &app,
        &person.uri
    ));
    on!(ui.on_load_earlier, controller, |c, app| load_earlier(
        &c, &app
    ));
    on!(ui.on_send, controller, |c, app| send(&c, &app));
    on!(ui.on_attach, controller, |_c, app| {
        if let Some(item) = playback::current().filter(|item| can_share(&item.uri)) {
            attach(&app, Some(as_song(&item)), playback::position_ms(), false)
        }
    });
    on!(ui.on_detach, controller, |_c, app| attach(
        &app, None, 0, false
    ));
    on!(ui.on_toggle_moment, controller, |_c, app| {
        with(|state| state.at_moment = !state.at_moment);
        show_attached(&app)
    });
    on!(ui.on_react, controller, |c, app, emoji| react(
        &c, &app, &emoji
    ));
    on!(ui.on_invite, controller, |c, app| invite(&c, &app));
    on!(ui.on_tap, controller, |c, app, index| tap(
        &c,
        &app,
        index as usize
    ));
    on!(ui.on_remove, controller, |c, app, index| remove(
        &c,
        &app,
        index as usize
    ));
    on!(ui.on_accept, controller, |c, app| accept(&c, &app));
    on!(ui.on_visit, controller, |c, app| {
        let person = friend(&with(|state| state.open.with.clone()));
        app.global::<Social>().set_open(false);
        pages::open_uri(&c, &app, &person.uri, &person.title)
    });
    on!(ui.on_delete_chat, controller, |c, app| delete_chat(
        &c, &app
    ));
    on!(ui.on_block, controller, |c, app| block(&c, &app));
    on!(ui.on_report, controller, |c, app| report(&c, &app));
    on!(ui.on_share_day, controller, |c, app| {
        if let Some(item) = playback::current().filter(|item| can_share(&item.uri)) {
            share_day_song(&c, &app, as_song(&item))
        }
    });
    on!(ui.on_play_day, controller, |c, app, index| {
        let uri = with(|state| match usize::try_from(index) {
            Ok(index) => Some(state.days.songs.get(index)?.track.clone()),
            Err(_) => state.days.own.clone(),
        });
        if let Some(uri) = uri {
            play(&c, &app, &uri, 0)
        }
    });
    on!(ui.on_toggle_compare, controller, |c, app| toggle_compare(
        &c, &app
    ));

    every(controller, GLANCE, |c, app| {
        let ui = app.global::<Social>();
        let chatting = ui.get_open() && ui.get_page() == SocialPage::Chat;
        refresh(c, app, if chatting { 0 } else { EVERY });
        tell_taste(c, app, RETELL);
    });
    every(controller, Duration::from_secs(1), |_, app| {
        look_at_moments(app)
    });
}

/// As long as the app runs.
fn every(
    controller: &Rc<Controller>,
    time: Duration,
    act: impl Fn(&Rc<Controller>, &App) + 'static,
) {
    let timer = slint::Timer::default();
    let weak = Rc::downgrade(controller);
    timer.start(slint::TimerMode::Repeated, time, move || {
        let Some(c) = weak.upgrade() else { return };
        let Some(app) = c.app.upgrade() else { return };
        act(&c, &app);
    });
    std::mem::forget(timer);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: i64, mine: bool, made_at: i64) -> Message {
        Message {
            id,
            mine,
            made_at,
            text: "x".into(),
            ..Default::default()
        }
    }

    #[test]
    fn marks_groups_and_the_last_own_message() {
        let messages = [
            message(1, false, 0),
            message(2, true, 10),
            message(3, true, 20),
        ];
        let marks = |read| {
            let letters = letters(&messages, read, 0, 20).into_iter();
            letters.map(|l| l.mark).collect::<Vec<_>>()
        };
        assert_eq!(marks(0), [0, 0, 2]);
        assert_eq!(marks(3), [0, 0, 3]);
        // Only some of them.
        assert_eq!(marks(2), [0, 0, 2]);
        let shown = letters(&messages, 0, 2, 20);
        let ends: Vec<_> = shown.iter().map(|l| (l.first, l.last)).collect();
        assert_eq!(ends, [(true, true), (true, false), (false, true)]);
        let fresh: Vec<_> = shown.iter().map(|l| l.fresh).collect();
        assert_eq!(fresh, [false, false, true]);
        let sent = letters(&[message(ON_ITS_WAY, true, 0)], 0, 0, 0);
        assert_eq!(sent[0].mark, 1);
    }

    #[test]
    fn sends_only_something() {
        let song = Song {
            entry: Entry {
                uri: "spotify:track:x".into(),
                ..Default::default()
            },
            duration_ms: 1000,
        };
        assert_eq!(draft("  ", None, false, 0), None);
        assert_eq!(draft("", Some(&song), true, 7), None);
        assert_eq!(draft("", Some(&song), false, 7).unwrap().at_ms, 0);
        let moment = draft(" here ", Some(&song), true, 7).unwrap();
        assert_eq!((moment.kind, moment.at_ms), (What::Moment, 7));
        assert_eq!(moment.text, "here");
        assert_eq!(draft("hi", None, true, 7).unwrap().kind, What::Text);
    }

    #[test]
    fn tells_of_the_newest_once() {
        let chat = |id, unread, mine| Chat {
            unread,
            last: message(id, mine, 0),
            ..Default::default()
        };
        let chats = [chat(3, 1, false), chat(5, 2, false), chat(9, 0, true)];
        assert_eq!(untold(&chats, 0).unwrap().last.id, 5);
        assert!(untold(&chats, 5).is_none());
    }

    #[test]
    fn finds_moments_that_were_passed() {
        let moment = |track: &str, at_ms| Moment {
            track: track.into(),
            at_ms,
            ..Default::default()
        };
        let moments = [moment("a", 1000), moment("a", 2000), moment("b", 1500)];
        assert_eq!(passed(&moments, "a", 1000, 2000), [&moments[1]]);
        assert!(passed(&moments, "a", 2000, 3000).is_empty());
    }

    #[test]
    fn ranks_by_this_week() {
        let taste = |by: &str, week: &str, minutes| Taste {
            by: by.into(),
            week: week.into(),
            minutes,
            ..Default::default()
        };
        let others = vec![taste("ida", "b", 90), taste("max", "a", 500)];
        let all = rank(taste("", "b", 30), others);
        let all: Vec<_> = all
            .iter()
            .map(|(t, ..)| (t.by.as_str(), t.minutes))
            .collect();
        assert_eq!(all, [("ida", 90), ("", 30), ("max", 0)]);
        assert_eq!(time_of(59), "59 min");
        assert_eq!(time_of(125), "2 h 5 min");
    }
}
