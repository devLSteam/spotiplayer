//! What the widgets of Android show beyond the track that plays, and what
//! taps on them ask for. They read it from a file, so it is also there while
//! the app is not running. UI thread only.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use serde::Serialize;
use slint::ComponentHandle;
use spotidownloader_core::uri::LIKED_SONGS;
use spotidownloader_core::Line;
use spotidownloader_player::{Command, Item};

use crate::{
    account, jam, pages, platform, playback, recap, worker, App, Client, Controller, Page,
};

/// The highest widget has space for so many songs.
const MOST_NEXT: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Shown {
    /// `None` for what cannot be liked, such as episodes.
    pub liked: Option<bool>,
    /// The colour of the cover as 0xRRGGBB, or 0 without one.
    pub tint: u32,
    pub next: Vec<Next>,
    /// Minutes on the last days, counted from 1970.
    pub days: Vec<(i64, u64)>,
    /// Only if they are synced: when each line starts, and its words.
    pub lyrics: Vec<(u32, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Next {
    title: String,
    artist: String,
    cover: Option<PathBuf>,
}

thread_local! {
    static LAST: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

pub fn next(items: &[Item]) -> Vec<Next> {
    let items = items.iter().take(MOST_NEXT).map(|item| Next {
        title: item.title.clone(),
        artist: item.artist.clone(),
        cover: item.cover_url.as_deref().and_then(worker::any_cover_file),
    });
    items.collect()
}

pub fn synced(lines: &[Line]) -> Vec<(u32, String)> {
    let lines = lines.iter();
    lines
        .filter_map(|line| Some((line.start_ms?, line.text.clone())))
        .collect()
}

/// Call when anything of it may be different.
pub fn publish() {
    if !cfg!(target_os = "android") {
        return;
    }
    let Some(shown) = playback::for_widgets() else {
        return;
    };
    let shown = Shown {
        days: recap::last_days(),
        ..shown
    };
    LAST.with_borrow_mut(|last| {
        if last.as_ref() != Some(&shown) {
            account::save("widgets.json", &shown);
            *last = Some(shown);
            platform::widgets_changed();
        }
    });
}

/// Does what a tap asks for. False if it is something else to play.
pub fn wanted(c: &Rc<Controller>, app: &App, what: &str) -> bool {
    let client = app.global::<Client>();
    let (kind, value) = what.split_once(':').unwrap_or((what, ""));
    match (kind, value) {
        ("page", "search" | "library") => {
            pages::uncover(app);
            client.invoke_switch_tab(if value == "search" { 1 } else { 2 });
        }
        ("page", "listening") => client.invoke_visit(Page::Listening),
        ("page", "jam") => jam::show(c, app),
        ("like", _) => playback::toggle_liked(c, app),
        ("lyrics", _) => playback::show_lyrics_outside(c, app),
        ("jump", index) => {
            if let Ok(index) = index.parse() {
                playback::send(Command::JumpTo(index));
            }
        }
        ("shuffle", "liked") => {
            playback::send(Command::SetShuffle(true));
            pages::play_address(c, app, LIKED_SONGS, "Liked Songs");
        }
        ("open", uri) => {
            pages::open_uri(c, app, uri, "");
            pages::play_address(c, app, uri, "");
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_synced_lines_only() {
        let line = |start_ms, text: &str| Line {
            start_ms,
            text: text.into(),
        };
        let lines = [line(Some(5), "one"), line(None, "two")];
        assert_eq!(synced(&lines), [(5, "one".to_string())]);
    }

    /// `WidgetData.java` reads these names.
    #[test]
    fn writes_what_java_reads() {
        let item = Item {
            title: "A".into(),
            artist: "B".into(),
            ..Default::default()
        };
        let shown = Shown {
            liked: Some(true),
            tint: 0x0a_0b_0c,
            next: next(&[item]),
            days: vec![(20_000, 12)],
            lyrics: vec![(5, "one".into())],
        };
        let json = r#"{"liked":true,"tint":658188,"next":[{"title":"A","artist":"B","cover":null}],"days":[[20000,12]],"lyrics":[[5,"one"]]}"#;
        assert_eq!(serde_json::to_string(&shown).unwrap(), json);
    }
}
