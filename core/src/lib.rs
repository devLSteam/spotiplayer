//! Shared logic of the spotiplayer front ends.
//!
//! Reuses the vendored librespot fork that spotifast runs on: the same
//! session, audio-key and `AudioDecrypt` pipeline the player uses, except the
//! decrypted bytes are written to a file instead of being fed to the decoder.
//!
//! Nothing in here prints or terminates the process: failures are returned as
//! [`Error`] and progress is reported as [`Event`]s.

pub mod auth;
pub mod browse;
pub mod canvas;
pub mod casting;
pub mod categories;
mod client;
pub mod cloud;
pub mod connect;
pub mod credits;
pub mod desk;
pub mod download;
mod error;
pub mod folders;
pub mod format;
mod http;
pub mod jam;
pub mod listenbrainz;
pub mod local;
pub mod lrclib;
mod lyrics;
pub mod naming;
pub mod notes;
pub mod party;
pub mod people;
mod pins;
pub mod playlist;
pub mod realtime;
mod redirect;
pub mod remote;
pub mod settings;
pub mod sharing;
pub mod shelf;
pub mod social;
pub mod studio;
mod tags;
pub mod tempo;
pub mod update;
pub mod uri;
pub mod vault;
mod web;
pub mod youtube;

pub use client::{connect, AudioCache, Client, Collection, Details, Job, KeyClaim, Known};
pub use download::{pace_delay, Event, EventSink, Lookup, Options, Saved};
pub use error::{Error, Result};
pub use format::{FormatPreference, Offer, Quality};
pub use http::{fetch_image, online};
pub use lyrics::{time_words, Line, Sung, Word};
pub use tokio_util::sync::CancellationToken;
