//! Plays Spotify's audio and earlier downloads.
//!
//! [`Machine`] decides what happens and can be tested on its own. [`Engine`]
//! runs it: it takes [`Command`]s and reports [`Event`]s.

mod beats;
pub mod cast;
mod deck;
mod engine;
mod equalizer;
mod files;
mod machine;
mod mix;
mod queue;
mod shots;
mod speaker;
mod stretch;
mod studio;
pub mod together;
mod watch;

pub use engine::{Engine, Event, Hooks, Snapshot, Streaming};
pub use equalizer::{Gains, BANDS, MOST};
pub use files::{Media, Wanted, BLOCKED};
pub use machine::{Action, Command, Context, Item, Machine, News, Status};
pub use mix::{tempo_distance, Key, Kind, Mix, Song, Transition};
pub use queue::{Queue, Repeat};
pub use watch::{Levels, Watch, WAVE};
