//! Integer-only 10 ms-resolution ALCM + Surfdado melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::prefs::DutyAlertThreshold;

/// Fixed engine tick period in milliseconds.
pub const BUZZER_TICK_MS: u8 = 10;

const BIT_TICKS: u8 = 2;
const CRITICAL_FLAG: u8 = 0x80;

const PRESET_ON_TICKS: u8 = 5;
const PRESET_PERIOD_TICKS: u8 = 20;

const DUTY_SOLID_PCT: u8 = 98;
const DUTY_MAX_SPAN: u8 = 28;
const DUTY_MIN_PERIOD_TICKS: u8 = 8;
const DUTY_MIN_ON_TICKS: u8 = 2;

/// Tone patterns use MSB-first 16-bit masks at 20 ms per bit (two 10 ms ticks).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneId {
    /// Short acknowledgement (`0xC000`).
    Ack = 0,
    /// Double-blip rejection / unrecognized click (`0xCC00`).
    Nack = 1,
    /// Startup chirp (`0xF300`).
    Boot = 2,
    /// Mute enabled confirmation (`0xF000`).
    MuteOn = 3,
    /// Mute disabled confirmation (`0x8F00`).
    MuteOff = 4,
    /// Lock action inhibited (`0xAA00`).
    LockInhibited = 5,
    /// Menu navigation tick (`0x8000`, 4 bits).
    MenuTick = 6,
    /// Menu selection confirmation (`0xCC00`, 8 bits).
    MenuConfirm = 7,
    /// Critical factory reset warning melody (`0xF3CF`).
    FactoryReset = 8,
    /// Critical repeating fault warning (`0xAAAF`).
    Fault = 9,
    /// Critical shutdown warning melody (`0xF0F0`).
    Shutdown = 10,
}

const PATTERN_BITS: [u16; 11] = [
    0xC000, // Ack
    0xCC00, // Nack
    0xF300, // Boot
    0xF000, // MuteOn
    0x8F00, // MuteOff
    0xAA00, // LockInhibited
    0x8000, // MenuTick
    0xCC00, // MenuConfirm
    0xF3CF, // FactoryReset
    0xAAAF, // Fault
    0xF0F0, // Shutdown
];

const PATTERN_META: [u8; 11] = [
    16,                 // Ack
    16,                 // Nack
    16,                 // Boot
    16,                 // MuteOn
    16,                 // MuteOff
    16,                 // LockInhibited
    4,                  // MenuTick
    8,                  // MenuConfirm
    16 | CRITICAL_FLAG, // FactoryReset
    16 | CRITICAL_FLAG, // Fault
    16 | CRITICAL_FLAG, // Shutdown
];

const fn tone_index(id: ToneId) -> usize {
    match id {
        ToneId::Ack => 0,
        ToneId::Nack => 1,
        ToneId::Boot => 2,
        ToneId::MuteOn => 3,
        ToneId::MuteOff => 4,
        ToneId::LockInhibited => 5,
        ToneId::MenuTick => 6,
        ToneId::MenuConfirm => 7,
        ToneId::FactoryReset => 8,
        ToneId::Fault => 9,
        ToneId::Shutdown => 10,
    }
}

fn pattern(id: ToneId) -> (u16, u8, bool) {
    let idx = tone_index(id);
    let bits = match PATTERN_BITS.get(idx) {
        Some(&b) => b,
        None => 0,
    };
    let meta = match PATTERN_META.get(idx) {
        Some(&m) => m,
        None => 0,
    };
    (bits, meta & !CRITICAL_FLAG, meta & CRITICAL_FLAG != 0)
}

/// Inputs sampled on each 10 ms call to [`BuzzerEngine::step_10ms`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuzzerInput {
    /// Current motor duty cycle percentage (`0..=100`).
    pub duty: u8,
    /// Configured high-duty alert threshold (`70..=95`).
    pub duty_alert_pct: DutyAlertThreshold,
    /// Suppresses the duty buzzer completely while flywheel mode is active.
    pub flywheel_active: bool,
    /// Repeats the critical fault pattern while asserted.
    pub fault_active: bool,
    /// Sounds continuously while button or footpad is held in locked mode (overrides mute).
    pub lock_alarm_active: bool,
    /// Forces buzzer output ON even when `muted` is set (e.g. config mode).
    pub force_unmuted: bool,
    /// User mute preference.
    pub muted: bool,
    /// Optional one-shot tone to trigger on this tick.
    pub trigger: Option<ToneId>,
}

