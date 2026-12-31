//! Lists whose songs are mixed into each other: which ones, and how one song
//! goes over into the next where the user chose that. UI thread only.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use slint::{Color, ComponentHandle};
use spotiplayer_player::{Kind, Mix as Plan, Song, Transition};

use crate::account::{load, save};
use crate::menu::{Menu, Target};
use crate::tempo::{self, Order};
use crate::{library, playback, App, Controller, Icons, Mix, MixSong, Sheet};

const FILE: &str = "mix.json";
/// So many of the next songs the player knows about.
const AHEAD: usize = 20;

const KINDS: [(Kind, &str); 6] = [
    (Kind::Auto, "Auto"),
    (Kind::Fade, "Fade"),
    (Kind::Rise, "Rise"),
    (Kind::Echo, "Echo"),
    (Kind::Cut, "Cut"),
    (Kind::None, "None"),
];
const BARS: [u32; 5] = [0, 1, 2, 4, 8];

/// What is kept, also in a backup.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    /// The addresses of the lists.
    lists: HashSet<String>,
    /// By the addresses of both songs.
    chosen: HashMap<String, HashMap<String, Transition>>,
}

impl Kept {
    fn transition(&self, from: &str, to: &str) -> Transition {
        let chosen = self.chosen.get(from).and_then(|next| next.get(to));
        chosen.copied().unwrap_or_default()
    }

    fn choose(&mut self, from: &str, to: &str, transition: Transition) {
        let next = self.chosen.entry(from.into()).or_default();
        match transition == Transition::default() {
            true => next.remove(to),
            false => next.insert(to.into(), transition),
        };
        if next.is_empty() {
            self.chosen.remove(from);
        }
    }

    fn merge(&mut self, other: Self) {
        self.lists.extend(other.lists);
        for (from, next) in other.chosen {
            let known = self.chosen.entry(from).or_default();
            for (to, transition) in next {
                known.entry(to).or_insert(transition);
            }
        }
    }
}

struct State {
    kept: Kept,
    /// Spotify is being asked about these.
    asked: HashSet<String>,
    /// What the player was told last.
    told: Option<Plan>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State {
        kept: load(FILE),
        asked: HashSet::new(),
        told: None,
    });
}

pub fn is_on(list: &str) -> bool {
    STATE.with_borrow(|state| state.kept.lists.contains(list))
}

fn has_length(kind: Kind) -> bool {
    !matches!(kind, Kind::Cut | Kind::None)
}

fn bars_text(bars: u32) -> String {
    match bars {
        0 => "Auto length".into(),
        1 => "1 bar".into(),
        bars => format!("{bars} bars"),
    }
}

fn text(transition: Transition) -> String {
    let name = KINDS.iter().find(|(kind, _)| *kind == transition.kind);
    let name = name.map_or("", |(_, name)| *name);
    match transition.bars {
        bars if bars > 0 && has_length(transition.kind) => {
            format!("{name} • {}", bars_text(bars))
        }
        _ => name.into(),
    }
}

/// Neighbours on the wheel of keys look alike, and minor is paler than major.
fn tint(camelot: &str) -> Color {
    const HUES: [f32; 12] = [
        165.0, 130.0, 80.0, 45.0, 18.0, 356.0, 336.0, 306.0, 272.0, 235.0, 210.0, 187.0,
    ];
    let number = camelot.trim_end_matches(['A', 'B']).parse::<usize>();
    let number = number.ok().and_then(|n| n.checked_sub(1));
    let Some(hue) = number.and_then(|number| HUES.get(number)) else {
        return Color::from_rgb_u8(200, 200, 200);
    };
    Color::from_hsva(
        *hue,
        if camelot.ends_with('A') { 0.32 } else { 0.5 },
        1.0,
        1.0,
    )
}

/// Rows and the player look again.
pub fn refresh(app: &App) {
    let mix = app.global::<Mix>();
    mix.set_version(mix.get_version().wrapping_add(1));
}

/// More is known about some songs.
pub fn learned(app: &App) {
    STATE.with_borrow_mut(|state| state.asked.clear());
    refresh(app);
    tell();
}

fn ask(mut uris: Vec<String>) {
    STATE.with_borrow_mut(|state| {
        uris.retain(|uri| tempo::known(uri).is_none() && state.asked.insert(uri.clone()));
    });
    if !uris.is_empty() {
        playback::with_controller(|c| tempo::find(c, uris, learned));
    }
}

/// These rows of the opened list are on the screen.
pub fn shown(app: &App, uris: impl Iterator<Item = String>) {
    if is_on(&app.get_open().uri) {
        ask(uris.collect());
    }
}

/// Another song plays or follows.
pub fn follow() {
    let Some((context, uris)) = playback::coming(AHEAD) else {
        return;
    };
    tell();
    if is_on(&context) {
        ask(uris);
    }
}

/// Lets the player know what it needs for the next songs.
fn tell() {
    let coming = playback::coming(AHEAD);
    let coming = coming.filter(|(context, _)| is_on(context));
    let plan = coming.map(|(context, uris)| {
        STATE.with_borrow(|state| {
            let chosen = uris.iter().filter_map(|uri| {
                let next = state.kept.chosen.get(uri)?;
                Some((uri.clone(), next.clone()))
            });
            let songs = uris.iter().filter_map(|uri| {
                let tempo = tempo::known(uri)?;
                let (bpm, camelot) = (tempo.bpm, tempo.camelot);
                Some((uri.clone(), Song { bpm, camelot }))
            });
            Plan {
                context,
                chosen: chosen.collect(),
                songs: songs.collect(),
            }
        })
    });
    let news = STATE.with_borrow_mut(|state| {
        let news = state.told != plan;
        state.told.clone_from(&plan);
        news
    });
    if news {
        playback::set_mix(plan);
    }
}

