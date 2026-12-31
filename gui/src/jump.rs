//! The box of Ctrl+K: pages and what is in the library, found while typing.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use slint::{ComponentHandle, ModelRc, VecModel};
use spotiplayer_core::uri::LIKED_SONGS;

use crate::account::{self, load, save};
use crate::{library, pages, private, usage, App, Client, Controller, Desk, Jump, JumpRow, Page};

const FILE: &str = "jump.json";
/// More than fits is only reached by typing more.
const SHOWN: usize = 50;
const REMEMBERED: usize = 8;

#[derive(Clone)]
enum Target {
    Tab(i32),
    Visit(Page),
    Desk,
    /// A part of the settings; 0 is all of them.
    Settings(i32),
    Profile(&'static str),
    /// An entry of the library with its number there, or 0.
    Open(i32),
}

struct Place {
    /// What it is remembered by.
    key: String,
    title: String,
    note: String,
    kind: String,
    target: Target,
    folded: Folded,
}

/// A title and what is said about it, ready to be compared.
struct Folded {
    title: String,
    note: String,
}

impl Folded {
    fn new(title: &str, note: &str) -> Self {
        Self {
            title: fold(title),
            note: fold(note),
        }
    }
}

#[derive(Default)]
struct State {
    places: Vec<Place>,
    /// The places of the rows on screen; the search comes after them.
    shown: Vec<usize>,
    text: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Lower case and without accents.
fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        folded.push(match c {
            // Accents that stand for themselves.
            '\u{300}'..='\u{36f}' => continue,
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'ď' | 'đ' | 'ð' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
            'ğ' => 'g',
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => 'i',
            'ł' | 'ľ' | 'ĺ' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
            'ŕ' | 'ř' => 'r',
            'ś' | 'ş' | 'š' | 'ș' => 's',
            'ť' | 'ţ' | 'ț' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'ß' => {
                folded.push_str("ss");
                continue;
            }
            c => c,
        });
    }
    folded
}

fn begins_a_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        before.is_none_or(|c| !c.is_alphanumeric())
    })
}

/// How well it fits; less is better.
fn tier(place: &Folded, query: &str) -> Option<u8> {
    let words = || query.split_whitespace();
    if place.title.starts_with(query) {
        Some(0)
    } else if words().all(|word| begins_a_word(&place.title, word)) {
        Some(1)
    } else if words()
        .all(|word| begins_a_word(&place.title, word) || begins_a_word(&place.note, word))
    {
        Some(2)
    } else if words().all(|word| place.title.contains(word) || place.note.contains(word)) {
        Some(3)
    } else {
        None
    }
}

/// The places that fit, the best first. Without a text those opened last lead.
fn matching<'a>(
    places: impl Iterator<Item = (&'a str, &'a Folded)>,
    text: &str,
    recent: &[String],
) -> Vec<usize> {
    let query = fold(text.trim());
    let mut found: Vec<(usize, usize)> = places
        .enumerate()
        .filter_map(|(i, (key, place))| {
            let rank = if query.is_empty() {
                let at = recent.iter().position(|seen| seen == key);
                at.unwrap_or(recent.len())
            } else {
                tier(place, &query)?.into()
            };
            Some((rank, i))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, i)| i).take(SHOWN).collect()
}

fn remember(recent: &mut Vec<String>, key: &str) -> bool {
    if recent.first().is_some_and(|first| first == key) {
        return false;
    }
    recent.retain(|seen| seen != key);
    recent.insert(0, key.into());
    recent.truncate(REMEMBERED);
    true
}

/// A page with this address or name was opened.
pub fn opened(key: &str) {
    if key.is_empty() || private::active() {
        return;
    }
    let mut recent: Vec<String> = load(FILE);
    if remember(&mut recent, key) {
        save(FILE, &recent);
    }
}

fn place(title: &str, note: &str, kind: &str, key: String, target: Target) -> Place {
    Place {
        folded: Folded::new(title, note),
        key,
        title: title.into(),
        note: note.into(),
        kind: kind.into(),
        target,
    }
}

