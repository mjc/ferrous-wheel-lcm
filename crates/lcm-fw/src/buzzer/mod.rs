//! Integer-only 10 ms-resolution ALCM + Surfdado melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use core::num::NonZeroU8;
use lcm_core::prefs::DutyAlertThreshold;

/// Fixed engine tick period in milliseconds.
pub const BUZZER_TICK_MS: u8 = 10;

const PRESET_ON_TICKS: u8 = 5;
const PRESET_PERIOD_TICKS: u8 = 20;

const DUTY_SOLID_PCT: u8 = 98;
const DUTY_MAX_SPAN: u8 = 28;
const DUTY_MIN_PERIOD_TICKS: u8 = 8;

/// Tone patterns use MSB-first 16-bit masks at 20 ms per bit (two 10 ms ticks).
///
/// Discriminants start at `1` so `Option<ToneId>::None` is all-zero.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneId {
    /// Short acknowledgement (`0xC000`).
    Ack = 1,
    /// Solid blunt rejection / limit stop (`0xFC00`, 120 ms).
    Nack = 2,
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
    /// Critical fault warning pattern, also used by the active fault loop (`0xAAAF`).
    Fault = 8,
    /// Critical shutdown warning melody (`0xF0F0`).
    Shutdown = 9,
}

impl ToneId {
    const fn pattern_lsb(self) -> u16 {
        const PATTERNS: [u16; 9] = [
            0xC000_u16.reverse_bits(), // Ack
            0xFC00_u16.reverse_bits(), // Nack
            0xF000_u16.reverse_bits(), // MuteOn
            0x8F00_u16.reverse_bits(), // MuteOff
            0xAA00_u16.reverse_bits(), // LockInhibited
            0x8000_u16.reverse_bits(), // MenuTick
            0xCC00_u16.reverse_bits(), // MenuConfirm
            0xAAAF_u16.reverse_bits(), // Fault
            0xF0F0_u16.reverse_bits(), // Shutdown
        ];
        PATTERNS[self.index()]
    }

    const fn index(self) -> usize {
        match self {
            Self::Ack => 0,
            Self::Nack => 1,
            Self::MuteOn => 2,
            Self::MuteOff => 3,
            Self::LockInhibited => 4,
            Self::MenuTick => 5,
            Self::MenuConfirm => 6,
            Self::Fault => 7,
            Self::Shutdown => 8,
        }
    }

    #[inline(always)]
    const fn total_ticks(self) -> u8 {
        match self {
            Self::MenuTick => 8,
            Self::MenuConfirm => 16,
            _ => 32,
        }
    }

    #[inline(always)]
    const fn is_critical(self) -> bool {
        match self {
            Self::Fault | Self::Shutdown => true,
            Self::Ack
            | Self::Nack
            | Self::MuteOn
            | Self::MuteOff
            | Self::LockInhibited
            | Self::MenuTick
            | Self::MenuConfirm => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Playback {
    #[default]
    Idle,
    Preset(NonZeroU8),
    Tone(ToneId),
    FaultLoop,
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

/// Stateful tone player, preset beeper, and smooth duty-warning cadence generator.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuzzerEngine {
    playback: Playback,
    tick: u8,
    duty_phase: u8,
}

const _: () = assert!(core::mem::size_of::<BuzzerEngine>() <= 4);

#[inline(always)]
const fn matches_fault_loop(playback: Playback) -> bool {
    match playback {
        Playback::FaultLoop => true,
        Playback::Idle | Playback::Preset(_) | Playback::Tone(_) => false,
    }
}

impl BuzzerEngine {
    /// Create a silent engine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            playback: Playback::Idle,
            tick: 0,
            duty_phase: 0,
        }
    }

    /// Queue `count` 50 ms preset beeps with 150 ms gaps (200 ms period).
    ///
    /// Interruptible by critical alerts and ignored while a critical tone is active.
    /// Passing `0` leaves current playback unchanged.
    #[inline(always)]
    pub fn trigger_preset_beeps(&mut self, count: u8) {
        let critical = match self.playback {
            Playback::Tone(id) => id.is_critical(),
            Playback::FaultLoop => true,
            Playback::Idle | Playback::Preset(_) => false,
        };
        let (Some(remaining), false) = (NonZeroU8::new(count), critical) else {
            return;
        };
        self.playback = Playback::Preset(remaining);
        self.tick = 0;
    }

    /// Advance one 10 ms tick and return whether the active buzzer pin is high.
    ///
    /// Lock alarm sounds continuously while held and overrides mute. Critical tones
    /// (`Fault`, `Shutdown`, and the looping fault alert) override mute and duty alerts. Setting
    /// `force_unmuted` overrides `muted` for all feedback. Flywheel mode suppresses
    /// the duty warning completely.
    #[inline(never)]
    pub fn step_10ms(&mut self, input: BuzzerInput) -> bool {
        if input.fault_active {
            if !matches_fault_loop(self.playback) {
                self.playback = Playback::FaultLoop;
                self.tick = 0;
            }
        } else if let Some(id) = input.trigger {
            self.playback = Playback::Tone(id);
            self.tick = 0;
        } else if matches_fault_loop(self.playback) {
            self.playback = Playback::Idle;
        }

        let (active_on, active_critical) = match self.playback {
            Playback::Idle => (false, false),
            Playback::Preset(remaining) => {
                let on = self.tick < PRESET_ON_TICKS;
                self.tick += 1;
                if self.tick >= PRESET_PERIOD_TICKS {
                    self.tick = 0;
                    self.playback = match NonZeroU8::new(remaining.get() - 1) {
                        Some(next) => Playback::Preset(next),
                        None => Playback::Idle,
                    };
                }
                (on, false)
            }
            Playback::Tone(_) | Playback::FaultLoop => {
                let (id, looping) = match self.playback {
                    Playback::Tone(id) => (id, false),
                    Playback::FaultLoop | Playback::Idle | Playback::Preset(_) => {
                        (ToneId::Fault, true)
                    }
                };
                let bit_on = (id.pattern_lsb() >> ((self.tick >> 1) & 15)) & 1 != 0;
                let critical = id.is_critical();
                let next = self.tick + 1;
                if next >= id.total_ticks() {
                    self.tick = 0;
                    if !looping {
                        self.playback = Playback::Idle;
                    }
                } else {
                    self.tick = next;
                }
                (bit_on, critical)
            }
        };

        let duty_on = if !input.flywheel_active && input.duty >= input.duty_alert_pct.get() {
            if input.duty >= DUTY_SOLID_PCT {
                self.duty_phase = 0;
                true
            } else {
                let span = (DUTY_SOLID_PCT - input.duty).min(DUTY_MAX_SPAN);
                let period_ticks = DUTY_MIN_PERIOD_TICKS + span;
                let on_ticks = period_ticks >> 2;
                let phase = if self.duty_phase >= period_ticks {
                    0
                } else {
                    self.duty_phase
                };
                let next_phase = phase + 1;
                self.duty_phase = if next_phase >= period_ticks {
                    0
                } else {
                    next_phase
                };
                phase < on_ticks
            }
        } else {
            self.duty_phase = 0;
            false
        };

        input.lock_alarm_active
            | (active_critical & active_on)
            | (!active_critical & duty_on)
            | (active_on & (input.force_unmuted | !input.muted))
    }
}