impl Default for BuzzerInput {
    fn default() -> Self {
        Self {
            duty: 0,
            duty_alert_pct: DutyAlertThreshold::DEFAULT,
            flywheel_active: false,
            fault_active: false,
            lock_alarm_active: false,
            force_unmuted: false,
            muted: false,
            trigger: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum PlaybackState {
    #[default]
    Idle,
    Tone {
        id: ToneId,
        tick: u8,
    },
    FaultRepeat {
        tick: u8,
    },
    PresetBeeps {
        remaining: u8,
        tick: u8,
    },
}

/// Stateful tone player, preset beeper, and smooth duty-warning cadence generator.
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

    /// Queue `count` 50 ms preset beeps with 150 ms gaps (200 ms period).
    ///
    /// Interruptible by critical alerts and ignored while a critical tone is active.
    /// Passing `0` leaves current playback unchanged.
    pub fn trigger_preset_beeps(&mut self, count: u8) {
        if count == 0 {
            return;
        }
        if let PlaybackState::FaultRepeat { .. } = self.playback {
            return;
        }
        if let PlaybackState::Tone { id, .. } = self.playback {
            let (_, _, critical) = pattern(id);
            if critical {
                return;
            }
        }
        self.playback = PlaybackState::PresetBeeps {
            remaining: count,
            tick: 0,
        };
    }

    /// Advance one 10 ms tick and return whether the active buzzer pin is high.
    ///
    /// Lock alarm sounds continuously while held and overrides mute. Critical tones
    /// (`Fault`, `Shutdown`, `FactoryReset`) override mute and duty alerts. Setting
    /// `force_unmuted` overrides `muted` for all feedback. Flywheel mode suppresses
    /// the duty warning completely.
    #[inline(never)]
    pub fn step_10ms(&mut self, input: BuzzerInput) -> bool {
        let effective_muted = input.muted && !input.force_unmuted;

        if input.fault_active {
            match self.playback {
                PlaybackState::FaultRepeat { .. } => {}
                PlaybackState::Idle
                | PlaybackState::Tone { .. }
                | PlaybackState::PresetBeeps { .. } => {
                    self.playback = PlaybackState::FaultRepeat { tick: 0 };
                }
            }
        } else {
            if let PlaybackState::FaultRepeat { .. } = self.playback {
                self.playback = PlaybackState::Idle;
            }
            if let Some(id) = input.trigger {
                self.playback = PlaybackState::Tone { id, tick: 0 };
            }
        }

        let (active_on, active_critical) = match self.playback {
            PlaybackState::Idle => (false, false),
            PlaybackState::FaultRepeat { tick } => {
                let (bits, len_bits, _) = pattern(ToneId::Fault);
                let total_ticks = len_bits.saturating_mul(BIT_TICKS);
                let bit_idx = tick >> 1;
                let shift = 15_u8.saturating_sub(bit_idx);
                let on = bits & (1_u16 << shift) != 0;
                let next = tick.saturating_add(1);
                self.playback = PlaybackState::FaultRepeat {
                    tick: if next >= total_ticks { 0 } else { next },
                };
                (on, true)
            }
            PlaybackState::Tone { id, tick } => {
                let (bits, len_bits, critical) = pattern(id);
                let total_ticks = len_bits.saturating_mul(BIT_TICKS);
                let bit_idx = tick >> 1;
                let shift = 15_u8.saturating_sub(bit_idx);
                let bit_on = bits & (1_u16 << shift) != 0;
                let on = (critical || !effective_muted) && bit_on;
                let next = tick.saturating_add(1);
                self.playback = if next >= total_ticks {
                    PlaybackState::Idle
                } else {
                    PlaybackState::Tone { id, tick: next }
                };
                (on, critical)
            }
            PlaybackState::PresetBeeps { remaining, tick } => {
                let on = !effective_muted && tick < PRESET_ON_TICKS;
                let next_tick = tick.saturating_add(1);
                self.playback = if next_tick >= PRESET_PERIOD_TICKS {
                    let next_remaining = remaining.saturating_sub(1);
                    if next_remaining == 0 {
                        PlaybackState::Idle
                    } else {
                        PlaybackState::PresetBeeps {
                            remaining: next_remaining,
                            tick: 0,
                        }
                    }
                } else {
                    PlaybackState::PresetBeeps {
                        remaining,
                        tick: next_tick,
                    }
                };
                (on, false)
            }
        };

        let duty_on = if !input.flywheel_active && input.duty >= input.duty_alert_pct.get() {
            if input.duty >= DUTY_SOLID_PCT {
                self.duty_phase = 0;
                !effective_muted
            } else {
                let span = DUTY_SOLID_PCT.saturating_sub(input.duty).min(DUTY_MAX_SPAN);
                let period_ticks = DUTY_MIN_PERIOD_TICKS.saturating_add(span);
                let on_ticks = (period_ticks >> 2).max(DUTY_MIN_ON_TICKS);
                let phase = if self.duty_phase >= period_ticks {
                    0
                } else {
                    self.duty_phase
                };
                let next_phase = phase.saturating_add(1);
                self.duty_phase = if next_phase >= period_ticks {
                    0
                } else {
                    next_phase
                };
                !effective_muted && phase < on_ticks
            }
        } else {
            self.duty_phase = 0;
            false
        };

        if input.lock_alarm_active {
            return true;
        }
        if active_critical {
            return active_on;
        }
        active_on || duty_on
    }

    /// Legacy wrapper forwarding to [`Self::step_10ms`] until callers migrate.
    #[inline(never)]
    pub fn step(
        &mut self,
        duty: u8,
        duty_alert_pct: DutyAlertThreshold,
        fault_active: bool,
        muted: bool,
        trigger: Option<ToneId>,
    ) -> bool {
        self.step_10ms(BuzzerInput {
            duty,
            duty_alert_pct,
            flywheel_active: false,
            fault_active,
            lock_alarm_active: false,
            force_unmuted: false,
            muted,
            trigger,
        })
    }
}
