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

vesc_protocol::wire_enum! {
    /// The same one-based number selects the indicator LED and audible pip count.
    pub enum SettingSlot {
        /// Headlight brightness.
        Brightness = 1,
        /// Top status bar effect (cycles visible effects live).
        BarLook = 2,
        /// High-duty alarm threshold.
        DutyAlarm = 3,
        /// Idle auto-shutoff.
        IdleTimeout = 4,
    }
}

impl SettingSlot {
    /// One-based position on the bar and number of announcement beeps.
    #[must_use]
    pub const fn number(self) -> u8 {
        self.id()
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

/// Compact parked setting-slot editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotEditor {
    slot: Option<SettingSlot>,
    last_pad: FootpadState,
    marker_ms: u16,
    elapsed_ms: u16,
}

const _: () = assert!(core::mem::size_of::<SlotEditor>() <= 8);

impl SlotEditor {
    /// Create a closed slot editor.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slot: None,
            last_pad: FootpadState::None,
            marker_ms: 0,
            elapsed_ms: 0,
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
    #[inline(always)]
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
        match self.slot.and_then(SettingSlot::next) {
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
        let Some(pads) = stationary_pads else {
            return (false, self.cancel());
        };
        let (edited, cue) = self.edit(prefs, pads, dt_ms);
        (edited.is_some(), cue)
    }

    pub(crate) fn cancel(&mut self) -> SlotCue {
        if !self.is_active() {
            return SlotCue::Silent;
        }
        self.close();
        SlotCue::Exit
    }

    /// Only a change to the preferences carries the slot that was edited.
    pub(crate) fn edit(
        &mut self,
        prefs: &mut Preferences,
        pads: FootpadState,
        dt_ms: u16,
    ) -> (Option<SettingSlot>, SlotCue) {
        let Some(slot) = self.slot else {
            return (None, SlotCue::NONE);
        };
        if pads == FootpadState::Both {
            self.close();
            return (None, SlotCue::EXIT);
        }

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
                return (None, SlotCue::EXIT);
            }
            return (None, SlotCue::NONE);
        }

        if pads == prev {
            if slot != SettingSlot::BarLook {
                self.elapsed_ms = 0;
                return (None, SlotCue::NONE);
            }
            self.elapsed_ms = self.elapsed_ms.saturating_add(dt_ms);
            if self.elapsed_ms < BAR_LOOK_REPEAT_MS {
                return (None, SlotCue::NONE);
            }
        }
        self.elapsed_ms = 0;
        self.marker_ms = 0;
        apply_edit(prefs, slot, pads == FootpadState::Right)
    }
}

fn apply_edit(
    prefs: &mut Preferences,
    slot: SettingSlot,
    right: bool,
) -> (Option<SettingSlot>, SlotCue) {
    match slot {
        SettingSlot::Brightness => match prefs.headlight_preset.step_clamped(right) {
            Some(preset) => {
                prefs.apply_headlight_preset(preset);
                (Some(slot), SlotCue::pips(4 - preset.id()))
            }
            None => (None, SlotCue::LIMIT),
        },
        SettingSlot::BarLook => {
            let next = prefs.animation(AnimSlot::Idle).step(right);
            prefs.apply_bar_effect(next);
            let cue = if next == Effect::Battery {
                SlotCue::CONFIRM
            } else {
                SlotCue::TICK
            };
            (Some(slot), cue)
        }
        SettingSlot::DutyAlarm => match prefs.duty_alert_pct.step_clamped(right) {
            Some((threshold, pips)) => {
                prefs.apply_duty_alarm(threshold);
                (Some(slot), SlotCue::pips(pips))
            }
            None => (None, SlotCue::LIMIT),
        },
        SettingSlot::IdleTimeout => {
            if prefs.idle_timeout_enabled() == right {
                (None, SlotCue::LIMIT)
            } else {
                prefs.apply_idle_timeout(right);
                let cue = if right {
                    SlotCue::CONFIRM
                } else {
                    SlotCue::TICK
                };
                (Some(slot), cue)
            }
        }
    }
}