fn changed(app: &App) {
    STATE.with_borrow(|state| save(FILE, &state.kept));
    refresh(app);
    follow();
    playback::show_tempo(app);
}

pub fn kept() -> Kept {
    STATE.with_borrow(|state| state.kept.clone())
}

/// Takes over what the account says.
pub fn replace(app: &App, kept: Kept) {
    STATE.with_borrow_mut(|state| state.kept = kept);
    changed(app);
}

pub fn merge(app: &App, kept: Kept) {
    STATE.with_borrow_mut(|state| state.kept.merge(kept));
    changed(app);
}

fn choose_menu(app: &App, from: &str, to: &str) {
    let now = STATE.with_borrow(|state| state.kept.transition(from, to));
    let icons = app.global::<Icons>();
    let mut menu = Menu::default();
    for (kind, name) in KINDS {
        let icon = match kind {
            Kind::Auto => icons.get_auto(),
            Kind::None => icons.get_close(),
            _ => icons.get_mix(),
        };
        menu.add(name, icon, name);
        menu.mark_last(kind == now.kind);
    }
    if has_length(now.kind) {
        for bars in BARS {
            menu.add(&bars.to_string(), icons.get_timer(), &bars_text(bars));
            menu.mark_last(bars == now.bars);
        }
    }
    let title = |uri: &str| library::item(uri).map_or_else(String::new, |item| item.title);
    let sheet = app.global::<Sheet>();
    let song = library::by_song(from).and_then(library::track);
    sheet.set_cover(song.map(|track| track.cover).unwrap_or_default());
    sheet.set_title("Transition".into());
    sheet.set_subtitle(format!("{} → {}", title(from), title(to)).into());
    menu.show(app, Target::Transition(from.into(), to.into()));
}

pub fn chosen(app: &App, from: &str, to: &str, action: &str) {
    STATE.with_borrow_mut(|state| {
        let mut transition = state.kept.transition(from, to);
        if let Some((kind, _)) = KINDS.iter().find(|(_, name)| *name == action) {
            transition.kind = *kind;
        } else if let Ok(bars) = action.parse() {
            transition.bars = bars;
        }
        if !has_length(transition.kind) {
            transition.bars = 0;
        }
        state.kept.choose(from, to, transition);
    });
    changed(app);
}

pub fn connect(app: &App, controller: &Rc<Controller>) {
    let mix = app.global::<Mix>();
    mix.on_is_on(|list, _| is_on(&list));
    mix.on_is_sorted(|list, _| tempo::order_of(&list) == Order::Mix);
    mix.on_song(|uri, _| {
        let known = tempo::known(&uri).unwrap_or_default();
        MixSong {
            bpm: tempo::short_text(&uri).into(),
            tint: tint(&known.camelot),
            key: known.camelot.into(),
        }
    });
    mix.on_transition(|from, to, _| {
        text(STATE.with_borrow(|state| state.kept.transition(&from, &to))).into()
    });
    let weak = app.as_weak();
    mix.on_toggle(move || {
        let Some(app) = weak.upgrade() else { return };
        let list = app.get_open().uri.to_string();
        STATE.with_borrow_mut(|state| {
            if !state.kept.lists.remove(&list) {
                crate::usage::used("mix");
                state.kept.lists.insert(list);
            }
        });
        changed(&app);
        library::look_again(&app);
    });
    let c = controller.clone();
    mix.on_sort(move || {
        let Some(app) = c.app.upgrade() else { return };
        let list = app.get_open();
        let order = match tempo::order_of(&list.uri) {
            Order::Mix => Order::Own,
            _ => Order::Mix,
        };
        tempo::sort(&c, &app, list.id, order);
    });
    let weak = app.as_weak();
    mix.on_choose(move |from, to| {
        if let Some(app) = weak.upgrade() {
            choose_menu(&app, &from, &to);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_what_was_chosen() {
        let mut kept = Kept::default();
        let echo = Transition {
            kind: Kind::Echo,
            bars: 2,
        };
        kept.choose("a", "b", echo);
        assert_eq!(kept.transition("a", "b"), echo);
        assert_eq!(kept.transition("b", "a"), Transition::default());
        let read = serde_json::to_string(&kept).unwrap();
        assert_eq!(serde_json::from_str::<Kept>(&read).unwrap(), kept);
        // What is here counts more than what comes from a backup.
        let mut here = Kept::default();
        let cut = Transition {
            kind: Kind::Cut,
            bars: 0,
        };
        here.choose("a", "b", cut);
        kept.lists.insert("list".into());
        here.merge(kept.clone());
        assert_eq!(here.transition("a", "b"), cut);
        assert!(here.lists.contains("list"));
        kept.choose("a", "b", Transition::default());
        assert!(kept.chosen.is_empty());
    }

    #[test]
    fn names_transitions() {
        let transition = |kind, bars| text(Transition { kind, bars });
        assert_eq!(transition(Kind::Auto, 0), "Auto");
        assert_eq!(transition(Kind::Rise, 4), "Rise • 4 bars");
        assert_eq!(transition(Kind::Cut, 4), "Cut");
    }

    #[test]
    fn every_key_has_a_color() {
        let mut seen = Vec::new();
        for number in 1..=12 {
            for letter in ["A", "B"] {
                let color = tint(&format!("{number}{letter}"));
                assert!(!seen.contains(&color));
                seen.push(color);
            }
        }
        for odd in ["", "A", "0A", "13B", "é"] {
            tint(odd);
        }
    }
}
