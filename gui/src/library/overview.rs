//! What is downloading, not finished and done.

use std::rc::Rc;

use slint::{Color, Model, ModelRc, VecModel};
use spotiplayer_core::uri::LIKED_SONGS;

use super::{apply, collections, tracks_of, LIBRARY};
use crate::{App, Collection, Track, TrackState};

/// Fills the page with the downloads: the running one, then what failed and
/// what waits.
fn show_downloads(app: &App, mut open: Vec<Track>, current: Option<(Track, Color)>) {
    use slint::ComponentHandle;
    const MAX_SHOWN: usize = 100;
    thread_local! {
        static SHOWN: Rc<VecModel<Track>> = Rc::default();
    }
    open.sort_by_key(|track| track.state != TrackState::Failed);
    open.splice(0..0, current.map(|(track, _)| track));
    let downloads = app.global::<crate::DownloadList>();
    downloads.set_hidden(open.len().saturating_sub(MAX_SHOWN) as i32);
    open.truncate(MAX_SHOWN);
    let model = SHOWN.with(Rc::clone);
    if model.row_count() == open.len() {
        for (index, track) in open.into_iter().enumerate() {
            if model.row_data(index).as_ref() != Some(&track) {
                model.set_row_data(index, track);
            }
        }
    } else {
        model.set_vec(open);
    }
    if downloads.get_tracks().row_count() == 0 && model.row_count() > 0 {
        downloads.set_tracks(ModelRc::from(model));
    }
}

#[derive(Default, Clone, Copy)]
struct Counts {
    total: usize,
    done: usize,
    failed: usize,
    /// Waiting or running.
    open: usize,
}

impl Counts {
    fn add(&mut self, state: TrackState) {
        self.total += 1;
        match state {
            TrackState::Done => self.done += 1,
            TrackState::Failed => self.failed += 1,
            TrackState::Waiting | TrackState::Active => self.open += 1,
            TrackState::Idle | TrackState::Cancelled => {}
        }
    }

    fn status(&self) -> String {
        if self.done + self.failed + self.open == 0 {
            return String::new();
        }
        if self.done == self.total {
            return "Downloaded".to_string();
        }
        let mut text = format!("{} of {} downloaded", self.done, self.total);
        if self.failed > 0 {
            text += &format!(", {} failed", self.failed);
        }
        text
    }
}

/// Sorts by what is left to do: running, unfinished and finished collections,
/// each with the newest first and a heading if there are several groups.
fn grouped(mut collections: Vec<Collection>) -> Vec<Collection> {
    const HEADINGS: [&str; 3] = ["Downloading", "Not finished", "Downloaded"];
    let group = |c: &Collection| match (c.busy, c.done) {
        (true, _) => 0,
        (false, false) => 1,
        (false, true) => 2,
    };
    collections.sort_by_key(|c| (group(c), std::cmp::Reverse(c.id)));
    let mut last = None;
    let several = collections.first().map(group) != collections.last().map(group);
    // A single group needs no title, unless everything is finished.
    let titled = several || collections.first().is_some_and(|c| group(c) == 2);
    for collection in &mut collections {
        let current = Some(group(collection));
        collection.heading = match current {
            Some(index) if titled && current != last => HEADINGS[index].into(),
            _ => Default::default(),
        };
        last = current;
    }
    collections
}

