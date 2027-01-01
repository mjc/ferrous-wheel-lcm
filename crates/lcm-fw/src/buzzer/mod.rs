//! Integer-only 10 ms-resolution ALCM + Surfdado melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::prefs::DutyAlertThreshold;

/// Fixed engine tick period in milliseconds.
pub const BUZZER_TICK_MS: u8 = 10;

const PRESET_ON_TICKS: u8 = 5;
const PRESET_PERIOD_TICKS: u8 = 20;

const DUTY_SOLID_PCT: u8 = 98;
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
    fn is_on(self, tick: u8) -> bool {
        (self.pattern() >> (tick / 2)) & 1 != 0
    }

    const fn pattern(self) -> u16 {
        let pattern: u16 = match self {
            Self::Ack => 0xC000,
            Self::Nack => 0xFC00,
            Self::MuteOn => 0xF000,
            Self::MuteOff => 0x8F00,
            Self::LockInhibited => 0xAA00,
            Self::MenuTick => 0x8000,
            Self::MenuConfirm => 0xCC00,
            Self::Fault => 0xAAAF,
            Self::Shutdown => 0xF0F0,
        };
        pattern.reverse_bits()
    }

    const fn duration_ticks(self) -> u8 {
        match self {
            Self::MenuTick => 8,
            Self::MenuConfirm => 16,
            _ => 32,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PlaybackMode {
    #[default]
    Idle,
    Preset {
        remaining: u8,
    },
    Tone(ToneId),
    Critical(ToneId),
    FaultLoop,
}

impl From<ToneId> for PlaybackMode {
    fn from(id: ToneId) -> Self {
        match id {
            ToneId::Fault | ToneId::Shutdown => Self::Critical(id),
            _ => Self::Tone(id),
        }
    }
}

impl PlaybackMode {
    fn is_critical(self) -> bool {
        matches!(self, Self::Critical(_) | Self::FaultLoop)
    }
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
    mode: PlaybackMode,
    tick: u8,
    duty_phase: u8,
}

const _: () = assert!(core::mem::size_of::<BuzzerEngine>() <= 4);

impl BuzzerEngine {
    /// Create a silent engine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mode: PlaybackMode::Idle,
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
        if count == 0 || self.mode.is_critical() {
            return;
        }
        self.mode = PlaybackMode::Preset { remaining: count };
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
            if self.mode != PlaybackMode::FaultLoop {
                self.mode = PlaybackMode::FaultLoop;
                self.tick = 0;
            }
        } else {
            if self.mode == PlaybackMode::FaultLoop {
                self.mode = PlaybackMode::Idle;
            }
            if let Some(id) = input.trigger {
                self.mode = id.into();
                self.tick = 0;
            }
        }

        // Keep critical priority through the last tick, including silent gaps.
        let active_critical = self.mode.is_critical();
        let tick = self.tick;
        self.tick = tick.wrapping_add(1);
        let active_on = match self.mode {
            PlaybackMode::Idle => false,
            PlaybackMode::Preset { remaining } => {
                if self.tick == PRESET_PERIOD_TICKS {
                    self.tick = 0;
                    self.mode = if remaining == 1 {
                        PlaybackMode::Idle
                    } else {
                        PlaybackMode::Preset {
                            remaining: remaining - 1,
                        }
                    };
                }
                tick < PRESET_ON_TICKS
            }
            PlaybackMode::Tone(id) | PlaybackMode::Critical(id) => {
                if self.tick == id.duration_ticks() {
                    self.mode = PlaybackMode::Idle;
                }
                id.is_on(tick)
            }
            PlaybackMode::FaultLoop => {
                self.tick %= ToneId::Fault.duration_ticks();
                ToneId::Fault.is_on(tick)
            }
        };

        // DutyAlertThreshold is at least 70%, so the longest span below 98% is 28.
        let warning = !input.flywheel_active && input.duty >= input.duty_alert_pct.get();
        let duty_on = if warning && input.duty < DUTY_SOLID_PCT {
            let period = DUTY_MIN_PERIOD_TICKS + (DUTY_SOLID_PCT - input.duty);
            let phase = if self.duty_phase >= period {
                0
            } else {
                self.duty_phase
            };
            self.duty_phase = if phase + 1 >= period { 0 } else { phase + 1 };
            phase < period / 4
        } else {
            self.duty_phase = 0;
            warning
        };

        let audible = active_critical | input.force_unmuted | !input.muted;
        input.lock_alarm_active | (duty_on & !active_critical) | (active_on & audible)
    }
}
