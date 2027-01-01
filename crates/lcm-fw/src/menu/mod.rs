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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PadMode {
    Idle,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OpenSlot {
    slot: SettingSlot,
    mode: PadMode,
    marker_ms: u16,
    elapsed_ms: u16,
}

/// Compact parked setting-slot editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotEditor {
    open: Option<OpenSlot>,
}

const _: () = assert!(core::mem::size_of::<SlotEditor>() <= 8);

impl SlotEditor {
    /// Create a closed slot editor.
    #[must_use]
    pub const fn new() -> Self {
        Self { open: None }
    }

    /// Return whether a setting slot is currently open.
    #[inline(always)]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.open.is_some()
    }

    /// Return the currently open setting slot, if any.
    #[inline(always)]
    #[must_use]
    pub const fn active_slot(&self) -> Option<SettingSlot> {
        match self.open {
            Some(open) => Some(open.slot),
            None => None,
        }
    }

    pub(crate) const fn show_marker(&self) -> bool {
        match self.open {
            Some(open) => open.marker_ms != 0,
            None => false,
        }
    }

    /// Open a setting and announce its number for one second or until an edit.
    #[inline(always)]
    pub fn open(&mut self, slot: SettingSlot, pads: FootpadState) -> u8 {
        let mode = match pads {
            FootpadState::Left => PadMode::Left,
            FootpadState::Right => PadMode::Right,
            FootpadState::None | FootpadState::Both => PadMode::Idle,
        };
        self.open = Some(OpenSlot {
            slot,
            mode,
            marker_ms: 1_000,
            elapsed_ms: 0,
        });
        slot.number()
    }

    /// Advance to the next slot on each click, or close after the last slot.
    ///
    /// Returns `Some(beep_count)` when switching slots, or `None` when closing.
    pub fn step_next(&mut self, pads: FootpadState) -> Option<u8> {
        match self.active_slot().and_then(SettingSlot::next) {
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
        self.open = None;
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
        let Some(open) = &mut self.open else {
            return (false, SlotCue::NONE);
        };
        let slot = open.slot;
        let next_mode = match stationary_pads {
            None | Some(FootpadState::Both) => {
                self.open = None;
                return (false, SlotCue::EXIT);
            }
            Some(FootpadState::None) => PadMode::Idle,
            Some(FootpadState::Left) => PadMode::Left,
            Some(FootpadState::Right) => PadMode::Right,
        };
        open.marker_ms = open.marker_ms.saturating_sub(dt_ms);
        let changed = next_mode != open.mode;
        open.mode = next_mode;
        let elapsed = if changed {
            dt_ms
        } else {
            open.elapsed_ms.saturating_add(dt_ms)
        };
        let right = match next_mode {
            PadMode::Idle => {
                if elapsed >= SLOT_TIMEOUT_MS {
                    self.open = None;
                    return (false, SlotCue::EXIT);
                }
                open.elapsed_ms = elapsed;
                return (false, SlotCue::NONE);
            }
            PadMode::Left | PadMode::Right => {
                if !changed && (slot != SettingSlot::BarLook || elapsed < BAR_LOOK_REPEAT_MS) {
                    open.elapsed_ms = if slot == SettingSlot::BarLook {
                        elapsed
                    } else {
                        0
                    };
                    return (false, SlotCue::NONE);
                }
                open.elapsed_ms = 0;
                next_mode == PadMode::Right
            }
        };
        open.marker_ms = 0;
        apply_edit(prefs, slot, right)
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
