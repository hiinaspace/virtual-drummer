//! Virtual drummer core. Pure library: no audio, no plugin API, no allocation after `new`.
//!
//! Round 1 content: a beat tracker (`tracker`) that keeps the drummer's own clock, bends it
//! toward the player's bass and piano onsets, gives up when the player is erratic and comes
//! back in when a tempo is found again; a kick on every audible beat and a hat on the off-beat,
//! all as a sorted queue of note events in absolute sample time.

pub mod engine;
pub mod route;
pub mod tracker;
pub mod transport;

pub use engine::{Engine, NoteEvent, Output};
pub use route::{DRUM_CHANNEL, Role, classify};
pub use tracker::{
    BeatInfo, Gains, Onset, Prior, TrackState, Tracker, TrackerConfig, TrackerEvent,
};
pub use transport::{Controls, Drummer, TransportSnap};

/// General MIDI kick drum (bass drum 1).
pub const KICK: u8 = 36;
/// General MIDI closed hi-hat (the off-beat).
pub const HAT: u8 = 42;
