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
const _: () = assert!(DUTY_SOLID_PCT - lcm_protocol::settings::DUTY_ALARM_MIN <= 28);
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
    #[inline(always)]
    const fn index(self) -> u8 {
        #[expect(
            clippy::as_conversions,
            reason = "repr(u8) ToneId has contiguous discriminants 1..=9 (checked below)"
        )]
        let raw = self as u8;
        raw - 1
    }
}

const _: () = {
    assert!(ToneId::Ack.index() == 0);
    assert!(ToneId::Nack.index() == 1);
    assert!(ToneId::MuteOn.index() == 2);
    assert!(ToneId::MuteOff.index() == 3);
    assert!(ToneId::LockInhibited.index() == 4);
    assert!(ToneId::MenuTick.index() == 5);
    assert!(ToneId::MenuConfirm.index() == 6);
    assert!(ToneId::Fault.index() == 7);
    assert!(ToneId::Shutdown.index() == 8);
};

/// Compact 1-byte playback mode ordered so critical modes (`Fault`, `Shutdown`,
/// `FaultLoop`) sit contiguously at the top.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PlaybackMode(u8);

impl PlaybackMode {
    const FIRST_TONE: u8 = 2;
    const FIRST_CRITICAL: u8 = Self::FIRST_TONE + 7; // ToneId::Fault

    const IDLE: Self = Self(0);
    const PRESET: Self = Self(1);
    const FAULT_LOOP: Self = Self(11);

    #[inline(always)]
    const fn from_tone(id: ToneId) -> Self {
        Self(Self::FIRST_TONE + id.index())
    }

    #[inline(always)]
    const fn is_critical(self) -> bool {
        self.0 >= Self::FIRST_CRITICAL
    }

    #[inline(always)]
    const fn tone_index(self) -> u8 {
        if self.0 == Self::FAULT_LOOP.0 {
            ToneId::Fault.index()
        } else {
            self.0 - Self::FIRST_TONE
        }
    }

    #[inline(always)]
    fn pattern_lsb(idx: u8) -> u16 {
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
        match PATTERNS.get(usize::from(idx)) {
            Some(&bits) => bits,
            None => 0,
        }
    }

    #[inline(always)]
    const fn total_ticks(idx: u8) -> u8 {
        if idx == 5 || idx == 6 {
            (idx - 4) << 3
        } else {
            32
        }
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
    remaining: u8,
    duty_phase: u8,
}

const _: () = assert!(core::mem::size_of::<BuzzerEngine>() <= 4);

// Only duty at or above the configured threshold reaches the cadence
// generator. Below the solid tone, the period fits in 9..=36 ticks.
pub(crate) struct DutyWarning(NonZeroU8);

impl DutyWarning {
    pub(crate) fn new(duty: u8, threshold: DutyAlertThreshold) -> Option<Self> {
        if duty < threshold.get() {
            return None;
        }
        NonZeroU8::new(duty).map(Self)
    }
}

// Resolve mute and duty policy before passing one tick to the tone player.
pub(crate) struct Playback {
    pub(crate) duty: Option<DutyWarning>,
    pub(crate) fault_active: bool,
    pub(crate) lock_alarm_active: bool,
    pub(crate) audible: bool,
    pub(crate) trigger: Option<ToneId>,
}

impl BuzzerEngine {
    /// Create a silent engine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mode: PlaybackMode::IDLE,
            tick: 0,
            remaining: 0,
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
        self.mode = PlaybackMode::PRESET;
        self.tick = 0;
        self.remaining = count;
    }

    /// Advance one 10 ms tick and return whether the active buzzer pin is high.
    ///
    /// Lock alarm sounds continuously while held and overrides mute. Critical tones
    /// (`Fault`, `Shutdown`, and the looping fault alert) override mute and duty alerts. Setting
    /// `force_unmuted` overrides `muted` for all feedback. Flywheel mode suppresses
    /// the duty warning completely.
    pub fn step_10ms(&mut self, input: BuzzerInput) -> bool {
        self.play(Playback {
            duty: if input.flywheel_active {
                None
            } else {
                DutyWarning::new(input.duty, input.duty_alert_pct)
            },
            fault_active: input.fault_active,
            lock_alarm_active: input.lock_alarm_active,
            audible: input.force_unmuted || !input.muted,
            trigger: input.trigger,
        })
    }

    #[inline(never)]
    pub(crate) fn play(&mut self, input: Playback) -> bool {
        if input.fault_active {
            if self.mode != PlaybackMode::FAULT_LOOP {
                self.mode = PlaybackMode::FAULT_LOOP;
                self.tick = 0;
            }
        } else if let Some(id) = input.trigger {
            self.mode = PlaybackMode::from_tone(id);
            self.tick = 0;
            self.remaining = 1;
        } else if self.mode == PlaybackMode::FAULT_LOOP {
            self.mode = PlaybackMode::IDLE;
        }

        let (active_on, active_critical) = if self.mode == PlaybackMode::IDLE {
            (false, false)
        } else {
            let (bit_on, total_ticks) = if self.mode == PlaybackMode::PRESET {
                (self.tick < PRESET_ON_TICKS, PRESET_PERIOD_TICKS)
            } else {
                let idx = self.mode.tone_index();
                let bits = PlaybackMode::pattern_lsb(idx);
                let total_ticks = PlaybackMode::total_ticks(idx);
                let bit_idx = (self.tick >> 1) & 15;
                ((bits >> bit_idx) & 1 != 0, total_ticks)
            };

            let critical = self.mode.is_critical();
            let next_tick = self.tick.wrapping_add(1);
            if next_tick >= total_ticks {
                self.tick = 0;
                if self.mode != PlaybackMode::FAULT_LOOP {
                    self.remaining = self.remaining.wrapping_sub(1);
                    if self.remaining == 0 {
                        self.mode = PlaybackMode::IDLE;
                    }
                }
            } else {
                self.tick = next_tick;
            }
            (bit_on, critical)
        };

        let duty_on = if let Some(level) = input.duty {
            let duty = level.0.get();
            if duty >= DUTY_SOLID_PCT {
                self.duty_phase = 0;
                true
            } else {
                let span = DUTY_SOLID_PCT - duty;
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

        let audible = active_critical | input.audible;
        input.lock_alarm_active | (active_on & audible) | (duty_on & !active_critical)
    }
}
