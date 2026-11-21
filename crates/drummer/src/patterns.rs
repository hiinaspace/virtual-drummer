//! The pattern library: one bar of 16 steps (sixteenth notes) per pattern, as static data.
//!
//! Step `s` sits in beat `s / 4` at `(s % 4) / 4` of the beat. The planner maps that position
//! through the swing curve, so step 2 of each beat is the swung off-beat eighth and steps 1 and
//! 3 follow it. Velocities are authored for energy 1.0 and scaled by the planner.
//!
//! Each style has four energy layers that differ in orchestration (not only in velocity), two
//! variants (A, B) per layer, three one-bar fills, one half-bar fill (steps 8..16), a pickup
//! (the last beat, steps 12..16), and an ending bar. The final hit of an ending is generic.

pub const KICK: u8 = 36;
pub const SIDE_STICK: u8 = 37;
pub const SNARE: u8 = 38;
pub const TOM_LO: u8 = 41;
pub const HAT: u8 = 42;
pub const PEDAL_HAT: u8 = 44;
pub const TOM_MID: u8 = 45;
pub const OPEN_HAT: u8 = 46;
pub const TOM_HI: u8 = 48;
pub const CRASH: u8 = 49;
pub const RIDE: u8 = 51;
pub const RIDE_BELL: u8 = 53;

/// How a hit takes part in the energy-driven dropout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    /// Always played.
    Core,
    /// Played with probability `p`, more often at high energy (comping, extra kicks).
    Opt,
    /// A ghost note: probability `p`, scaled up steeply with energy.
    Ghost,
}

/// Which bars of the phrase a hit belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bars {
    Any,
    /// First, third, ... bar of the phrase.
    Even,
    /// Second, fourth, ... bar of the phrase.
    Odd,
    /// Only the first bar of a phrase.
    First,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub step: u8,
    pub key: u8,
    /// MIDI velocity at energy 1.0.
    pub vel: u8,
    pub kind: HitKind,
    /// Percent chance for `Opt` and `Ghost`.
    pub p: u8,
    pub bars: Bars,
}

const fn c(step: u8, key: u8, vel: u8) -> Hit {
    Hit {
        step,
        key,
        vel,
        kind: HitKind::Core,
        p: 100,
        bars: Bars::Any,
    }
}
const fn o(step: u8, key: u8, vel: u8, p: u8) -> Hit {
    Hit {
        step,
        key,
        vel,
        kind: HitKind::Opt,
        p,
        bars: Bars::Any,
    }
}
const fn g(step: u8, key: u8, vel: u8, p: u8) -> Hit {
    Hit {
        step,
        key,
        vel,
        kind: HitKind::Ghost,
        p,
        bars: Bars::Any,
    }
}
const fn even(h: Hit) -> Hit {
    Hit {
        bars: Bars::Even,
        ..h
    }
}
const fn odd(h: Hit) -> Hit {
    Hit {
        bars: Bars::Odd,
        ..h
    }
}
const fn first(h: Hit) -> Hit {
    Hit {
        bars: Bars::First,
        ..h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Swing,
    Bossa,
    Straight,
}

impl Style {
    pub const ALL: [Style; 3] = [Style::Swing, Style::Bossa, Style::Straight];

    pub fn name(self) -> &'static str {
        match self {
            Style::Swing => "swing",
            Style::Bossa => "bossa",
            Style::Straight => "straight",
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Style::Swing => 0,
            Style::Bossa => 1,
            Style::Straight => 2,
        }
    }

    pub fn from_code(c: u8) -> Style {
        match c {
            1 => Style::Bossa,
            2 => Style::Straight,
            _ => Style::Swing,
        }
    }

    pub fn from_name(s: &str) -> Option<Style> {
        Some(match s {
            "swing" => Style::Swing,
            "bossa" => Style::Bossa,
            "straight" => Style::Straight,
            _ => return None,
        })
    }

    pub fn data(self) -> &'static StyleData {
        match self {
            Style::Swing => &SWING,
            Style::Bossa => &BOSSA,
            Style::Straight => &STRAIGHT,
        }
    }
}

