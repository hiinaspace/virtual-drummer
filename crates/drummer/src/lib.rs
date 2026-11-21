//! Virtual drummer core. Pure library: no audio, no plugin API, no allocation after `new`.
//!
//! A beat tracker (`tracker`) keeps the drummer's own clock, bends it toward the player's bass
//! and piano onsets, gives up when the player is erratic and comes back in when a tempo is
//! found again. The `planner` plays a pattern library (`patterns`) on that clock, bar by bar,
//! driven by Energy and by pad cues, all as a sorted queue of note events in absolute sample
//! time.

pub mod engine;
pub mod patterns;
pub mod planner;
pub mod route;
pub mod tracker;
pub mod transport;

pub use engine::{Engine, NoteEvent, Output, Pad};
pub use patterns::Style;
pub use planner::{
    BarKind, CueAction, CueKind, CueQuantize, DEFAULT_PAD_NOTES, PlanCtl, PlanEvent, Planner,
};
pub use route::{DRUM_CHANNEL, Role, classify};
pub use tracker::{
    BeatInfo, Gains, Onset, Prior, TrackState, Tracker, TrackerConfig, TrackerEvent,
};
pub use transport::{Controls, Drummer, TransportSnap};

pub use patterns::{HAT, KICK};
