//! Parked-only settings menu driven by the button and footpads.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use core::time::Duration;

use lcm_core::{
    FootpadState, Percent,
    prefs::{AnimSlot, Preferences},
};

use crate::power::Frames;

/// Menu inactivity timeout.
pub const MENU_TIMEOUT_TICKS: u16 = Frames::nearest(Duration::from_secs(15)).count();
/// Interval between auto-repeat steps on continuous values.
const PAD_REPEAT_TICKS: u8 = Frames::nearest(Duration::from_millis(600)).short();

/// Settings entry selected by the current menu cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuCategory {
    /// Cycle the headlight preset.
    #[default]
    HeadlightPreset,
    /// Select status brightness in twenty percent steps.
    StatusBrightness,
    /// Cycle the boot animation.
    BootAnim,
    /// Cycle the idle animation.
    IdleAnim,
    /// Cycle the riding animation.
    RideAnim,
    /// Cycle the doze animation.
    DozeAnim,
    /// Cycle the shutdown animation.
    ShutdownAnim,
    /// Step the personal color hue by 16.
    PersonalColor,
    /// Enable or disable duty alerts.
    DutyAlerts,
    /// Enable or disable idle shutdown timeout.
    IdleTimeout,
}

impl MenuCategory {
    /// Stable 0-based category index used by the status-bar menu renderer.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::HeadlightPreset => 0,
            Self::StatusBrightness => 1,
            Self::BootAnim => 2,
            Self::IdleAnim => 3,
            Self::RideAnim => 4,
            Self::DozeAnim => 5,
            Self::ShutdownAnim => 6,
            Self::PersonalColor => 7,
            Self::DutyAlerts => 8,
            Self::IdleTimeout => 9,
        }
    }

    /// Advance to the next category, wrapping after idle timeout.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::HeadlightPreset => Self::StatusBrightness,
            Self::StatusBrightness => Self::BootAnim,
            Self::BootAnim => Self::IdleAnim,
            Self::IdleAnim => Self::RideAnim,
            Self::RideAnim => Self::DozeAnim,
            Self::DozeAnim => Self::ShutdownAnim,
            Self::ShutdownAnim => Self::PersonalColor,
            Self::PersonalColor => Self::DutyAlerts,
            Self::DutyAlerts => Self::IdleTimeout,
            Self::IdleTimeout => Self::HeadlightPreset,
        }
    }

    const fn anim_slot(self) -> Option<AnimSlot> {
        match self {
            Self::BootAnim => Some(AnimSlot::Boot),
            Self::IdleAnim => Some(AnimSlot::Idle),
            Self::RideAnim => Some(AnimSlot::Ride),
            Self::DozeAnim => Some(AnimSlot::Doze),
            Self::ShutdownAnim => Some(AnimSlot::Shutdown),
            Self::HeadlightPreset
            | Self::StatusBrightness
            | Self::PersonalColor
            | Self::DutyAlerts
            | Self::IdleTimeout => None,
        }
    }

    const fn allows_pad_repeat(self) -> bool {
        match self {
            Self::StatusBrightness | Self::PersonalColor => true,
            Self::HeadlightPreset
            | Self::BootAnim
            | Self::IdleAnim
            | Self::RideAnim
            | Self::DozeAnim
            | Self::ShutdownAnim
            | Self::DutyAlerts
            | Self::IdleTimeout => false,
        }
    }
}

/// Inputs sampled by the menu once per foreground tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuInput {
    /// A completed single click, used to enter or advance the menu.
    pub click: bool,
    /// Contacts from a fresh stationary sample. Missing evidence closes the menu.
    pub stationary_pads: Option<FootpadState>,
}

/// Sound or interaction hint for the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuFeedback {
    /// Menu opened.
    Enter,
    /// Cursor or value moved.
    Tick,
    /// Current edit was confirmed.
    Confirm,
    /// Menu closed due to a click, unsafe motion, or timeout.
    Exit,
}

/// Exhaustive visible menu state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuStatus {
    /// Menu is closed.
    #[default]
    Closed,
    /// Menu is open with a selected category and its displayed value.
    Open {
        /// Selected settings category.
        category: MenuCategory,
        /// Displayed category value.
        value: Percent,
    },
}

/// Result of one menu update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuOutcome {
    /// Current menu state and display value.
    pub status: MenuStatus,
    /// Whether persistent settings changed on this update.
    pub dirty: bool,
    /// Optional sound or interaction feedback.
    pub feedback: Option<MenuFeedback>,
}

/// Normalize footpad input to single-pad direction (`Both` behaves like `None`).
const fn normalize_pad(pads: FootpadState) -> FootpadState {
    match pads {
        FootpadState::Both => FootpadState::None,
        FootpadState::None | FootpadState::Left | FootpadState::Right => pads,
    }
}

/// Explicit open/closed state with cursor, pad edge/repeat state, and inactivity timer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MenuState {
    #[default]
    Closed,
    Open {
        category: MenuCategory,
        idle_ticks: u16,
        last_pad: FootpadState,
        pad_hold_ticks: u8,
    },
}

/// Compact local configuration menu; preferences remain in their validated types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettingsMenu {
    state: MenuState,
}