pub struct StyleData {
    /// Off-beat position of the swung eighth as a fraction of the beat (0.5 = straight).
    pub swing: f32,
    /// Timing humanization: each hit is late by 0..2x this many milliseconds.
    pub jitter_ms: f32,
    /// Velocity humanization, relative (0.06 = plus or minus 6 %).
    pub vel_jitter: f32,
    /// `layers[layer][variant]`.
    pub layers: [[&'static [Hit]; 2]; 4],
    /// Full-bar fills (they include the first half of the bar).
    pub fills: [&'static [Hit]; 3],
    /// Half-bar fill: steps 8..16, over the first half of the groove.
    pub half_fill: &'static [Hit],
    /// The last beat before a return from a break (steps 12..16).
    pub pickup: &'static [Hit],
    /// The last bar of an ending; the final hit follows on the next downbeat.
    pub ending: &'static [Hit],
}

// ---- swing -----------------------------------------------------------------------------

static SW_L0A: &[Hit] = &[
    c(0, RIDE, 48),
    c(4, RIDE, 40),
    c(6, RIDE, 30),
    c(8, RIDE, 46),
    c(12, RIDE, 40),
    c(14, RIDE, 30),
    c(4, PEDAL_HAT, 50),
    c(12, PEDAL_HAT, 50),
    o(0, KICK, 26, 85),
    o(4, KICK, 24, 85),
    o(8, KICK, 26, 85),
    o(12, KICK, 24, 85),
];
static SW_L0B: &[Hit] = &[
    c(0, RIDE, 46),
    c(4, RIDE, 42),
    c(6, RIDE, 28),
    c(8, RIDE, 44),
    c(12, RIDE, 42),
    c(4, PEDAL_HAT, 48),
    c(12, PEDAL_HAT, 48),
    o(0, KICK, 26, 85),
    o(8, KICK, 24, 70),
    g(11, SNARE, 24, 30),
];
static SW_L1A: &[Hit] = &[
    c(0, RIDE, 64),
    c(4, RIDE, 58),
    c(6, RIDE, 44),
    c(8, RIDE, 62),
    c(12, RIDE, 58),
    c(14, RIDE, 44),
    c(4, PEDAL_HAT, 60),
    c(12, PEDAL_HAT, 60),
    o(0, KICK, 34, 90),
    o(4, KICK, 30, 90),
    o(8, KICK, 34, 90),
    o(12, KICK, 30, 90),
    g(7, SIDE_STICK, 30, 30),
    g(15, SIDE_STICK, 28, 25),
];
static SW_L1B: &[Hit] = &[
    c(0, RIDE, 62),
    c(4, RIDE, 60),
    c(6, RIDE, 42),
    c(8, RIDE, 62),
    c(12, RIDE, 60),
    c(14, RIDE, 42),
    c(4, PEDAL_HAT, 58),
    c(12, PEDAL_HAT, 58),
    o(0, KICK, 36, 90),
    o(8, KICK, 32, 90),
    o(12, KICK, 28, 60),
    g(3, SIDE_STICK, 30, 30),
    g(11, SIDE_STICK, 30, 30),
];
static SW_L2A: &[Hit] = &[
    c(0, RIDE, 76),
    c(4, RIDE, 70),
    c(6, RIDE, 52),
    c(8, RIDE, 74),
    c(12, RIDE, 70),
    c(14, RIDE, 52),
    c(4, PEDAL_HAT, 66),
    c(12, PEDAL_HAT, 66),
    c(0, KICK, 52),
    c(8, KICK, 46),
    o(4, KICK, 30, 60),
    o(12, KICK, 30, 60),
    o(7, SNARE, 58, 45),
    o(13, SNARE, 54, 40),
    o(10, KICK, 50, 30),
];
static SW_L2B: &[Hit] = &[
    c(0, RIDE, 76),
    c(4, RIDE, 72),
    c(6, RIDE, 50),
    c(8, RIDE, 74),
    c(12, RIDE, 72),
    c(14, RIDE, 50),
    c(4, PEDAL_HAT, 64),
    c(12, PEDAL_HAT, 64),
    c(0, KICK, 50),
    c(8, KICK, 48),
    o(3, SNARE, 56, 40),
    o(10, SNARE, 58, 45),
    o(15, SNARE, 52, 35),
    o(6, KICK, 52, 30),
];
static SW_L3A: &[Hit] = &[
    c(0, RIDE, 92),
    c(4, RIDE, 84),
    c(6, RIDE, 66),
    c(8, RIDE, 90),
    c(12, RIDE, 84),
    c(14, RIDE, 66),
    c(4, RIDE_BELL, 78),
    c(12, RIDE_BELL, 80),
    c(4, PEDAL_HAT, 76),
    c(12, PEDAL_HAT, 76),
    c(0, KICK, 70),
    c(8, KICK, 62),
    o(14, KICK, 60, 45),
    o(7, SNARE, 78, 60),
    o(13, SNARE, 74, 55),
    o(3, SNARE, 64, 35),
    o(10, KICK, 64, 40),
    first(o(0, CRASH, 92, 70)),
];
static SW_L3B: &[Hit] = &[
    c(0, RIDE, 92),
    c(4, RIDE, 86),
    c(6, RIDE, 64),
    c(8, RIDE, 90),
    c(12, RIDE, 86),
    c(14, RIDE, 64),
    c(0, RIDE_BELL, 76),
    c(8, RIDE_BELL, 76),
    c(4, PEDAL_HAT, 74),
    c(12, PEDAL_HAT, 74),
    c(0, KICK, 68),
    c(8, KICK, 66),
    o(6, KICK, 62, 40),
    o(10, SNARE, 80, 60),
    o(15, SNARE, 76, 50),
    o(5, SNARE, 62, 35),
    o(14, KICK, 62, 40),
    first(o(0, CRASH, 92, 70)),
];
static SW_F0: &[Hit] = &[
    c(0, KICK, 60),
    c(0, RIDE, 70),
    c(4, RIDE, 64),
    c(6, RIDE, 50),
    c(4, PEDAL_HAT, 60),
    c(8, SNARE, 70),
    c(8, KICK, 60),
    c(10, SNARE, 74),
    c(12, SNARE, 82),
    c(13, SNARE, 80),
    c(14, SNARE, 92),
    c(15, SNARE, 100),
];
static SW_F1: &[Hit] = &[
    c(0, KICK, 60),
    c(0, RIDE, 70),
    c(4, RIDE, 64),
    c(6, RIDE, 50),
    c(4, PEDAL_HAT, 60),
    c(8, TOM_HI, 82),
    c(8, KICK, 62),
    c(10, TOM_HI, 84),
    c(12, TOM_MID, 90),
    c(14, TOM_LO, 100),
    o(15, SNARE, 80, 70),
];
static SW_F2: &[Hit] = &[
    c(0, KICK, 66),
    c(0, RIDE, 74),
    c(4, RIDE, 66),
    c(6, SNARE, 62),
    c(7, SNARE, 56),
    c(8, SNARE, 82),
    c(10, TOM_MID, 86),
    c(11, TOM_MID, 78),
    c(12, TOM_LO, 92),
    c(13, SNARE, 72),
    c(14, KICK, 100),
    c(15, SNARE, 100),
];
static SW_HALF: &[Hit] = &[
    c(8, SNARE, 74),
    c(8, KICK, 54),
    c(10, TOM_HI, 80),
    c(12, TOM_MID, 88),
    c(14, TOM_LO, 96),
    o(15, SNARE, 70, 60),
];
static SW_PICKUP: &[Hit] = &[
    c(12, SNARE, 42),
    c(14, SNARE, 58),
    c(15, SNARE, 74),
    c(12, KICK, 36),
];
static SW_END: &[Hit] = &[
    c(0, RIDE, 80),
    c(0, KICK, 66),
    c(4, RIDE, 70),
    c(6, SNARE, 70),
    c(8, SNARE, 92),
    c(8, KICK, 92),
    c(10, SNARE, 86),
    c(12, SNARE, 96),
    c(12, KICK, 96),
    c(14, KICK, 100),
];
pub static SWING: StyleData = StyleData {
    swing: 0.62,
    jitter_ms: 4.0,
    vel_jitter: 0.07,
    layers: [
        [SW_L0A, SW_L0B],
        [SW_L1A, SW_L1B],
        [SW_L2A, SW_L2B],
        [SW_L3A, SW_L3B],
    ],
    fills: [SW_F0, SW_F1, SW_F2],
    half_fill: SW_HALF,
    pickup: SW_PICKUP,
    ending: SW_END,
};

// ---- bossa nova ------------------------------------------------------------------------
// Clave 3-2: bar one (even) has the side stick on 1, the "and" of 2 and 4; bar two on 2 and 3.
// Variant B plays 2-3. The kick is the classic dotted-quarter ostinato: 1, "and" of 2, 3, "and" of 4.

static BS_L0A: &[Hit] = &[
    even(c(0, SIDE_STICK, 44)),
    even(c(6, SIDE_STICK, 40)),
    even(c(12, SIDE_STICK, 40)),
    odd(c(4, SIDE_STICK, 40)),
    odd(c(8, SIDE_STICK, 44)),
    c(0, KICK, 46),
    c(8, KICK, 40),
    c(4, PEDAL_HAT, 50),
    c(12, PEDAL_HAT, 50),
];
static BS_L0B: &[Hit] = &[
    odd(c(0, SIDE_STICK, 44)),
    odd(c(6, SIDE_STICK, 40)),
    odd(c(12, SIDE_STICK, 40)),
    even(c(4, SIDE_STICK, 40)),
    even(c(8, SIDE_STICK, 44)),
    c(0, KICK, 46),
    o(8, KICK, 38, 80),
    c(4, PEDAL_HAT, 50),
    c(12, PEDAL_HAT, 50),
];
static BS_L1A: &[Hit] = &[
    even(c(0, SIDE_STICK, 58)),
    even(c(6, SIDE_STICK, 54)),
    even(c(12, SIDE_STICK, 54)),
    odd(c(4, SIDE_STICK, 54)),
    odd(c(8, SIDE_STICK, 58)),
    c(0, KICK, 60),
    c(6, KICK, 50),
    c(8, KICK, 54),
    c(14, KICK, 48),
    c(0, HAT, 54),
    c(2, HAT, 40),
    c(4, HAT, 50),
    c(6, HAT, 40),
    c(8, HAT, 52),
    c(10, HAT, 40),
    c(12, HAT, 50),
    c(14, HAT, 40),
];
static BS_L1B: &[Hit] = &[
    odd(c(0, SIDE_STICK, 58)),
    odd(c(6, SIDE_STICK, 54)),
    odd(c(12, SIDE_STICK, 54)),
    even(c(4, SIDE_STICK, 54)),
    even(c(8, SIDE_STICK, 58)),
    c(0, KICK, 60),
    c(6, KICK, 50),
    c(8, KICK, 54),
    o(14, KICK, 48, 75),
    c(0, HAT, 52),
    c(2, HAT, 38),
    c(4, HAT, 52),
    c(6, HAT, 38),
    c(8, HAT, 50),
    c(10, HAT, 38),
    c(12, HAT, 52),
    c(14, HAT, 38),
    g(15, HAT, 28, 35),
];
static BS_L2A: &[Hit] = &[
    even(c(0, SIDE_STICK, 66)),
    even(c(6, SIDE_STICK, 62)),
    even(c(12, SIDE_STICK, 62)),
    odd(c(4, SIDE_STICK, 62)),
    odd(c(8, SIDE_STICK, 66)),
    c(0, KICK, 68),
    c(6, KICK, 58),
    c(8, KICK, 62),
    c(14, KICK, 56),
    c(0, RIDE, 68),
    c(2, RIDE, 50),
    c(4, RIDE, 64),
    c(6, RIDE, 50),
    c(8, RIDE, 66),
    c(10, RIDE, 50),
    c(12, RIDE, 64),
    c(14, RIDE, 50),
    c(4, PEDAL_HAT, 60),
    c(12, PEDAL_HAT, 60),
    g(11, SNARE, 30, 35),
];
static BS_L2B: &[Hit] = &[
    odd(c(0, SIDE_STICK, 66)),
    odd(c(6, SIDE_STICK, 62)),
    odd(c(12, SIDE_STICK, 62)),
    even(c(4, SIDE_STICK, 62)),
    even(c(8, SIDE_STICK, 66)),
    c(0, KICK, 68),
    c(6, KICK, 58),
    c(8, KICK, 62),
    c(14, KICK, 56),
    c(0, RIDE, 66),
    c(2, RIDE, 48),
    c(4, RIDE, 66),
    c(6, RIDE, 48),
    c(8, RIDE, 64),
    c(10, RIDE, 48),
    c(12, RIDE, 66),
    c(14, RIDE, 48),
    c(4, PEDAL_HAT, 58),
    c(12, PEDAL_HAT, 58),
    g(3, SNARE, 30, 35),
    g(13, SNARE, 30, 35),
];
static BS_L3A: &[Hit] = &[
    even(c(0, SIDE_STICK, 74)),
    even(c(6, SIDE_STICK, 70)),
    even(c(12, SIDE_STICK, 70)),
    odd(c(4, SIDE_STICK, 70)),
    odd(c(8, SIDE_STICK, 74)),
    c(0, KICK, 80),
    c(6, KICK, 68),
    c(8, KICK, 72),
    c(14, KICK, 66),
    c(0, RIDE, 84),
    c(2, RIDE, 60),
    c(4, RIDE, 78),
    c(6, RIDE, 60),
    c(8, RIDE, 82),
    c(10, RIDE, 60),
    c(12, RIDE, 78),
    c(14, RIDE, 60),
    c(4, RIDE_BELL, 72),
    c(12, RIDE_BELL, 72),
    c(4, PEDAL_HAT, 70),
    c(12, PEDAL_HAT, 70),
    o(7, SNARE, 70, 55),
    o(11, SNARE, 66, 45),
    o(15, SNARE, 70, 50),
    o(14, OPEN_HAT, 60, 30),
    first(o(0, CRASH, 90, 70)),
];
static BS_L3B: &[Hit] = &[
    odd(c(0, SIDE_STICK, 74)),
    odd(c(6, SIDE_STICK, 70)),
    odd(c(12, SIDE_STICK, 70)),
    even(c(4, SIDE_STICK, 70)),
    even(c(8, SIDE_STICK, 74)),
    c(0, KICK, 80),
    c(6, KICK, 68),
    c(8, KICK, 72),
    c(14, KICK, 66),
    c(0, RIDE, 82),
    c(2, RIDE, 60),
    c(4, RIDE, 80),
    c(6, RIDE, 60),
    c(8, RIDE, 80),
    c(10, RIDE, 60),
    c(12, RIDE, 80),
    c(14, RIDE, 60),
    c(0, RIDE_BELL, 70),
    c(8, RIDE_BELL, 70),
    c(4, PEDAL_HAT, 68),
    c(12, PEDAL_HAT, 68),
    o(3, SNARE, 68, 45),
    o(9, SNARE, 66, 45),
    o(13, SNARE, 72, 55),
    o(10, OPEN_HAT, 58, 30),
    first(o(0, CRASH, 90, 70)),
];
static BS_F0: &[Hit] = &[
    c(0, KICK, 62),
    c(0, SIDE_STICK, 60),
    c(6, SIDE_STICK, 56),
    c(6, KICK, 52),
    c(0, HAT, 50),
    c(2, HAT, 38),
    c(4, HAT, 48),
    c(8, SNARE, 62),
    c(10, SNARE, 66),
    c(12, SNARE, 74),
    c(13, SNARE, 72),
    c(14, SNARE, 84),
    c(15, SNARE, 92),
];
static BS_F1: &[Hit] = &[
    c(0, KICK, 62),
    c(0, SIDE_STICK, 60),
    c(6, SIDE_STICK, 56),
    c(6, KICK, 52),
    c(0, HAT, 50),
    c(4, HAT, 48),
    c(8, TOM_HI, 72),
    c(10, TOM_HI, 74),
    c(12, TOM_MID, 80),
    c(14, TOM_LO, 90),
    c(8, KICK, 58),
];
static BS_F2: &[Hit] = &[
    c(0, KICK, 66),
    c(0, SIDE_STICK, 62),
    c(6, SIDE_STICK, 58),
    c(6, KICK, 56),
    c(0, HAT, 50),
    c(2, HAT, 38),
    c(4, HAT, 48),
    c(8, KICK, 66),
    c(9, TOM_HI, 66),
    c(10, TOM_HI, 72),
    c(12, TOM_MID, 80),
    c(14, TOM_LO, 88),
    c(15, KICK, 90),
];
static BS_HALF: &[Hit] = &[
    c(8, KICK, 56),
    c(8, SNARE, 60),
    c(10, TOM_HI, 70),
    c(12, TOM_MID, 78),
    c(14, TOM_LO, 88),
];
static BS_PICKUP: &[Hit] = &[
    c(12, SIDE_STICK, 46),
    c(14, SIDE_STICK, 56),
    c(15, SNARE, 62),
    c(12, KICK, 38),
];
static BS_END: &[Hit] = &[
    c(0, KICK, 66),
    c(0, SIDE_STICK, 64),
    c(0, HAT, 54),
    c(4, HAT, 50),
    c(6, SIDE_STICK, 60),
    c(6, KICK, 56),
    c(8, SNARE, 80),
    c(8, KICK, 80),
    c(10, SNARE, 74),
    c(12, SNARE, 84),
    c(12, KICK, 84),
    c(14, KICK, 92),
];
pub static BOSSA: StyleData = StyleData {
    swing: 0.5,
    jitter_ms: 2.5,
    vel_jitter: 0.06,
    layers: [
        [BS_L0A, BS_L0B],
        [BS_L1A, BS_L1B],
        [BS_L2A, BS_L2B],
        [BS_L3A, BS_L3B],
    ],
    fills: [BS_F0, BS_F1, BS_F2],
    half_fill: BS_HALF,
    pickup: BS_PICKUP,
    ending: BS_END,
};

// ---- straight eighths ------------------------------------------------------------------

static ST_L0A: &[Hit] = &[
    c(0, HAT, 42),
    c(2, HAT, 30),
    c(4, HAT, 40),
    c(6, HAT, 30),
    c(8, HAT, 42),
    c(10, HAT, 30),
    c(12, HAT, 40),
    c(14, HAT, 30),
    c(0, KICK, 62),
    c(8, KICK, 52),
    c(4, SIDE_STICK, 52),
    c(12, SIDE_STICK, 52),
];
static ST_L0B: &[Hit] = &[
    c(0, HAT, 42),
    c(2, HAT, 30),
    c(4, HAT, 40),
    c(6, HAT, 30),
    c(8, HAT, 42),
    c(10, HAT, 30),
    c(12, HAT, 40),
    c(14, HAT, 30),
    c(0, KICK, 62),
    o(10, KICK, 46, 70),
    c(4, SIDE_STICK, 52),
    c(12, SIDE_STICK, 52),
];
static ST_L1A: &[Hit] = &[
    c(0, HAT, 58),
    c(2, HAT, 42),
    c(4, HAT, 54),
    c(6, HAT, 42),
    c(8, HAT, 56),
    c(10, HAT, 42),
    c(12, HAT, 54),
    c(14, HAT, 42),
    c(0, KICK, 76),
    c(8, KICK, 68),
    o(10, KICK, 58, 50),
    c(4, SNARE, 80),
    c(12, SNARE, 80),
];
static ST_L1B: &[Hit] = &[
    c(0, HAT, 58),
    c(2, HAT, 42),
    c(4, HAT, 54),
    c(6, HAT, 42),
    c(8, HAT, 56),
    c(10, HAT, 42),
    c(12, HAT, 54),
    c(14, HAT, 42),
    c(0, KICK, 76),
    o(6, KICK, 58, 55),
    c(8, KICK, 68),
    c(4, SNARE, 80),
    c(12, SNARE, 80),
];
static ST_L2A: &[Hit] = &[
    c(0, HAT, 70),
    c(2, HAT, 50),
    c(4, HAT, 64),
    c(6, HAT, 50),
    c(8, HAT, 68),
    c(10, HAT, 50),
    c(12, HAT, 64),
    c(14, HAT, 50),
    c(0, KICK, 88),
    c(8, KICK, 80),
    o(10, KICK, 70, 65),
    o(3, KICK, 60, 30),
    c(4, SNARE, 94),
    c(12, SNARE, 94),
    g(7, SNARE, 32, 40),
    g(15, SNARE, 30, 40),
    o(14, OPEN_HAT, 62, 35),
];
static ST_L2B: &[Hit] = &[
    c(0, HAT, 70),
    c(2, HAT, 50),
    c(4, HAT, 64),
    c(6, HAT, 50),
    c(8, HAT, 68),
    c(10, HAT, 50),
    c(12, HAT, 64),
    c(14, HAT, 50),
    c(0, KICK, 88),
    c(6, KICK, 66),
    c(8, KICK, 80),
    o(11, KICK, 62, 45),
    c(4, SNARE, 94),
    c(12, SNARE, 94),
    g(9, SNARE, 32, 40),
    g(13, SNARE, 30, 35),
    o(6, OPEN_HAT, 60, 30),
];
static ST_L3A: &[Hit] = &[
    c(0, HAT, 82),
    c(4, HAT, 78),
    c(8, HAT, 80),
    c(12, HAT, 78),
    c(2, OPEN_HAT, 70),
    c(6, OPEN_HAT, 68),
    c(10, OPEN_HAT, 70),
    c(14, OPEN_HAT, 68),
    c(0, KICK, 104),
    c(8, KICK, 96),
    o(3, KICK, 80, 40),
    o(10, KICK, 88, 70),
    o(14, KICK, 80, 40),
    c(4, SNARE, 110),
    c(12, SNARE, 110),
    g(7, SNARE, 40, 55),
    g(9, SNARE, 36, 45),
    g(15, SNARE, 40, 55),
    first(o(0, CRASH, 100, 75)),
];
static ST_L3B: &[Hit] = &[
    c(0, HAT, 82),
    c(4, HAT, 78),
    c(8, HAT, 80),
    c(12, HAT, 78),
    c(2, OPEN_HAT, 70),
    c(6, OPEN_HAT, 68),
    c(10, OPEN_HAT, 70),
    c(14, OPEN_HAT, 68),
    c(0, KICK, 104),
    o(6, KICK, 84, 55),
    c(8, KICK, 96),
    o(11, KICK, 84, 55),
    c(4, SNARE, 110),
    c(12, SNARE, 110),
    g(5, SNARE, 36, 45),
    g(13, SNARE, 38, 50),
    g(15, SNARE, 42, 55),
    first(o(0, CRASH, 100, 75)),
];
static ST_F0: &[Hit] = &[
    c(0, KICK, 84),
    c(0, HAT, 66),
    c(2, HAT, 48),
    c(4, SNARE, 88),
    c(4, HAT, 60),
    c(6, HAT, 48),
    c(8, SNARE, 78),
    c(10, SNARE, 82),
    c(12, SNARE, 90),
    c(13, SNARE, 88),
    c(14, SNARE, 100),
    c(15, SNARE, 108),
];
static ST_F1: &[Hit] = &[
    c(0, KICK, 84),
    c(0, HAT, 66),
    c(2, HAT, 48),
    c(4, SNARE, 88),
    c(4, HAT, 60),
    c(6, HAT, 48),
    c(8, TOM_HI, 90),
    c(9, TOM_HI, 82),
    c(10, TOM_MID, 94),
    c(11, TOM_MID, 86),
    c(12, TOM_LO, 100),
    c(14, TOM_LO, 104),
    c(8, KICK, 80),
    c(15, KICK, 96),
];
static ST_F2: &[Hit] = &[
    c(0, KICK, 90),
    c(0, HAT, 66),
    c(4, SNARE, 90),
    c(6, KICK, 70),
    c(7, SNARE, 60),
    c(8, SNARE, 88),
    c(9, SNARE, 70),
    c(10, TOM_HI, 92),
    c(11, TOM_HI, 82),
    c(12, TOM_MID, 98),
    c(13, TOM_MID, 88),
    c(14, TOM_LO, 104),
    c(15, KICK, 108),
];
static ST_HALF: &[Hit] = &[
    c(8, SNARE, 84),
    c(8, KICK, 72),
    c(10, SNARE, 86),
    c(12, TOM_MID, 92),
    c(13, TOM_MID, 84),
    c(14, TOM_LO, 100),
    c(15, KICK, 90),
];
static ST_PICKUP: &[Hit] = &[
    c(12, SNARE, 46),
    c(13, SNARE, 52),
    c(14, SNARE, 62),
    c(15, SNARE, 76),
    c(12, KICK, 44),
];
static ST_END: &[Hit] = &[
    c(0, KICK, 90),
    c(0, HAT, 70),
    c(4, SNARE, 92),
    c(4, HAT, 64),
    c(6, KICK, 80),
    c(8, SNARE, 100),
    c(8, KICK, 100),
    c(10, SNARE, 96),
    c(12, SNARE, 104),
    c(12, KICK, 104),
    c(14, KICK, 108),
];
pub static STRAIGHT: StyleData = StyleData {
    swing: 0.5,
    jitter_ms: 2.0,
    vel_jitter: 0.05,
    layers: [
        [ST_L0A, ST_L0B],
        [ST_L1A, ST_L1B],
        [ST_L2A, ST_L2B],
        [ST_L3A, ST_L3B],
    ],
    fills: [ST_F0, ST_F1, ST_F2],
    half_fill: ST_HALF,
    pickup: ST_PICKUP,
    ending: ST_END,
};

/// The final hit on the downbeat after an ending bar.
pub static FINAL_HIT: &[Hit] = &[c(0, KICK, 110), c(0, CRASH, 112), c(0, SNARE, 100)];
/// The arrival accent on a re-entry or after a solo: crash and kick on the downbeat.
pub static ARRIVAL: &[Hit] = &[c(0, CRASH, 96), c(0, KICK, 90)];

/// Map a step (0..16) to its position inside the beat, 0..1, with the swing applied: the first
/// eighth of the beat keeps its length `swing`, the second takes the rest.
pub fn beat_fraction(step: u8, swing: f32) -> f32 {
    let p = (step % 4) as f32 / 4.0;
    if p < 0.5 {
        p * 2.0 * swing
    } else {
        swing + (p - 0.5) * 2.0 * (1.0 - swing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(sd: &'static StyleData) -> Vec<&'static [Hit]> {
        let mut v: Vec<&[Hit]> = sd.layers.iter().flatten().copied().collect();
        v.extend(sd.fills);
        v.extend([sd.half_fill, sd.pickup, sd.ending]);
        v
    }

    #[test]
    fn patterns_are_well_formed() {
        for s in Style::ALL {
            for pat in all(s.data()) {
                assert!(!pat.is_empty());
                for h in pat {
                    assert!(h.step < 16 && h.key < 128 && h.vel > 0 && h.vel < 128);
                    assert!(h.p >= 1 && h.p <= 100);
                }
            }
            let sd = s.data();
            assert!(sd.half_fill.iter().all(|h| h.step >= 8));
            assert!(sd.pickup.iter().all(|h| h.step >= 12));
        }
    }

    #[test]
    fn layers_differ_in_orchestration() {
        // The set of drum keys used by each layer is not the same for all layers, and the
        // lowest layer has fewer distinct voices or hits than the highest.
        for s in Style::ALL {
            let keys = |pat: &[Hit]| {
                let mut k: Vec<u8> = pat.iter().map(|h| h.key).collect();
                k.sort_unstable();
                k.dedup();
                k
            };
            let sd = s.data();
            let sets: Vec<Vec<u8>> = (0..4).map(|l| keys(sd.layers[l][0])).collect();
            for l in 1..4 {
                assert_ne!(sets[l], sets[l - 1], "{s:?} layers {} and {l}", l - 1);
            }
            assert!(sd.layers[3][0].len() > sd.layers[0][0].len());
            assert_ne!(keys(sd.layers[3][0]), keys(sd.layers[0][0]));
        }
    }

    #[test]
    fn swing_curve() {
        assert_eq!(beat_fraction(0, 0.62), 0.0);
        assert!((beat_fraction(2, 0.62) - 0.62).abs() < 1e-6);
        assert!((beat_fraction(2, 0.5) - 0.5).abs() < 1e-6);
        assert!((beat_fraction(1, 0.5) - 0.25).abs() < 1e-6);
        assert!((beat_fraction(3, 0.5) - 0.75).abs() < 1e-6);
        for st in 0..4 {
            assert!(beat_fraction(st, 0.75) < 1.0);
        }
    }
}