/// Recomputes everything derived from the track states.
pub fn refresh(app: &App) {
    let mut all = Counts::default();
    let mut partial = 0.0;
    let mut current = None;
    let mut ended = Vec::new();
    let mut open: Vec<Track> = Vec::new();
    for collection in collections().iter() {
        let mut counts = Counts::default();
        let mut active = 0.0;
        let mut earlier = 0;
        for track in tracks_of(collection.id)
            .iter()
            .flat_map(|model| model.iter())
        {
            // Nobody can download these.
            if track.local {
                continue;
            }
            counts.add(track.state);
            if LIBRARY.with_borrow(|library| library.earlier.contains(&track.id)) {
                earlier += 1;
            }
            if track.state == TrackState::Active {
                partial += track.progress;
                active += track.progress;
                current = Some((track, collection.tint));
            } else if matches!(track.state, TrackState::Waiting | TrackState::Failed) {
                open.push(track);
            }
        }
        let status = counts.status();
        let progress = match counts.total {
            0 => 0.0,
            total => (counts.done as f32 + active) / total as f32,
        };
        let busy = counts.open > 0;
        let done = counts.total > 0 && counts.done == counts.total;
        if collection.status != status
            || collection.busy != busy
            || collection.done != done
            || collection.progress != progress
            || collection.failed_count != counts.failed as i32
        {
            if collection.busy && !busy && collection.kind == "Playlist" {
                ended.push(collection.id);
            }
            apply(app, collection.id, |c| {
                c.status = status.into();
                c.busy = busy;
                c.done = done;
                c.saved = counts.done > 0;
                c.failed_count = counts.failed as i32;
                c.progress = progress;
            });
        }
        // Collections without any download do not count as remaining work.
        if counts.done + counts.failed + counts.open > 0 {
            all.done += counts.done.saturating_sub(earlier);
            all.failed += counts.failed;
            all.open += counts.open;
        }
    }

    let model = collections();
    let old: Vec<Collection> = model.iter().collect();
    let new = grouped(old.clone());
    let same = |(a, b): (&Collection, &Collection)| a.id == b.id && a.heading == b.heading;
    if !old.iter().zip(&new).all(same) {
        model.set_vec(new);
    }

    crate::pages::library_changed(app);
    all.total = all.done + all.failed + all.open;
    app.set_summary(all.status().into());
    app.set_failed_total(all.failed as i32);
    app.set_has_liked(
        LIBRARY.with_borrow(|library| library.sources.values().any(|(uri, _)| uri == LIKED_SONGS)),
    );
    let finished = app.get_busy() && all.open == 0;
    app.set_busy(all.open > 0);
    app.set_total_progress(if all.total == 0 {
        0.0
    } else {
        ((all.done + all.failed) as f32 + partial) / all.total as f32
    });
    show_downloads(app, open, current);
    crate::update_work(app);
    let on_playlist = LIBRARY.with_borrow(|library| library.on_playlist.clone());
    if let Some(on_playlist) = on_playlist {
        ended.into_iter().for_each(|id| on_playlist(id));
    }
    if finished {
        let on_finished = LIBRARY.with_borrow(|library| library.on_finished.clone());
        if let Some(on_finished) = on_finished {
            on_finished();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(states: &[TrackState]) -> String {
        let mut counts = Counts::default();
        states.iter().for_each(|state| counts.add(*state));
        counts.status()
    }

    #[test]
    fn describes_the_state() {
        use TrackState::*;
        assert_eq!(status(&[]), "");
        assert_eq!(status(&[Idle, Idle]), "");
        assert_eq!(status(&[Done, Done]), "Downloaded");
        assert_eq!(status(&[Done, Active, Waiting]), "1 of 3 downloaded");
        assert_eq!(status(&[Done, Failed]), "1 of 2 downloaded, 1 failed");
    }

    #[test]
    fn groups_collections_by_what_is_left() {
        let collection = |id, busy, done| Collection {
            id,
            busy,
            done,
            ..Default::default()
        };
        let list = |sample: Vec<Collection>| -> Vec<(i32, String)> {
            let rows = grouped(sample).into_iter();
            rows.map(|c| (c.id, c.heading.to_string())).collect()
        };
        let row = |id, heading: &str| (id, heading.to_string());
        assert_eq!(
            list(vec![
                collection(5, false, true),
                collection(4, false, false),
                collection(3, true, false),
                collection(2, false, true),
                collection(1, false, false),
            ]),
            [
                row(3, "Downloading"),
                row(4, "Not finished"),
                row(1, ""),
                row(5, "Downloaded"),
                row(2, ""),
            ]
        );
        assert_eq!(list(vec![collection(1, false, false)]), [row(1, "")]);
        assert_eq!(
            list(vec![collection(1, false, true)]),
            [row(1, "Downloaded")]
        );
        assert!(list(vec![]).is_empty());
    }
}
