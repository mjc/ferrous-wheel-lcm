//! Parked-only 4-slot settings editor driven by button clicks and stationary footpads.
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

/// The same one-based number selects the indicator LED and audible pip count.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSlot {
    /// Headlight brightness.
    Brightness,
    /// Top status bar effect (cycles visible effects live).
    BarLook,
    /// High-duty alarm threshold.
    DutyAlarm,
    /// Idle auto-shutoff.
    IdleTimeout,
}

impl SettingSlot {
    /// One-based position on the bar and number of announcement beeps.
    #[must_use]
    pub const fn number(self) -> u8 {
        match self {
            Self::Brightness => 1,
            Self::BarLook => 2,
            Self::DutyAlarm => 3,
            Self::IdleTimeout => 4,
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

/// Feedback from the slot editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SlotCue {
    /// Leave any previously queued feedback alone.
    #[default]
    Silent,
    /// Announce a preset or alarm stop.
    Pips(u8),
    /// Short detent tick.
    Tick,
    /// Double-blip confirmation.
    Confirm,
    /// Rejection at a clamped end stop.
    Limit,
    /// Slot closed.
    Exit,
}

impl SlotCue {
    /// No audible cue.
    pub const NONE: Self = Self::Silent;
    /// Short detent tick.
    pub const TICK: Self = Self::Tick;
    /// Double-blip confirmation.
    pub const CONFIRM: Self = Self::Confirm;
    /// Rejection at a clamped end stop.
    pub const LIMIT: Self = Self::Limit;
    /// Slot closed.
    pub const EXIT: Self = Self::Exit;

    /// Announce a preset or alarm stop.
    #[must_use]
    pub const fn pips(count: u8) -> Self {
        Self::Pips(count)
    }

    /// Original one-byte cue encoding for callers outside the editor.
    #[must_use]
    pub const fn raw(self) -> u8 {
        match self {
            Self::Silent => 0,
            Self::Pips(count) => count,
            Self::Tick => 5,
            Self::Confirm => 6,
            Self::Limit => 7,
            Self::Exit => 8,
        }
    }
}

/// Compact 8-byte parked setting-slot editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotEditor {
    slot: Option<SettingSlot>,
    last_pad: FootpadState,
    elapsed_ms: u16,
    marker_ms: u16,
}

const _: () = assert!(core::mem::size_of::<SlotEditor>() <= 8);

impl SlotEditor {
    /// Create a closed slot editor.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slot: None,
            last_pad: FootpadState::None,
            elapsed_ms: 0,
            marker_ms: 0,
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

    pub(crate) const fn show_marker(&self) -> bool {
        self.marker_ms != 0
    }

    /// Open a setting and announce its number for one second or until an edit.
    pub fn open(&mut self, slot: SettingSlot, pads: FootpadState) -> u8 {
        self.slot = Some(slot);
        self.last_pad = if pads == FootpadState::Both {
            FootpadState::None
        } else {
            pads
        };
        self.elapsed_ms = 0;
        self.marker_ms = 1_000;
        slot.number()
    }

    /// Advance to the next slot on each click, or close after the last slot.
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
        self.marker_ms = 0;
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
                self.close();
                return (false, SlotCue::EXIT);
            }
            Some(pads) => pads,
        };

        self.marker_ms = self.marker_ms.saturating_sub(dt_ms);
        let prev = core::mem::replace(&mut self.last_pad, pads);
        if pads == FootpadState::None {
            // Idle time and held-repeat time are mutually exclusive. Start a
            // fresh idle interval on release instead of carrying held time.
            self.elapsed_ms = if prev == FootpadState::None {
                self.elapsed_ms.saturating_add(dt_ms)
            } else {
                dt_ms
            };
            if self.elapsed_ms >= SLOT_TIMEOUT_MS {
                self.close();
                return (false, SlotCue::EXIT);
            }
            return (false, SlotCue::NONE);
        }

        let trigger = if pads != prev {
            self.elapsed_ms = 0;
            true
        } else if slot == SettingSlot::BarLook {
            self.elapsed_ms = self.elapsed_ms.saturating_add(dt_ms);
            if self.elapsed_ms >= BAR_LOOK_REPEAT_MS {
                self.elapsed_ms = 0;
                true
            } else {
                false
            }
        } else {
            self.elapsed_ms = 0;
            false
        };
        if !trigger {
            return (false, SlotCue::NONE);
        }

        self.marker_ms = 0;
        apply_edit(prefs, slot, pads == FootpadState::Right)
    }
}

fn apply_edit(prefs: &mut Preferences, slot: SettingSlot, right: bool) -> (bool, SlotCue) {
    match slot {
        SettingSlot::Brightness => match prefs.headlight_preset.step_clamped(right) {
            Some(preset) => {
                prefs.apply_headlight_preset(preset);
                (true, SlotCue::pips(4 - preset.id()))
            }
            None => (false, SlotCue::LIMIT),
        },
        SettingSlot::BarLook => {
            let next = prefs.animation(AnimSlot::Idle).step(right);
            prefs.apply_bar_effect(next);
            let cue = if next == Effect::Battery {
                SlotCue::CONFIRM
            } else {
                SlotCue::TICK
            };
            (true, cue)
        }
        SettingSlot::DutyAlarm => match prefs.duty_alert_pct.step_clamped(right) {
            Some((threshold, pips)) => {
                prefs.apply_duty_alarm(threshold);
                (true, SlotCue::pips(pips))
            }
            None => (false, SlotCue::LIMIT),
        },
        SettingSlot::IdleTimeout => {
            if prefs.idle_timeout_enabled() == right {
                (false, SlotCue::LIMIT)
            } else {
                prefs.apply_idle_timeout(right);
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
