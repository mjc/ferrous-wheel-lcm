//! Integer-only melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::prefs::DutyAlertThreshold;

/// Tone patterns use MSB-first 16-tick bitmasks; a one bit drives the pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneId {
    /// Short acknowledgement.
    Ack,
    /// Mute enabled confirmation.
    MuteOn,
    /// Mute disabled confirmation.
    MuteOff,
    /// Lock action inhibited.
    LockInhibited,
    /// Menu navigation tick.
    MenuTick,
    /// Menu selection confirmation.
    MenuConfirm,
    /// Factory reset warning melody.
    FactoryReset,
    /// Repeating fault warning.
    Fault,
    /// Shutdown warning melody.
    Shutdown,
}

const CRITICAL_FLAG: u8 = 0x80;

const fn pack_pattern(bits: u16, ticks: u8, critical: bool) -> (u16, u8) {
    (bits, ticks | if critical { CRITICAL_FLAG } else { 0 })
}

const PATTERNS: [(u16, u8); 9] = [
    pack_pattern(0b1000_0000_0000_0000, 5, false), // Ack
    pack_pattern(0b1111_0000_0000_0000, 8, false), // MuteOn
    pack_pattern(0b1000_1111_0000_0000, 8, false), // MuteOff
    pack_pattern(0b1010_1010_0000_0000, 8, false), // LockInhibited
    pack_pattern(0b1000_0000_0000_0000, 3, false), // MenuTick
    pack_pattern(0b1100_1111_0000_0000, 8, false), // MenuConfirm
    pack_pattern(0b1111_0011_1100_1111, 16, true), // FactoryReset
    pack_pattern(0b1111_0000_1111_0000, 16, true), // Fault
    pack_pattern(0b1111_1100_1111_1100, 16, true), // Shutdown
];

const DUTY_TIERS: [(u8, u8); 5] = [
    (98, 0b1111_1111),
    (96, 0b1111_1110),
    (93, 0b1110_1110),
    (90, 0b1010_1100),
    (87, 0b1010_0000),
];

const fn pattern(id: ToneId) -> (u16, u8, bool) {
    let idx = match id {
        ToneId::Ack => 0,
        ToneId::MuteOn => 1,
        ToneId::MuteOff => 2,
        ToneId::LockInhibited => 3,
        ToneId::MenuTick => 4,
        ToneId::MenuConfirm => 5,
        ToneId::FactoryReset => 6,
        ToneId::Fault => 7,
        ToneId::Shutdown => 8,
    };
    let (bits, meta) = PATTERNS[idx];
    (bits, meta & !CRITICAL_FLAG, meta & CRITICAL_FLAG != 0)
}

#[derive(Clone, Copy, Debug, Default)]
enum PlaybackState {
    #[default]
    Idle,
    Tone {
        id: ToneId,
        tick: u8,
    },
}

/// Stateful tone player and duty-warning cadence generator.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuzzerEngine {
    playback: PlaybackState,
    duty_phase: u8,
}

impl BuzzerEngine {
    /// Create a silent engine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            playback: PlaybackState::Idle,
            duty_phase: 0,
        }
    }

    /// Advance one ~76 ms tick and return whether the active buzzer pin is high.
    /// Fault, shutdown, and factory-reset signals override mute. All other melodies
    /// are muted when requested. Duty warning cadence uses thresholds only.
    #[inline(never)]
    pub fn step(
        &mut self,
        duty: u8,
        duty_alert_pct: DutyAlertThreshold,
        fault_active: bool,
        muted: bool,
        trigger: Option<ToneId>,
    ) -> bool {
        if fault_active {
            match self.playback {
                PlaybackState::Tone {
                    id: ToneId::Fault, ..
                } => {}
                PlaybackState::Idle | PlaybackState::Tone { .. } => {
                    self.playback = PlaybackState::Tone {
                        id: ToneId::Fault,
                        tick: 0,
                    };
                }
            }
        } else {
            if let PlaybackState::Tone {
                id: ToneId::Fault, ..
            } = self.playback
            {
                self.playback = PlaybackState::Idle;
            }
            if let Some(id) = trigger {
                self.playback = PlaybackState::Tone { id, tick: 0 };
            }
        }

        // Critical active tones (Fault, Shutdown, FactoryReset) always take priority over
        // muteable duty alerts so a muted high duty never silences a critical warning.
        let (active_on, active_critical) = match self.playback {
            PlaybackState::Idle => (false, false),
            PlaybackState::Tone { id, tick } => {
                let (bits, ticks, critical) = pattern(id);
                let on = (critical || !muted) && (bits & (1_u16 << (15 - tick)) != 0);
                let next = tick.saturating_add(1);
                self.playback = if next >= ticks {
                    PlaybackState::Idle
                } else {
                    PlaybackState::Tone { id, tick: next }
                };
                (on, critical)
            }
        };
        if active_critical {
            return active_on;
        }

        if duty >= duty_alert_pct.get() {
            let mut pattern = 0b1000_0000_u8;
            for (threshold, bits) in DUTY_TIERS {
                if duty >= threshold {
                    pattern = bits;
                    break;
                }
            }
            let bit = 1_u8 << (7 - (self.duty_phase & 0x07));
            self.duty_phase = self.duty_phase.wrapping_add(1) & 0x07;
            if !muted && (pattern & bit != 0) {
                return true;
            }
        }
        active_on
    }
}
