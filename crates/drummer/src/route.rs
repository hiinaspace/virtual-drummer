//! Input classification: channel 10 is cues, everything else splits at a key.

/// Zero-based MIDI channel of General MIDI drums (channel 10).
pub const DRUM_CHANNEL: u8 = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Cue,
    Bass,
    Piano,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Cue => "cue",
            Role::Bass => "bass",
            Role::Piano => "piano",
        }
    }
}

/// `channel` is zero-based. Notes below `split_key` are bass, the rest piano.
pub fn classify(channel: u8, key: u8, split_key: u8) -> Role {
    if channel == DRUM_CHANNEL {
        Role::Cue
    } else if key < split_key {
        Role::Bass
    } else {
        Role::Piano
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_channel_then_split() {
        assert_eq!(classify(9, 100, 60), Role::Cue);
        assert_eq!(classify(9, 0, 60), Role::Cue);
        assert_eq!(classify(0, 59, 60), Role::Bass);
        assert_eq!(classify(0, 60, 60), Role::Piano);
        assert_eq!(classify(2, 30, 60), Role::Bass);
    }
}
