//! Pages made of tiles, shelves and lists: categories, profiles, friends and
//! the credits of a song. UI thread only.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{Color, ComponentHandle, Image, ModelRc, VecModel};
use spotiplayer_core::browse::{Entry, Kind};
use spotiplayer_core::categories::{Category, Tile};
use spotiplayer_core::credits::Credits;
use spotiplayer_core::people::{profile_of, Activity, Profile};

use crate::covers::{self, EntryModel, Row};
use crate::pages::{self, Shelves};
use crate::{account, drama, people, Action, App, Board, Controller, Icons};

/// The pages made here have addresses, too.
pub const FRIENDS: &str = "app:friends";
const CREDITS: &str = "app:credits:";
const FOLLOWERS: &str = "app:followers:";
const FOLLOWING: &str = "app:following:";
const ALBUMS: &str = "app:albums:";
const SINGLES: &str = "app:singles:";

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const GREY: [u8; 3] = [0x33, 0x33, 0x33];

#[derive(Default)]
struct State {
    /// What is shown.
    uri: String,
    shelves: Shelves,
    profile: Option<Profile>,
    /// The categories of the search page were asked for.
    asked: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn board(app: &App) -> Board<'_> {
    app.global::<Board>()
}

fn color([red, green, blue]: [u8; 3]) -> Color {
    Color::from_rgb_u8(red, green, blue)
}

pub fn credits_of(track: &str) -> String {
    format!("{CREDITS}{track}")
}

/// The page with all albums of an artist, or their singles.
pub fn releases_of(artist: &str, singles: bool) -> String {
    format!("{}{artist}", if singles { SINGLES } else { ALBUMS })
}

/// Whether this address is for a page of this kind.
pub fn is_board(uri: &str) -> bool {
    uri.starts_with("app:") || matches!(Kind::of(uri), Some(Kind::Profile | Kind::Category))
}

// The search page.

/// Asks for the categories, once.
pub fn load_categories(c: &Rc<Controller>, app: &App) {
    let asked = |state: &mut State| std::mem::replace(&mut state.asked, true);
    if !app.get_signed_in() || STATE.with_borrow_mut(asked) {
        return;
    }
    c.worker.ask_kept(
        "categories".into(),
        DAY,
        |source| async move { source.categories().await },
        |app, answer| match answer {
            Ok(tiles) => {
                let (entries, tints) = tiles_of(tiles);
                board(app).set_categories(entries);
                board(app).set_category_tints(tints);
            }
            // The next visit tries again.
            Err(_) => STATE.with_borrow_mut(|state| state.asked = false),
        },
    );
}

fn tiles_of(tiles: Vec<Tile>) -> (ModelRc<crate::Entry>, ModelRc<Color>) {
    let tints: Vec<Color> = tiles.iter().map(|tile| color(tile.color)).collect();
    let rows = tiles.into_iter().map(|tile| Row {
        entry: Entry {
            uri: tile.uri,
            kind: Kind::Category,
            title: tile.title,
            cover_url: tile.cover_url,
            ..Default::default()
        },
        ..Default::default()
    });
    let model = EntryModel::new(covers::ROW);
    model.set(rows.collect());
    (ModelRc::from(model), ModelRc::new(VecModel::from(tints)))
}

// The pages.