/// All there is to jump to, in the order without a text.
fn collect(app: &App) -> Vec<Place> {
    let signed_in = app.get_signed_in();
    let alone = app.global::<crate::YouTube>().get_alone();
    let mut pages = vec![
        ("Home", "", Target::Tab(0)),
        ("Search", "", Target::Tab(1)),
        ("Your Library", "", Target::Tab(2)),
        ("Downloads", "", Target::Visit(Page::Downloads)),
        ("Recently played", "", Target::Visit(Page::Recent)),
        (
            "Your listening",
            "Statistics",
            Target::Visit(Page::Listening),
        ),
        ("DJ desk", "", Target::Desk),
        ("Settings", "", Target::Settings(0)),
    ];
    // Only Spotify knows about people.
    if signed_in {
        pages.push(("Your profile", "", Target::Profile("")));
        pages.push(("Friends", "", Target::Profile("app:friends")));
    }
    let parts = [
        "Account",
        "Playback",
        "Audio quality",
        "Downloads",
        "Appearance",
        "Content and display",
        "This device",
        "Storage and backup",
        "About",
    ];
    for (i, part) in parts.into_iter().enumerate() {
        pages.push((part, "Settings", Target::Settings(i as i32 + 1)));
    }
    let mut places: Vec<Place> = pages
        .into_iter()
        .map(|(title, note, target)| {
            let key = format!("page:{title}:{note}");
            place(title, note, "Page", key, target)
        })
        .collect();

    let folders = account::folders();
    for folder in &folders.all {
        let (uri, name) = (folder.uri.clone(), folder.name.as_str());
        places.push(place(name, "Folder", "Folder", uri, Target::Open(0)));
    }

    let podcasts = !app.global::<crate::Wishes>().get_hide_podcasts();
    let mut seen = HashSet::new();
    let mut add = |uri: &str, kind: &str, title: &str, by: &str, id: i32| {
        let listed = matches!(kind, "Playlist" | "Album" | "Artist" | "Audiobook")
            || kind == "Podcast" && podcasts;
        if !listed || title.is_empty() || !seen.insert(uri.to_string()) {
            return;
        }
        let note = match by {
            "" => kind.to_string(),
            by => format!("{kind} • {by}"),
        };
        places.push(place(title, &note, kind, uri.into(), Target::Open(id)));
    };
    let kept = library::kept();
    if signed_in || alone || kept.iter().any(|(c, _)| c.uri == LIKED_SONGS) {
        let liked = kept.iter().find(|(c, _)| c.uri == LIKED_SONGS);
        let id = liked.map_or(0, |(c, _)| c.id);
        add(LIKED_SONGS, "Playlist", "Liked Songs", "", id);
    }
    for (c, _) in &kept {
        add(&c.uri, &c.kind, &c.title, &c.artist, c.id);
    }
    account::read(|library| {
        for entry in &library.entries {
            add(
                &entry.uri,
                entry.kind.name(),
                &entry.title,
                &entry.subtitle,
                0,
            );
        }
    });
    places
}

/// Shows the rows for a text.
fn list(app: &App, text: &str) {
    let rows = STATE.with_borrow_mut(|state| {
        let recent: Vec<String> = load(FILE);
        let places = state.places.iter();
        let places = places.map(|p| (p.key.as_str(), &p.folded));
        state.shown = matching(places, text, &recent);
        state.text = text.trim().into();
        let shown = state.shown.iter().map(|&i| &state.places[i]);
        let mut rows: Vec<JumpRow> = shown
            .map(|p| JumpRow {
                title: p.title.as_str().into(),
                note: p.note.as_str().into(),
                kind: p.kind.as_str().into(),
            })
            .collect();
        if !state.text.is_empty() {
            rows.push(JumpRow {
                title: format!("Search for “{}”", state.text).into(),
                note: Default::default(),
                kind: "search".into(),
            });
        }
        rows
    });
    let jump = app.global::<Jump>();
    jump.set_rows(ModelRc::new(VecModel::from(rows)));
    jump.set_current(0);
}

