//! How large downloads will be.

use slint::{Model, SharedString};
use spotiplayer_core::{FormatPreference, Offer, Quality};

use super::{apply, collections, owner_of, startable, tracks_of, update_track, LIBRARY};
use crate::{App, TrackState};

/// Roughly how many bytes are needed to download the rest of a collection,
/// or only of some tracks, after what is already waiting.
pub fn needed(collection_id: i32, only: Option<&[i32]>) -> u64 {
    // Until Spotify has answered, a song is taken to be 3:30 long.
    let (format, quality) = LIBRARY.with_borrow(|library| library.choice);
    let usual = Offer::sample(210_000)
        .estimate(format, quality)
        .unwrap_or(0);
    let mut sum = 0;
    for collection in collections().iter() {
        for track in tracks_of(collection.id).iter().flat_map(|m| m.iter()) {
            let open = matches!(track.state, TrackState::Waiting | TrackState::Active);
            let wanted = collection.id == collection_id
                && startable(track.state)
                && only.is_none_or(|ids| ids.contains(&track.id));
            if open || wanted {
                sum += estimate(track.id).unwrap_or(usual);
            }
        }
    }
    sum
}

pub(super) fn estimate(track_id: i32) -> Option<u64> {
    LIBRARY.with_borrow(|library| {
        let (format, quality) = library.choice;
        library.offers.get(&track_id)?.estimate(format, quality)
    })
}

/// Remembers what is offered for a track and shows how large it will be.
#[doc(hidden)]
pub fn set_offer(app: &App, track_id: i32, offer: Offer) {
    let Some(owner) = owner_of(track_id) else {
        return;
    };
    LIBRARY.with_borrow_mut(|library| library.offers.insert(track_id, offer));
    let size = estimate(track_id);
    update_track(app, track_id, |track| track.size = size_text(size));
    show_total(app, owner);
}

/// Applies the chosen format and quality to all sizes on screen.
pub fn set_choice(app: &App, format: FormatPreference, quality: Quality) {
    let choice = (format, quality);
    if LIBRARY.with_borrow_mut(|library| std::mem::replace(&mut library.choice, choice)) == choice {
        return;
    }
    for collection in collections().iter() {
        show_sizes(app, collection.id);
    }
}

pub(super) fn show_sizes(app: &App, collection_id: i32) {
    let Some(model) = tracks_of(collection_id) else {
        return;
    };
    for (index, mut track) in model.iter().enumerate() {
        let size = size_text(estimate(track.id));
        if track.size != size {
            track.size = size;
            model.set_row_data(index, track);
        }
    }
    show_total(app, collection_id);
}

pub(super) fn show_total(app: &App, collection_id: i32) {
    let Some(model) = tracks_of(collection_id) else {
        return;
    };
    let known: Vec<u64> = model.iter().filter_map(|t| estimate(t.id)).collect();
    let size = size_text(total(&known, model.row_count()));
    apply(app, collection_id, |c| c.size = size);
}

/// Long playlists only have details for the first tracks; the others are
/// assumed to be as large as those on average.
pub(super) fn total(known: &[u64], tracks: usize) -> Option<u64> {
    let average = known.iter().sum::<u64>().checked_div(known.len() as u64)?;
    Some(average * tracks as u64)
}

pub fn size_text(bytes: Option<u64>) -> SharedString {
    match bytes.map(|b| b as f64 / (1024.0 * 1024.0)) {
        None => Default::default(),
        Some(mb) if mb >= 1000.0 => format!("≈ {:.1} GB", mb / 1024.0).into(),
        Some(mb) if mb >= 100.0 => format!("≈ {mb:.0} MB").into(),
        Some(mb) => format!("≈ {mb:.1} MB").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_sizes() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(total(&[], 5), None);
        assert_eq!(total(&[8 * MB, 10 * MB], 4), Some(36 * MB));
        assert_eq!(size_text(None), "");
        assert_eq!(size_text(Some(8 * MB + MB / 2)), "≈ 8.5 MB");
        assert_eq!(size_text(Some(250 * MB)), "≈ 250 MB");
        assert_eq!(size_text(Some(1536 * MB)), "≈ 1.5 GB");
    }
}