/// Shows the page with this address.
pub fn load(c: &Rc<Controller>, app: &App, uri: &str, title: &str) {
    let board = board(app);
    let same = STATE.with_borrow(|state| state.uri == uri) && board.get_problem().is_empty();
    // What friends listen to changes all the time.
    if same && uri != FRIENDS {
        return;
    }
    STATE.with_borrow_mut(|state| {
        *state = State {
            uri: uri.into(),
            asked: state.asked,
            ..Default::default()
        }
    });
    let person = Kind::of(uri) == Some(Kind::Profile);
    board.set_person(person);
    board.set_plain(uri == FRIENDS);
    board.set_title(title.into());
    board.set_note(Default::default());
    board.set_cover(Image::default());
    board.set_tint(color(GREY));
    board.set_problem(Default::default());
    board.set_loading(true);
    board.set_tiles(ModelRc::default());
    board.set_shelves(ModelRc::default());
    board.set_actions(ModelRc::default());
    board.set_y(0.0);

    // Where the address of the song or person begins.
    let id = |prefix: &str| uri.trim_start_matches(prefix).to_string();
    macro_rules! load {
        ($fresh:expr, |$source:ident| $request:expr, |$shared:ident, $app:ident, $answer:ident| $show:expr) => {{
            let ($shared, wanted) = (c.worker.handle(), uri.to_string());
            c.worker.ask_kept(
                format!("board {uri}"),
                $fresh,
                move |$source| async move { $request.await },
                move |$app, answer| {
                    let _ = &$shared;
                    if let Some($answer) = take($app, &wanted, answer) {
                        $show;
                    }
                },
            );
        }};
    }
    if uri == FRIENDS {
        board.set_title("Friends".into());
        load!(
            Duration::ZERO,
            |source| source.friends(),
            |_shared, app, all| { show_friends(app, all) }
        );
    } else if uri.starts_with(CREDITS) {
        board.set_title("Credits".into());
        board.set_note(title.into());
        let track = id(CREDITS);
        load!(DAY, |source| source.credits(&track), |_shared, app, all| {
            show_credits(app, all)
        });
    } else if uri.starts_with(ALBUMS) || uri.starts_with(SINGLES) {
        let singles = uri.starts_with(SINGLES);
        board.set_title(if singles { "Singles and EPs" } else { "Albums" }.into());
        board.set_note(title.into());
        let artist = id(if singles { SINGLES } else { ALBUMS });
        load!(
            DAY,
            |source| source.releases(&artist, singles),
            |_shared, app, all| { show_releases(app, all) }
        );
    } else if uri.starts_with(FOLLOWERS) || uri.starts_with(FOLLOWING) {
        let following = uri.starts_with(FOLLOWING);
        let title = if following { "Following" } else { "Followers" };
        board.set_title(title.into());
        let person = id(if following { FOLLOWING } else { FOLLOWERS });
        load!(
            HOUR,
            |source| source.followers(&person, following),
            |_shared, app, all| { show_people(app, all) }
        );
    } else if person {
        let person = uri.to_string();
        load!(
            // Following somebody changes it.
            Duration::ZERO,
            |source| source.profile(&person),
            |shared, app, profile| { show_profile(&shared, app, profile) }
        );
    } else {
        let category = uri.to_string();
        load!(
            HOUR,
            |source| source.category(&category),
            |_shared, app, all| { show_category(app, all) }
        );
    }
}

/// The answer, if its page is still shown.
fn take<T>(app: &App, uri: &str, answer: Result<T, String>) -> Option<T> {
    if STATE.with_borrow(|state| state.uri != uri) {
        return None;
    }
    let board = board(app);
    board.set_loading(false);
    match answer {
        Ok(answer) => {
            board.set_problem(Default::default());
            Some(answer)
        }
        Err(e) => {
            board.set_problem(e.into());
            None
        }
    }
}

