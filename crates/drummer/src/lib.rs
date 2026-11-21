//! Virtual drummer core. Pure library: no audio, no plugin API, no allocation after `new`.
//!
//! Round 0 content: a free-running clock that takes a start tempo and bar phase once and then
//! keeps its own time, a kick on every beat and one deliberately off-grid ghost hit per bar,
//! all as a sorted queue of note events in absolute sample time.

pub mod engine;
pub mod route;
pub mod transport;

pub use engine::{Engine, NoteEvent};
pub use route::{DRUM_CHANNEL, Role, classify};
pub use transport::{Drummer, TransportSnap};

/// General MIDI kick drum (bass drum 1).
pub const KICK: u8 = 36;
/// General MIDI closed hi-hat, used for the off-grid ghost hit.
pub const HAT: u8 = 42;
