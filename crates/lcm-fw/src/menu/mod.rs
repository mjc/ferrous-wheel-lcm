//! Parked-only 4-slot settings editor driven by direct clicks and stationary footpads.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::{
    FootpadState,
    anim::Effect,
    prefs::{AnimSlot, Preferences},
};

/// Inactivity timeout (ms) before an open setting slot automatically closes.
pub const SLOT_TIMEOUT_MS: u16 = 8_000;
/// Hold-repeat interval (ms) when stepping through the visible top-bar looks.
pub const BAR_LOOK_REPEAT_MS: u16 = 400;

/// On-board setting slots selected by direct multi-click or slow single-click stepping.
///
/// Beeper announcement count equals `slot.beep_count()` (`2 / 3 / 4 / 5`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSlot {
    /// `2x` (2 beeps): Headlight brightness (`15 / 40 / 70 / 100%`, clamped).
    Brightness = 0,
    /// `4x` (3 beeps): Top status bar look (cycles visible effects live).
    BarLook = 1,
    /// `5x` (4 beeps): LCM high-duty alarm threshold (`70 / 80 / 90 / 95%`, clamped).
    DutyAlarm = 2,
    /// `6x` (5 beeps): Idle auto-shutoff (`Left = Off`, `Right = On`).
    IdleTimeout = 3,
}

impl SettingSlot {
    /// Number of announcement beeps played when entering this slot (`2..=5`).
    #[inline(always)]
    #[must_use]
    pub const fn beep_count(self) -> u8 {
        match self {
            Self::Brightness => 2,
            Self::BarLook => 3,
            Self::DutyAlarm => 4,
            Self::IdleTimeout => 5,
        }
    }

    /// Advance to the next slot, or `None` to exit after [`Self::IdleTimeout`].
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Brightness => Some(Self::BarLook),
            Self::BarLook => Some(Self::DutyAlarm),
            Self::DutyAlarm => Some(Self::IdleTimeout),
            Self::IdleTimeout => None,
        }
    }
}

/// Compact 1-byte audible cue returned by [`SlotEditor::update`].
///
/// Encoding: `0` = silent, `1..=4` = buzzer pip count, `5..=8` = discrete tones
/// (`Tick`, `Confirm`, `Limit`, `Exit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotCue(u8);

const _: () = assert!(core::mem::size_of::<SlotCue>() == 1);

impl SlotCue {
    /// No audible cue.
    pub const NONE: Self = Self(0);
    /// Short detent tick (value changed).
    pub const TICK: Self = Self(5);
    /// Double-blip confirm (home look `Battery` or idle timeout enabled).
    pub const CONFIRM: Self = Self(6);
    /// Blunt rejection at a clamped end stop.
    pub const LIMIT: Self = Self(7);
    /// Slot closed due to timeout, both pads, or motion.
    pub const EXIT: Self = Self(8);

    /// Construct a `1..=4` pip cue directly with zero branching.
    #[inline(always)]
    #[must_use]
    pub const fn pips(count: u8) -> Self {
        Self(count)
    }

    /// Return the raw cue code (`0` = none, `1..=4` = pips, `5..=8` = tone index + 5).
    #[inline(always)]
    #[must_use]
    pub const fn raw(self) -> u8 {
        self.0
    }
}

/// Compact 8-byte parked setting-slot editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotEditor {
    slot: Option<SettingSlot>,
    last_pad: u8,
    idle_ms: u16,
    repeat_ms: u16,
}

const _: () = assert!(core::mem::size_of::<SlotEditor>() <= 8);

const PAD_NONE: u8 = FootpadState::None.id();
const PAD_RIGHT: u8 = FootpadState::Right.id();