fn show_shelves(app: &App, shelves: Vec<(String, &'static str, Vec<Row>)>) {
    let new = STATE.with_borrow_mut(|state| pages::show_shelves(&mut state.shelves, shelves));
    if let Some(new) = new {
        board(app).set_shelves(new);
    }
}

fn show_category(app: &App, category: Category) {
    let board = board(app);
    if !category.title.is_empty() {
        board.set_title(category.title.into());
    }
    if let Some(tint) = category.color {
        board.set_tint(color(tint));
    }
    if category.tiles.is_empty() && category.shelves.is_empty() {
        board.set_problem("Nothing here".into());
    }
    let (entries, tints) = tiles_of(category.tiles);
    board.set_tiles(entries);
    board.set_tile_tints(tints);
    let podcasts = !app.global::<crate::Wishes>().get_hide_podcasts();
    let shelves = category.shelves.into_iter().map(|(title, entries)| {
        let entries = entries.into_iter();
        let entries = entries.filter(|entry| podcasts || entry.kind != Kind::Podcast);
        (title, "cards", pages::rows(entries, pages::short_note))
    });
    show_shelves(
        app,
        shelves.filter(|(_, _, rows)| !rows.is_empty()).collect(),
    );
}

fn show_credits(app: &App, credits: Credits) {
    if credits.groups.is_empty() {
        board(app).set_problem("No credits".into());
    }
    let mut shelves = Vec::new();
    for (title, people) in credits.groups {
        let row = |person: spotiplayer_core::credits::Person| Row {
            note: person.roles,
            entry: Entry {
                uri: person.uri,
                kind: Kind::Artist,
                title: person.name,
                cover_url: person.cover_url,
                ..Default::default()
            },
            ..Default::default()
        };
        shelves.push((title, "rows", people.into_iter().map(row).collect()));
    }
    if !credits.sources.is_empty() {
        let note = board(app).get_note();
        let sources = credits.sources.join(", ");
        board(app).set_note(format!("{note}\nSource: {sources}").trim().into());
    }
    show_shelves(app, shelves);
}

fn show_releases(app: &App, releases: Vec<Entry>) {
    let artist = board(app).get_note();
    let rows = drama::noted(
        pages::rows(releases, |entry| entry.kind.name().into()),
        &artist,
    );
    show_shelves(app, vec![(String::new(), "grid", rows)]);
}

fn show_people(app: &App, people: Vec<Entry>) {
    if people.is_empty() {
        board(app).set_problem("Nobody yet".into());
    }
    let rows = pages::rows(people, |entry| entry.kind.name().to_string());
    show_shelves(app, vec![(String::new(), "rows", rows)]);
}

fn counted(number: u64, one: &str, many: &str) -> String {
    match number {
        1 => format!("1 {one}"),
        _ => format!("{number} {many}"),
    }
}

fn show_profile(shared: &crate::worker::Handle, app: &App, profile: Profile) {
    let board = board(app);
    board.set_title(profile.name.as_str().into());
    show_followers(app, &profile);
    let shelves = [
        ("Recently played artists", "cards", &profile.artists),
        ("Public playlists", "rows", &profile.playlists),
    ];
    let shelves = shelves.into_iter().filter(|(_, _, all)| !all.is_empty());
    let shelves = shelves
        .map(|(title, style, entries)| {
            let rows = pages::rows(entries.iter().cloned(), pages::short_note);
            (title.to_string(), style, rows)
        })
        .collect();
    show_shelves(app, shelves);
    if let Some(url) = profile.cover_url.clone() {
        let wanted = profile.uri.clone();
        shared.load_image(url, covers::CARD, move |app, art| {
            let shown = STATE.with_borrow(|state| state.uri == wanted);
            if let Some(art) = art.filter(|_| shown) {
                let board = app.global::<Board>();
                board.set_tint(art.tint);
                board.set_cover(Image::from_rgb8(art.pixels));
            }
        });
    }
    STATE.with_borrow_mut(|state| state.profile = Some(profile));
}

fn is_own(uri: &str) -> bool {
    uri == own_profile()
}

/// The address of the user, or nothing before the library is known.
pub fn own_profile() -> String {
    account::read(|library| match library.user.as_str() {
        "" => String::new(),
        user => profile_of(user),
    })
}

fn show_followers(app: &App, profile: &Profile) {
    let icons = app.global::<Icons>();
    let action = |id: &str, icon, text: String, active| Action {
        id: id.into(),
        icon,
        text: text.into(),
        active,
        danger: false,
        off: false,
        apart: false,
    };
    let mut actions = Vec::new();
    if !is_own(&profile.uri) {
        let (text, icon) = match profile.followed {
            true => ("Following", icons.get_added()),
            false => ("Follow", icons.get_add()),
        };
        actions.push(action("follow", icon, text.into(), profile.followed));
    }
    let followers = counted(profile.followers, "follower", "followers");
    actions.push(action("followers", icons.get_people(), followers, false));
    let following = format!("{} following", profile.following);
    actions.push(action("following", icons.get_people(), following, false));
    board(app).set_actions(ModelRc::new(VecModel::from(actions)));
}

/// How long ago something was.
pub fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => "now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86_400),
    }
}