fn choose(c: &Rc<Controller>, app: &App, row: i32) {
    let jump = app.global::<Jump>();
    let (chosen, text) = STATE.with_borrow(|state| {
        let at = usize::try_from(row).ok().and_then(|i| state.shown.get(i));
        let chosen = at.map(|&i| {
            let p = &state.places[i];
            (
                p.key.clone(),
                p.title.clone(),
                p.kind.clone(),
                p.target.clone(),
            )
        });
        (chosen, state.text.clone())
    });
    jump.set_open(false);
    let client = app.global::<Client>();
    client.set_drawer(false);
    client.set_create(false);
    let desk = app.global::<Desk>();
    if desk.get_open() {
        desk.invoke_close();
    }
    pages::uncover(app);
    let Some((key, title, kind, target)) = chosen else {
        if !text.is_empty() {
            client.invoke_switch_tab(1);
            client.set_query(text.as_str().into());
            client.invoke_search(text.into());
        }
        return;
    };
    // Lists and folders are remembered wherever they are opened from.
    if !matches!(target, Target::Open(_)) {
        opened(&key);
    }
    match target {
        Target::Tab(tab) => client.invoke_switch_tab(tab),
        Target::Visit(page) => client.invoke_visit(page),
        Target::Desk => desk.invoke_show(),
        Target::Settings(part) => jump.invoke_settings(part, app.get_page() == Page::Settings),
        Target::Profile(uri) => client.invoke_open_page(uri.into()),
        Target::Open(id) => {
            let entry = crate::Entry {
                uri: key.into(),
                id,
                kind: kind.into(),
                title: title.into(),
                ..Default::default()
            };
            pages::open_entry(c, app, &entry);
        }
    }
}

pub fn connect(app: &App, c: &Rc<Controller>) {
    let jump = app.global::<Jump>();
    let weak = app.as_weak();
    jump.on_show(move || {
        let Some(app) = weak.upgrade() else { return };
        usage::used("jump");
        let places = collect(&app);
        STATE.with_borrow_mut(|state| state.places = places);
        list(&app, "");
        app.global::<Jump>().set_open(true);
    });
    let weak = app.as_weak();
    jump.on_typed(move |text| {
        if let Some(app) = weak.upgrade() {
            list(&app, &text);
        }
    });
    let (weak, c) = (app.as_weak(), c.clone());
    jump.on_choose(move |row| {
        if let Some(app) = weak.upgrade() {
            choose(&c, &app, row);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(titles: &[(&str, &str)], text: &str, recent: &[&str]) -> Vec<String> {
        let folded: Vec<Folded> = titles.iter().map(|(t, n)| Folded::new(t, n)).collect();
        let places = titles.iter().map(|(t, _)| *t).zip(&folded);
        let recent: Vec<String> = recent.iter().map(|key| key.to_string()).collect();
        let order = matching(places, text, &recent);
        order.into_iter().map(|i| titles[i].0.into()).collect()
    }

    #[test]
    fn case_and_accents_do_not_matter() {
        assert_eq!(fold("Ärger CAFÉ Straße"), "arger cafe strasse");
        assert_eq!(fold("Cafe\u{301}"), "cafe");
        assert_eq!(found(&[("Beyoncé", "")], "BEYONCE", &[]), ["Beyoncé"]);
    }

    #[test]
    fn beginnings_of_words_come_first() {
        let all = [
            ("Sunrise", ""),
            ("Late Rise", ""),
            ("Rise", ""),
            ("Calm", "Album • Rise Band"),
            ("Other", ""),
        ];
        let expected = ["Rise", "Late Rise", "Calm", "Sunrise"];
        assert_eq!(found(&all, "rise", &[]), expected);
        assert_eq!(found(&all, "ri la", &[]), ["Late Rise"]);
        assert!(found(&all, "nothing", &[]).is_empty());
    }

    #[test]
    fn what_was_opened_leads_without_a_text() {
        let all = [("a", ""), ("b", ""), ("c", "")];
        assert_eq!(found(&all, " ", &["c", "b"]), ["c", "b", "a"]);
        let mut recent = vec!["b".to_string()];
        assert!(!remember(&mut recent, "b"));
        assert!(remember(&mut recent, "c"));
        assert_eq!(recent, ["c", "b"]);
    }

    #[test]
    fn thousands_are_cut_off() {
        let titles = vec![("song", ""); 5000];
        assert_eq!(found(&titles, "so", &[]).len(), SHOWN);
    }
}
