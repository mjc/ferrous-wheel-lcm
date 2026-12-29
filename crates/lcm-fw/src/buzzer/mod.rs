//! Integer-only melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::prefs::DutyAlertThreshold;

/// Tone patterns use MSB-first 16-tick bitmasks; a one bit drives the pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneId {
    /// Power-up acknowledgement.
    Startup,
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
    /// Duty-dependent alert.
    DutyWarn,
}

#[derive(Clone, Copy, Debug)]
struct Pattern {
    bits: u16,
    ticks: u8,
    critical: bool,
}

const fn pattern(id: ToneId) -> Pattern {
    match id {
        ToneId::Startup => Pattern {
            bits: 0b1110_1000_1110_0000,
            ticks: 16,
            critical: false,
        },
        ToneId::Ack => Pattern {
            bits: 0b1000_0000_0000_0000,
            ticks: 5,
            critical: false,
        },
        ToneId::MuteOn => Pattern {
            bits: 0b1111_0000_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::MuteOff => Pattern {
            bits: 0b1000_1111_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::LockInhibited => Pattern {
            bits: 0b1010_1010_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::MenuTick => Pattern {
            bits: 0b1000_0000_0000_0000,
            ticks: 3,
            critical: false,
        },
        ToneId::MenuConfirm => Pattern {
            bits: 0b1100_1111_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::FactoryReset => Pattern {
            bits: 0b1111_0011_1100_1111,
            ticks: 16,
            critical: true,
        },
        ToneId::Fault => Pattern {
            bits: 0b1111_0000_1111_0000,
            ticks: 16,
            critical: true,
        },
        ToneId::Shutdown => Pattern {
            bits: 0b1111_1100_1111_1100,
            ticks: 16,
            critical: true,
        },
        ToneId::DutyWarn => Pattern {
            bits: 0b1000_0000_0000_0000,
            ticks: 16,
            critical: false,
        },
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum PlaybackState {
    #[default]
    Idle,
    Fault {
        tick: u8,
    },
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
                PlaybackState::Fault { .. } => {}
                PlaybackState::Idle | PlaybackState::Tone { .. } => {
                    self.playback = PlaybackState::Fault { tick: 0 };
                }
            }
        } else {
            if let PlaybackState::Fault { .. } = self.playback {
                self.playback = PlaybackState::Idle;
            }
            if let Some(id) = trigger {
                self.playback = match id {
                    ToneId::Fault => PlaybackState::Fault { tick: 0 },
                    other => PlaybackState::Tone { id: other, tick: 0 },
                };
            }
        }

        // Critical active tones (Fault, Shutdown, FactoryReset) always take priority over
        // muteable duty alerts so a muted high duty never silences a critical warning.
        let (active_on, active_critical) = match self.playback {
            PlaybackState::Idle => (false, false),
            PlaybackState::Fault { tick } => {
                let p = pattern(ToneId::Fault);
                let on = p.bits & (1_u16 << (15 - tick)) != 0;
                let next = tick.saturating_add(1);
                self.playback = if next >= p.ticks {
                    PlaybackState::Idle
                } else {
                    PlaybackState::Fault { tick: next }
                };
                (on, true)
            }
            PlaybackState::Tone { id, tick } => {
                let p = pattern(id);
                let on = (p.critical || !muted) && (p.bits & (1_u16 << (15 - tick)) != 0);
                let next = tick.saturating_add(1);
                self.playback = if next >= p.ticks {
                    PlaybackState::Idle
                } else {
                    PlaybackState::Tone { id, tick: next }
                };
                (on, p.critical)
            }
        };
        if active_critical {
            return active_on;
        }

        if duty >= duty_alert_pct.get() {
            let pattern: u8 = if duty >= 98 {
                0b1111_1111
            } else if duty >= 96 {
                0b1111_1110
            } else if duty >= 93 {
                0b1110_1110
            } else if duty >= 90 {
                0b1010_1100
            } else if duty >= 87 {
                0b1010_0000
            } else {
                0b1000_0000
            };
            let bit = 1_u8 << (7 - (self.duty_phase & 0x07));
            self.duty_phase = self.duty_phase.wrapping_add(1) & 0x07;
            if !muted && (pattern & bit != 0) {
                return true;
            }
        }
        active_on
    }

    /// Cancel the current melody immediately.
    pub fn stop(&mut self) {
        self.playback = PlaybackState::Idle;
    }
}
