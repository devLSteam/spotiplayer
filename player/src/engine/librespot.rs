//! What librespot says, and where its sound goes.

use librespot_playback::audio_backend::{Sink, SinkResult};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::SAMPLE_RATE;

use super::*;

pub(super) fn is_song(item: &Item) -> bool {
    !item.spoken && !item.uri.starts_with("spotify:episode:")
}

pub(super) fn translate(event: PlayerEvent) -> Option<(String, News)> {
    use PlayerEvent as E;
    let (uri, news) = match event {
        E::Playing {
            track_id,
            position_ms,
            ..
        }
        | E::PositionCorrection {
            track_id,
            position_ms,
            ..
        } => (track_id, News::Playing(position_ms)),
        E::Paused {
            track_id,
            position_ms,
            ..
        } => (track_id, News::Paused(position_ms)),
        E::Seeked {
            track_id,
            position_ms,
            ..
        } => (track_id, News::Seeked(position_ms)),
        E::TimeToPreloadNextTrack { track_id, .. } => (track_id, News::NearEnd),
        E::EndOfTrack { track_id, .. } => (track_id, News::Ended),
        E::Unavailable { track_id, .. } => (track_id, News::Unavailable),
        E::AudioKeyUnavailable { track_id, .. } => (track_id, News::Refused),
        _ => return None,
    };
    Some((uri.to_uri(), news))
}

/// librespot's way to the speaker.
pub(super) struct Output(pub(super) Arc<Speaker>);

impl Sink for Output {
    fn start(&mut self) -> SinkResult<()> {
        self.0.open();
        Ok(())
    }

    // Must not fail, as librespot ends the process then.
    fn stop(&mut self) -> SinkResult<()> {
        self.0.close();
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        use librespot_playback::audio_backend::SinkError;
        let samples = packet
            .samples()
            .map_err(|e| SinkError::OnWrite(e.to_string()))?;
        if self.0.write(&converter.f64_to_f32(samples), SAMPLE_RATE) {
            Ok(())
        } else {
            Err(SinkError::NotConnected("no sound output".into()))
        }
    }
}