fn show_friends(app: &App, friends: Vec<Activity>) {
    if friends.is_empty() {
        let text = "Nobody you follow shares what they listen to. Open a profile from a link \
                    to follow somebody.";
        board(app).set_problem(text.into());
    }
    let now = account::now();
    let row = |friend: &Activity| {
        let time = match friend.playing {
            true => "listening now".to_string(),
            false => ago(now - friend.time),
        };
        let parts = [friend.title.as_str(), friend.artist.as_str(), time.as_str()];
        let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        Row {
            note: parts.join(" • "),
            entry: Entry {
                uri: friend.uri.clone(),
                kind: Kind::Profile,
                title: friend.name.clone(),
                cover_url: friend.cover_url.clone(),
                ..Default::default()
            },
            ..Default::default()
        }
    };
    let rows = friends.iter().map(row).collect();
    show_shelves(app, vec![(String::new(), "rows", rows)]);
    people::keep_friends(friends);
}

/// One of the buttons of a profile.
pub fn chosen(c: &Rc<Controller>, app: &App, action: &str) {
    let Some(profile) = STATE.with_borrow(|state| state.profile.clone()) else {
        return;
    };
    match action {
        "followers" => pages::open_uri(c, app, &format!("{FOLLOWERS}{}", profile.uri), ""),
        "following" => pages::open_uri(c, app, &format!("{FOLLOWING}{}", profile.uri), ""),
        _ => follow(c, app, &profile),
    }
}

/// Shows the change at once and takes it back if Spotify refuses.
fn follow(c: &Rc<Controller>, app: &App, profile: &Profile) {
    let (uri, wanted) = (profile.uri.clone(), !profile.followed);
    set_followed(app, &uri, wanted);
    let asked = uri.clone();
    c.worker.ask(
        move |source| async move { source.follow(&asked, wanted).await },
        move |app, answer| {
            if let Err(e) = answer {
                set_followed(app, &uri, !wanted);
                app.set_message(e.into());
            }
        },
    );
}

fn set_followed(app: &App, uri: &str, followed: bool) {
    let profile = STATE.with_borrow_mut(|state| {
        let shown = state.profile.as_mut();
        let profile = shown.filter(|p| p.uri == uri && p.followed != followed)?;
        profile.followed = followed;
        profile.followers = match followed {
            true => profile.followers + 1,
            false => profile.followers.saturating_sub(1),
        };
        Some(profile.clone())
    });
    if let Some(profile) = profile {
        show_followers(app, &profile);
    }
}

/// After signing out.
pub fn forget(app: &App) {
    STATE.set(State::default());
    board(app).set_categories(ModelRc::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_how_long_ago() {
        let texts = [
            (-5, "now"),
            (59, "now"),
            (60, "1 min ago"),
            (7300, "2 h ago"),
        ];
        for (seconds, text) in texts {
            assert_eq!(ago(seconds), text);
        }
        assert_eq!(ago(3 * 86_400), "3 d ago");
    }

    #[test]
    fn knows_its_pages() {
        for uri in [
            FRIENDS,
            "spotify:user:ida",
            "spotify:page:1",
            "spotify:genre:1",
        ] {
            assert!(is_board(uri), "{uri}");
        }
        for uri in ["spotify:track:1", "spotify:user:ida:playlist:1", ""] {
            assert!(!is_board(uri), "{uri}");
        }
    }
}
