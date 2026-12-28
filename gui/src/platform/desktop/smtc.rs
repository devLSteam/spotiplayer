//! Shows what plays in the media controls of Windows and takes the media keys.

use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::OnceLock;

use windows::core::{factory, Result, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs as Moved,
    SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs as Pressed,
    SystemMediaTransportControlsTimelineProperties as Timeline,
};
use windows::Storage::StorageFile;
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

use super::super::{NowPlaying, Remote};

/// They belong to the window. `None` if there are none.
static CONTROLS: OnceLock<Option<SystemMediaTransportControls>> = OnceLock::new();

/// Gets the controls once the window is there. Only on its thread.
pub fn attach(window: impl FnOnce() -> Option<isize>) {
    if CONTROLS.get().is_some() {
        return;
    }
    let Some(window) = window() else { return };
    let controls = controls_of(window);
    let controls = controls.inspect_err(|e| log::warn!("no media controls: {e}"));
    let _ = CONTROLS.set(controls.ok());
}

/// Shows each state until there are no more. Blocking.
pub fn run(states: Receiver<Option<NowPlaying>>, command: fn(Remote)) {
    let mut shown = None;
    let mut connected = false;
    for now in states {
        let controls = match CONTROLS.get() {
            Some(Some(controls)) => controls,
            Some(None) => return,
            None => continue,
        };
        if !connected {
            if let Err(e) = connect(controls, command) {
                return log::warn!("no media keys: {e}");
            }
            connected = true;
        }
        if let Err(e) = show(controls, shown.as_ref(), now.as_ref()) {
            log::warn!("cannot show what is playing: {e}");
        }
        shown = now;
    }
}

fn controls_of(window: isize) -> Result<SystemMediaTransportControls> {
    let interop = factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
    // SAFETY: a window that is gone is only an error.
    unsafe { interop.GetForWindow(HWND(window as *mut _)) }
}

fn connect(controls: &SystemMediaTransportControls, command: fn(Remote)) -> Result<()> {
    controls.SetIsPlayEnabled(true)?;
    controls.SetIsPauseEnabled(true)?;
    controls.SetIsNextEnabled(true)?;
    controls.SetIsPreviousEnabled(true)?;
    controls.ButtonPressed(&TypedEventHandler::<_, Pressed>::new(move |_, event| {
        match event.ok()?.Button()? {
            Button::Play => command(Remote::Play),
            Button::Pause | Button::Stop => command(Remote::Pause),
            Button::Next => command(Remote::Next),
            Button::Previous => command(Remote::Previous),
            _ => {}
        }
        Ok(())
    }))?;
    controls.PlaybackPositionChangeRequested(&TypedEventHandler::<_, Moved>::new(
        move |_, event| {
            let ms = event.ok()?.RequestedPlaybackPosition()?.Duration / TICKS;
            command(Remote::Seek(ms.clamp(0, u32::MAX.into()) as u32));
            Ok(())
        },
    ))?;
    Ok(())
}

/// In a millisecond.
const TICKS: i64 = 10_000;

fn span(ms: u32) -> TimeSpan {
    TimeSpan {
        Duration: i64::from(ms) * TICKS,
    }
}

fn show(
    controls: &SystemMediaTransportControls,
    old: Option<&NowPlaying>,
    now: Option<&NowPlaying>,
) -> Result<()> {
    controls.SetIsEnabled(now.is_some())?;
    let Some(now) = now else {
        controls.SetPlaybackStatus(MediaPlaybackStatus::Closed)?;
        return controls.DisplayUpdater()?.ClearAll();
    };
    let texts = |now: &NowPlaying| {
        let texts = (now.title.clone(), now.artist.clone(), now.album.clone());
        (texts, now.cover.clone())
    };
    if old.map(texts) != Some(texts(now)) {
        let display = controls.DisplayUpdater()?;
        display.ClearAll()?;
        display.SetType(MediaPlaybackType::Music)?;
        let music = display.MusicProperties()?;
        music.SetTitle(&HSTRING::from(&now.title))?;
        music.SetArtist(&HSTRING::from(&now.artist))?;
        music.SetAlbumTitle(&HSTRING::from(&now.album))?;
        if let Some(cover) = &now.cover {
            let shown = thumbnail(cover).and_then(|cover| display.SetThumbnail(&cover));
            if let Err(e) = shown {
                log::warn!("cannot show the cover: {e}");
            }
        }
        display.Update()?;
    }
    controls.SetPlaybackStatus(if now.playing {
        MediaPlaybackStatus::Playing
    } else {
        MediaPlaybackStatus::Paused
    })?;
    let time = Timeline::new()?;
    time.SetStartTime(span(0))?;
    time.SetMinSeekTime(span(0))?;
    time.SetEndTime(span(now.duration_ms))?;
    time.SetMaxSeekTime(span(now.duration_ms))?;
    time.SetPosition(span(now.position_ms.min(now.duration_ms)))?;
    controls.UpdateTimelineProperties(&time)
}

fn thumbnail(cover: &Path) -> Result<RandomAccessStreamReference> {
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(cover))?.join()?;
    RandomAccessStreamReference::CreateFromFile(&file)
}