impl SlotEditor {
    /// Create a closed slot editor.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slot: None,
            last_pad: PAD_NONE,
            idle_ms: 0,
            repeat_ms: 0,
        }
    }

    /// Return whether a setting slot is currently open.
    #[inline(always)]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.slot.is_some()
    }

    /// Return the currently open setting slot, if any.
    #[inline(always)]
    #[must_use]
    pub const fn active_slot(&self) -> Option<SettingSlot> {
        self.slot
    }

    /// Open `slot` with the current stationary pad snapshot and return its beep count (`2..=5`).
    pub fn open(&mut self, slot: SettingSlot, pads: FootpadState) -> u8 {
        self.slot = Some(slot);
        self.last_pad = if pads == FootpadState::Both {
            PAD_NONE
        } else {
            pads.id()
        };
        self.idle_ms = 0;
        self.repeat_ms = 0;
        slot.beep_count()
    }

    /// Advance to the next slot on a slow single click, or close after the last slot.
    ///
    /// Returns `Some(beep_count)` when switching slots, or `None` when closing.
    pub fn step_next(&mut self, pads: FootpadState) -> Option<u8> {
        let next = self.slot.and_then(SettingSlot::next);
        match next {
            Some(slot) => Some(self.open(slot, pads)),
            None => {
                self.close();
                None
            }
        }
    }

    /// Close any open slot immediately.
    #[inline(always)]
    pub fn close(&mut self) {
        self.slot = None;
    }

    /// Process stationary footpad input and inactivity timeout for `dt_ms`.
    ///
    /// Returns `(dirty, cue)`. Moving/unsafe telemetry (`None`) or pressing
    /// both pads closes the slot immediately.
    pub fn update(
        &mut self,
        prefs: &mut Preferences,
        stationary_pads: Option<FootpadState>,
        dt_ms: u16,
    ) -> (bool, SlotCue) {
        let Some(slot) = self.slot else {
            return (false, SlotCue::NONE);
        };
        let pads = match stationary_pads {
            None | Some(FootpadState::Both) => {
                self.slot = None;
                return (false, SlotCue::EXIT);
            }
            Some(pads) => pads,
        };

        let dir = pads.id();
        let prev = self.last_pad;
        self.last_pad = dir;
        if dir == PAD_NONE {
            self.repeat_ms = 0;
            self.idle_ms = self.idle_ms.saturating_add(dt_ms);
            if self.idle_ms >= SLOT_TIMEOUT_MS {
                self.slot = None;
                return (false, SlotCue::EXIT);
            }
            return (false, SlotCue::NONE);
        }

        self.idle_ms = 0;
        let trigger = if dir != prev {
            self.repeat_ms = 0;
            true
        } else if slot == SettingSlot::BarLook {
            self.repeat_ms = self.repeat_ms.saturating_add(dt_ms);
            if self.repeat_ms >= BAR_LOOK_REPEAT_MS {
                self.repeat_ms = 0;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !trigger {
            return (false, SlotCue::NONE);
        }

        apply_edit(prefs, slot, dir == PAD_RIGHT)
    }
}

fn apply_edit(prefs: &mut Preferences, slot: SettingSlot, right: bool) -> (bool, SlotCue) {
    match slot {
        SettingSlot::Brightness => match prefs.headlight_preset.step_clamped(right) {
            Some(preset) => {
                prefs.headlight_preset = preset;
                prefs.headlight_brightness = preset.percent();
                (true, SlotCue::pips(4 - preset.id()))
            }
            None => (false, SlotCue::LIMIT),
        },
        SettingSlot::BarLook => {
            let next = prefs.animation(AnimSlot::Idle).step(right);
            prefs.set_animation(AnimSlot::Idle, next);
            prefs.set_animation(
                AnimSlot::Ride,
                if next == Effect::Battery {
                    Effect::Rainbow
                } else {
                    next
                },
            );
            prefs.set_flag(Preferences::FLAG_STATUS_LEDS, next != Effect::Off);
            let cue = if next == Effect::Battery {
                SlotCue::CONFIRM
            } else {
                SlotCue::TICK
            };
            (true, cue)
        }
        SettingSlot::DutyAlarm => match prefs.duty_alert_pct.step_clamped(right) {
            Some((threshold, pips)) => {
                prefs.duty_alert_pct = threshold;
                prefs.set_flag(Preferences::FLAG_DUTY_ALERTS, true);
                (true, SlotCue::pips(pips))
            }
            None => (false, SlotCue::LIMIT),
        },
        SettingSlot::IdleTimeout => {
            if prefs.idle_timeout_enabled() == right {
                (false, SlotCue::LIMIT)
            } else {
                prefs.set_flag(Preferences::FLAG_IDLE_TIMEOUT, right);
                let cue = if right {
                    SlotCue::CONFIRM
                } else {
                    SlotCue::TICK
                };
                (true, cue)
            }
        }
    }
}