impl SettingsMenu {
    /// Create a closed menu at the first category.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: MenuState::Closed,
        }
    }

    /// Return whether the menu is currently open.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        match self.state {
            MenuState::Closed => false,
            MenuState::Open { .. } => true,
        }
    }

    /// Open the menu at the first category using the current stationary pad state.
    pub fn open(&mut self, pads: FootpadState) {
        self.state = MenuState::Open {
            category: MenuCategory::HeadlightPreset,
            idle_ticks: 0,
            last_pad: normalize_pad(pads),
            pad_hold_ticks: 0,
        };
    }

    /// Close the menu immediately after a second four-click sequence.
    pub fn close(&mut self) {
        self.state = MenuState::Closed;
    }

    /// Update menu state and mutate validated persistent preferences directly.
    pub fn update(&mut self, prefs: &mut Preferences, input: MenuInput) -> MenuOutcome {
        let Some(pads) = input.stationary_pads else {
            let was_open = self.is_active();
            self.state = MenuState::Closed;
            return MenuOutcome {
                status: MenuStatus::Closed,
                dirty: false,
                feedback: was_open.then_some(MenuFeedback::Exit),
            };
        };
        let pad = normalize_pad(pads);
        let (mut category, mut idle_ticks, mut last_pad, mut pad_hold_ticks) = match self.state {
            MenuState::Closed => {
                if input.click {
                    self.open(pads);
                    return self.outcome(false, Some(MenuFeedback::Enter), prefs);
                }
                return MenuOutcome::default();
            }
            MenuState::Open {
                category,
                idle_ticks,
                last_pad,
                pad_hold_ticks,
            } => (category, idle_ticks, last_pad, pad_hold_ticks),
        };
        let mut feedback = None;
        let mut dirty = false;
        if input.click {
            category = category.next();
            feedback = Some(MenuFeedback::Confirm);
            idle_ticks = 0;
            pad_hold_ticks = 0;
        }
        match pad {
            FootpadState::Left | FootpadState::Right => {
                let trigger = if pad != last_pad {
                    pad_hold_ticks = 0;
                    true
                } else {
                    pad_hold_ticks = pad_hold_ticks.saturating_add(1);
                    if category.allows_pad_repeat() && pad_hold_ticks >= PAD_REPEAT_TICKS {
                        pad_hold_ticks = 0;
                        true
                    } else {
                        false
                    }
                };
                last_pad = pad;
                idle_ticks = 0;
                if trigger {
                    adjust(prefs, category, pad == FootpadState::Right);
                    dirty = true;
                    feedback = Some(MenuFeedback::Tick);
                }
            }
            FootpadState::None | FootpadState::Both => {
                last_pad = FootpadState::None;
                pad_hold_ticks = 0;
                if !input.click {
                    idle_ticks = idle_ticks.saturating_add(1);
                    if idle_ticks >= MENU_TIMEOUT_TICKS {
                        self.state = MenuState::Closed;
                        return MenuOutcome {
                            status: MenuStatus::Closed,
                            dirty,
                            feedback: Some(MenuFeedback::Exit),
                        };
                    }
                }
            }
        }
        self.state = MenuState::Open {
            category,
            idle_ticks,
            last_pad,
            pad_hold_ticks,
        };
        self.outcome(dirty, feedback, prefs)
    }

    #[inline(always)]
    fn outcome(
        &self,
        dirty: bool,
        feedback: Option<MenuFeedback>,
        prefs: &Preferences,
    ) -> MenuOutcome {
        let status = match self.state {
            MenuState::Closed => MenuStatus::Closed,
            MenuState::Open { category, .. } => MenuStatus::Open {
                category,
                value: value(prefs, category),
            },
        };
        MenuOutcome {
            status,
            dirty,
            feedback,
        }
    }
}

fn value(p: &Preferences, c: MenuCategory) -> Percent {
    let raw = if let Some(slot) = c.anim_slot() {
        p.animation(slot).id()
    } else {
        match c {
            MenuCategory::HeadlightPreset => p.headlight_preset.id().saturating_mul(25),
            MenuCategory::StatusBrightness => p.status_brightness.get(),
            MenuCategory::PersonalColor => p.personal_color_hue,
            MenuCategory::DutyAlerts => u8::from(p.enable_duty_alerts),
            MenuCategory::IdleTimeout => u8::from(p.idle_timeout_enabled),
            MenuCategory::BootAnim
            | MenuCategory::IdleAnim
            | MenuCategory::RideAnim
            | MenuCategory::DozeAnim
            | MenuCategory::ShutdownAnim => 0,
        }
    };
    Percent::try_new(raw.min(100)).unwrap_or(Percent::MAX)
}

fn adjust(p: &mut Preferences, c: MenuCategory, increment: bool) {
    if let Some(slot) = c.anim_slot() {
        let current = p.animation(slot);
        p.set_animation(
            slot,
            if increment {
                current.next()
            } else {
                current.prev()
            },
        );
        return;
    }
    match c {
        MenuCategory::HeadlightPreset => {
            p.headlight_preset = if increment {
                p.headlight_preset.next()
            } else {
                p.headlight_preset.prev()
            }
        }
        MenuCategory::StatusBrightness => {
            let level = p.status_brightness.get();
            p.status_brightness = Percent::try_new(if increment {
                level.saturating_add(20).min(100)
            } else {
                level.saturating_sub(20)
            })
            .unwrap_or(Percent::MAX);
        }
        MenuCategory::PersonalColor => {
            p.personal_color_hue =
                p.personal_color_hue
                    .wrapping_add(if increment { 16 } else { 240 })
        }
        MenuCategory::DutyAlerts => p.enable_duty_alerts = !p.enable_duty_alerts,
        MenuCategory::IdleTimeout => p.idle_timeout_enabled = !p.idle_timeout_enabled,
        MenuCategory::BootAnim
        | MenuCategory::IdleAnim
        | MenuCategory::RideAnim
        | MenuCategory::DozeAnim
        | MenuCategory::ShutdownAnim => {}
    }
}
