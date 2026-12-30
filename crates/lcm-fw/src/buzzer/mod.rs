//! Integer-only 10 ms-resolution ALCM + Surfdado melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::prefs::DutyAlertThreshold;

/// Fixed engine tick period in milliseconds.
pub const BUZZER_TICK_MS: u8 = 10;

const PRESET_ON_TICKS: u8 = 5;
const PRESET_PERIOD_TICKS: u8 = 20;

const MENU_TICK_IDX: u8 = 5;
const MENU_CONFIRM_IDX: u8 = 6;
const FIRST_CRITICAL_IDX: u8 = 7;
const FAULT_IDX: u8 = 8;

const TONE_TICKS_4_BIT: u8 = 8;
const TONE_TICKS_8_BIT: u8 = 16;
const TONE_TICKS_16_BIT: u8 = 32;

const MODE_IDLE: u8 = 0;
const MODE_PRESET: u8 = 1;
const MODE_FIRST_TONE: u8 = 2;
const MODE_FIRST_CRITICAL: u8 = MODE_FIRST_TONE + FIRST_CRITICAL_IDX;
const MODE_FAULT_LOOP: u8 = 12;

const DUTY_SOLID_PCT: u8 = 98;
const DUTY_MAX_SPAN: u8 = 28;
const DUTY_MIN_PERIOD_TICKS: u8 = 8;

/// Tone patterns use MSB-first 16-bit masks at 20 ms per bit (two 10 ms ticks).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneId {
    /// Short acknowledgement (`0xC000`).
    Ack = 0,
    /// Double-blip rejection / unrecognized click (`0xCC00`).
    Nack = 1,
    /// Mute enabled confirmation (`0xF000`).
    MuteOn = 2,
    /// Mute disabled confirmation (`0x8F00`).
    MuteOff = 3,
    /// Lock action inhibited (`0xAA00`).
    LockInhibited = 4,
    /// Menu navigation tick (`0x8000`, 4 bits).
    MenuTick = 5,
    /// Menu selection confirmation (`0xCC00`, 8 bits).
    MenuConfirm = 6,
    /// Critical factory reset warning melody (`0xF3CF`).
    FactoryReset = 7,
    /// Critical repeating fault warning (`0xAAAF`).
    Fault = 8,
    /// Critical shutdown warning melody (`0xF0F0`).
    Shutdown = 9,
}

// Stored bit-reversed (LSB-first) so playback shifts right without an `0x8000`
// mask. Order must match `tone_index`.
const PATTERN_BITS_LSB: [u16; 10] = [
    0xC000_u16.reverse_bits(), // Ack
    0xCC00_u16.reverse_bits(), // Nack
    0xF000_u16.reverse_bits(), // MuteOn
    0x8F00_u16.reverse_bits(), // MuteOff
    0xAA00_u16.reverse_bits(), // LockInhibited
    0x8000_u16.reverse_bits(), // MenuTick
    0xCC00_u16.reverse_bits(), // MenuConfirm
    0xF3CF_u16.reverse_bits(), // FactoryReset
    0xAAAF_u16.reverse_bits(), // Fault
    0xF0F0_u16.reverse_bits(), // Shutdown
];

const fn tone_index(id: ToneId) -> u8 {
    match id {
        ToneId::Ack => 0,
        ToneId::Nack => 1,
        ToneId::MuteOn => 2,
        ToneId::MuteOff => 3,
        ToneId::LockInhibited => 4,
        ToneId::MenuTick => 5,
        ToneId::MenuConfirm => 6,
        ToneId::FactoryReset => 7,
        ToneId::Fault => 8,
        ToneId::Shutdown => 9,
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
    /// Active playback mode: `0` idle, `1` preset beeps, `2..=11` one-shot tone,
    /// `12` looping fault. Modes `>= 9` are critical and override mute and duty alerts.
    mode: u8,
    tick: u8,
    remaining: u8,
    duty_phase: u8,
}

impl BuzzerEngine {
    /// Create a silent engine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            mode: MODE_IDLE,
            tick: 0,
            remaining: 0,
            duty_phase: 0,
        }
    }

    /// Queue `count` 50 ms preset beeps with 150 ms gaps (200 ms period).
    ///
    /// Interruptible by critical alerts and ignored while a critical tone is active.
    /// Passing `0` leaves current playback unchanged.
    pub fn trigger_preset_beeps(&mut self, count: u8) {
        if count == 0 || self.mode >= MODE_FIRST_CRITICAL {
            return;
        }
        self.mode = MODE_PRESET;
        self.tick = 0;
        self.remaining = count;
    }

    /// Advance one 10 ms tick and return whether the active buzzer pin is high.
    ///
    /// Lock alarm sounds continuously while held and overrides mute. Critical tones
    /// (`Fault`, `Shutdown`, `FactoryReset`) override mute and duty alerts. Setting
    /// `force_unmuted` overrides `muted` for all feedback. Flywheel mode suppresses
    /// the duty warning completely.
    #[inline(never)]
    pub fn step_10ms(&mut self, input: BuzzerInput) -> bool {
        if input.fault_active {
            if self.mode != MODE_FAULT_LOOP {
                self.mode = MODE_FAULT_LOOP;
                self.tick = 0;
            }
        } else {
            if self.mode == MODE_FAULT_LOOP {
                self.mode = MODE_IDLE;
            }
            if let Some(id) = input.trigger {
                self.mode = MODE_FIRST_TONE + tone_index(id);
                self.tick = 0;
                self.remaining = 1;
            }
        }

        let (active_on, active_critical) = if self.mode == MODE_IDLE {
            (false, false)
        } else {
            let (bit_on, total_ticks) = if self.mode == MODE_PRESET {
                (self.tick < PRESET_ON_TICKS, PRESET_PERIOD_TICKS)
            } else {
                let idx = if self.mode == MODE_FAULT_LOOP {
                    FAULT_IDX
                } else {
                    self.mode - MODE_FIRST_TONE
                };
                let bits = match PATTERN_BITS_LSB.get(usize::from(idx)) {
                    Some(&b) => b,
                    None => 0,
                };
                let total_ticks = match idx {
                    MENU_TICK_IDX => TONE_TICKS_4_BIT,
                    MENU_CONFIRM_IDX => TONE_TICKS_8_BIT,
                    _ => TONE_TICKS_16_BIT,
                };
                let bit_idx = (self.tick >> 1) & 15;
                ((bits >> bit_idx) & 1 != 0, total_ticks)
            };

            let critical = self.mode >= MODE_FIRST_CRITICAL;
            let next_tick = self.tick.saturating_add(1);
            if next_tick >= total_ticks {
                self.tick = 0;
                if self.mode != MODE_FAULT_LOOP {
                    self.remaining = self.remaining.saturating_sub(1);
                    if self.remaining == 0 {
                        self.mode = MODE_IDLE;
                    }
                }
            } else {
                self.tick = next_tick;
            }
            (bit_on, critical)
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

        if input.lock_alarm_active {
            return true;
        }
        if active_critical {
            return active_on;
        }
        !(input.muted && !input.force_unmuted) && (active_on || duty_on)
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
