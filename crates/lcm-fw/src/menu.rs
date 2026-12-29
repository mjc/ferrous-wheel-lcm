//! Parked-only settings menu driven by the button and footpads.
#![forbid(unsafe_code)]

use lcm_core::{
    Percent,
    prefs::{AnimSlot, Preferences},
};

/// Menu inactivity timeout (~15 seconds at the nominal 76 ms foreground tick).
pub const MENU_TIMEOUT_TICKS: u16 = 197;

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
    /// Advance to the next category, wrapping after idle timeout.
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
}

/// Inputs sampled by the menu once per foreground tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuInput {
    /// A completed single click, used to enter or advance the menu.
    pub click: bool,
    /// Left footpad contact; decrements the selected setting.
    pub left_pad: bool,
    /// Right footpad contact; increments the selected setting.
    pub right_pad: bool,
    /// True only when the application has fresh evidence that the board is safely parked.
    pub parked: bool,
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

/// Explicit open/closed state with cursor, pad edge/repeat state, and inactivity timer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MenuState {
    #[default]
    Closed,
    Open {
        category: MenuCategory,
        idle_ticks: u16,
        last_pad: i8,
        pad_hold_ticks: u8,
    },
}

/// Number of foreground ticks (~600 ms) between auto-repeat steps on continuous values.
const PAD_REPEAT_TICKS: u8 = 8;

const fn allows_pad_repeat(category: MenuCategory) -> bool {
    match category {
        MenuCategory::StatusBrightness | MenuCategory::PersonalColor => true,
        MenuCategory::HeadlightPreset
        | MenuCategory::BootAnim
        | MenuCategory::IdleAnim
        | MenuCategory::RideAnim
        | MenuCategory::DozeAnim
        | MenuCategory::ShutdownAnim
        | MenuCategory::DutyAlerts
        | MenuCategory::IdleTimeout => false,
    }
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

    /// Close the menu immediately after a second four-click sequence.
    pub fn close(&mut self) {
        self.state = MenuState::Closed;
    }

    /// Return the currently selected category.
    #[must_use]
    pub const fn category(&self) -> MenuCategory {
        match self.state {
            MenuState::Closed => MenuCategory::HeadlightPreset,
            MenuState::Open { category, .. } => category,
        }
    }

    /// Update menu state and mutate validated persistent preferences directly.
    pub fn update(&mut self, prefs: &mut Preferences, input: MenuInput) -> MenuOutcome {
        if !input.parked {
            let was_open = self.is_active();
            self.state = MenuState::Closed;
            return MenuOutcome {
                status: MenuStatus::Closed,
                dirty: false,
                feedback: was_open.then_some(MenuFeedback::Exit),
            };
        }
        if self.state == MenuState::Closed {
            if input.click {
                let pad = pad_dir(input.left_pad, input.right_pad);
                self.state = MenuState::Open {
                    category: MenuCategory::HeadlightPreset,
                    idle_ticks: 0,
                    last_pad: pad,
                    pad_hold_ticks: 0,
                };
                return self.outcome(false, Some(MenuFeedback::Enter), prefs);
            }
            return MenuOutcome::default();
        }
        let (mut category, mut idle_ticks, mut last_pad, mut pad_hold_ticks) = match self.state {
            MenuState::Closed => return MenuOutcome::default(),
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
        let pad = pad_dir(input.left_pad, input.right_pad);
        if pad != 0 {
            let trigger = if pad != last_pad {
                pad_hold_ticks = 0;
                true
            } else {
                pad_hold_ticks = pad_hold_ticks.saturating_add(1);
                if allows_pad_repeat(category) && pad_hold_ticks >= PAD_REPEAT_TICKS {
                    pad_hold_ticks = 0;
                    true
                } else {
                    false
                }
            };
            last_pad = pad;
            idle_ticks = 0;
            if trigger {
                dirty = adjust(prefs, category, pad > 0);
                feedback = Some(if dirty {
                    MenuFeedback::Tick
                } else {
                    MenuFeedback::Confirm
                });
            }
        } else {
            last_pad = 0;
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
        self.state = MenuState::Open {
            category,
            idle_ticks,
            last_pad,
            pad_hold_ticks,
        };
        self.outcome(dirty, feedback, prefs)
    }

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

fn pad_dir(left: bool, right: bool) -> i8 {
    match (left, right) {
        (true, false) => -1,
        (false, true) => 1,
        (false, false) | (true, true) => 0,
    }
}

fn value(p: &Preferences, c: MenuCategory) -> Percent {
    let raw = match c {
        MenuCategory::HeadlightPreset => p.headlight_preset.as_u8().saturating_mul(25),
        MenuCategory::StatusBrightness => p.status_brightness.get(),
        MenuCategory::BootAnim => p.animation(AnimSlot::Boot).to_u8(),
        MenuCategory::IdleAnim => p.animation(AnimSlot::Idle).to_u8(),
        MenuCategory::RideAnim => p.animation(AnimSlot::Ride).to_u8(),
        MenuCategory::DozeAnim => p.animation(AnimSlot::Doze).to_u8(),
        MenuCategory::ShutdownAnim => p.animation(AnimSlot::Shutdown).to_u8(),
        MenuCategory::PersonalColor => p.personal_color_hue,
        MenuCategory::DutyAlerts => u8::from(p.enable_duty_alerts),
        MenuCategory::IdleTimeout => u8::from(p.idle_timeout_enabled),
    };
    Percent::try_new(raw.min(100)).unwrap_or(Percent::MAX)
}

fn adjust(p: &mut Preferences, c: MenuCategory, increment: bool) -> bool {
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
        MenuCategory::BootAnim => adjust_effect(p, AnimSlot::Boot, increment),
        MenuCategory::IdleAnim => adjust_effect(p, AnimSlot::Idle, increment),
        MenuCategory::RideAnim => adjust_effect(p, AnimSlot::Ride, increment),
        MenuCategory::DozeAnim => adjust_effect(p, AnimSlot::Doze, increment),
        MenuCategory::ShutdownAnim => adjust_effect(p, AnimSlot::Shutdown, increment),
        MenuCategory::PersonalColor => {
            p.personal_color_hue =
                p.personal_color_hue
                    .wrapping_add(if increment { 16 } else { 240 })
        }
        MenuCategory::DutyAlerts => p.enable_duty_alerts = !p.enable_duty_alerts,
        MenuCategory::IdleTimeout => p.idle_timeout_enabled = !p.idle_timeout_enabled,
    }
    true
}

fn adjust_effect(p: &mut Preferences, slot: AnimSlot, increment: bool) {
    let current = p.animation(slot);
    p.set_animation(
        slot,
        if increment {
            current.next()
        } else {
            current.prev()
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcm_core::{anim::Effect, prefs::HeadlightPreset};
    fn parked() -> MenuInput {
        MenuInput {
            parked: true,
            ..MenuInput::default()
        }
    }
    #[test]
    fn requires_parked_and_opens_on_click() {
        let mut m = SettingsMenu::new();
        let mut p = Preferences::defaults();
        assert_eq!(
            m.update(
                &mut p,
                MenuInput {
                    click: true,
                    ..MenuInput::default()
                }
            )
            .status,
            MenuStatus::Closed
        );
        let out = m.update(
            &mut p,
            MenuInput {
                click: true,
                parked: true,
                ..MenuInput::default()
            },
        );
        assert_eq!(out.feedback, Some(MenuFeedback::Enter));
        assert_eq!(
            out.status,
            MenuStatus::Open {
                category: MenuCategory::HeadlightPreset,
                value: Percent::try_new(0).unwrap()
            }
        );
    }
    #[test]
    fn click_advances_and_right_pad_edits() {
        let mut m = SettingsMenu::new();
        let mut p = Preferences::defaults();
        let _ = m.update(
            &mut p,
            MenuInput {
                click: true,
                parked: true,
                ..MenuInput::default()
            },
        );
        let out = m.update(
            &mut p,
            MenuInput {
                click: true,
                ..parked()
            },
        );
        assert_eq!(
            out.status,
            MenuStatus::Open {
                category: MenuCategory::StatusBrightness,
                value: Percent::try_new(20).unwrap()
            }
        );
        let _ = m.update(
            &mut p,
            MenuInput {
                right_pad: true,
                ..parked()
            },
        );
        assert_eq!(p.status_brightness.get(), 40);
    }
    #[test]
    fn preset_and_effect_cycles_are_validated() {
        let mut p = Preferences::defaults();
        p.headlight_preset = HeadlightPreset::try_new(3).unwrap();
        assert!(adjust(&mut p, MenuCategory::HeadlightPreset, true));
        assert_eq!(p.headlight_preset, HeadlightPreset::DEFAULT);
        p.set_animation(AnimSlot::Shutdown, Effect::Classic);
        assert!(adjust(&mut p, MenuCategory::ShutdownAnim, true));
        assert_eq!(p.animation(AnimSlot::Shutdown), Effect::Off);
    }
    #[test]
    fn unsafe_motion_exits_and_timeout_exits() {
        let mut m = SettingsMenu::new();
        let mut p = Preferences::defaults();
        let _ = m.update(
            &mut p,
            MenuInput {
                click: true,
                parked: true,
                ..MenuInput::default()
            },
        );
        assert_eq!(
            m.update(&mut p, MenuInput::default()).feedback,
            Some(MenuFeedback::Exit)
        );
        let _ = m.update(
            &mut p,
            MenuInput {
                click: true,
                parked: true,
                ..MenuInput::default()
            },
        );
        let mut out = MenuOutcome::default();
        for _ in 0..MENU_TIMEOUT_TICKS {
            out = m.update(&mut p, parked());
        }
        assert_eq!(out.status, MenuStatus::Closed);
        assert_eq!(out.feedback, Some(MenuFeedback::Exit));
    }
    #[test]
    fn both_pads_do_not_change_setting() {
        let mut m = SettingsMenu::new();
        let mut p = Preferences::defaults();
        let _ = m.update(
            &mut p,
            MenuInput {
                click: true,
                parked: true,
                ..MenuInput::default()
            },
        );
        let out = m.update(
            &mut p,
            MenuInput {
                left_pad: true,
                right_pad: true,
                ..parked()
            },
        );
        assert!(!out.dirty);
    }

    #[test]
    fn held_pad_does_not_spam_boolean_toggles_and_rate_limits_continuous_values() {
        let mut m = SettingsMenu::new();
        let mut p = Preferences::defaults();
        // Open menu -> HeadlightPreset (discrete, edge-only).
        let _ = m.update(
            &mut p,
            MenuInput {
                click: true,
                parked: true,
                ..MenuInput::default()
            },
        );
        // Holding right pad across 12 ticks must only change HeadlightPreset ONCE (on rising edge).
        let mut dirty_count = 0u8;
        for _ in 0..12 {
            if m.update(
                &mut p,
                MenuInput {
                    right_pad: true,
                    ..parked()
                },
            )
            .dirty
            {
                dirty_count += 1;
            }
        }
        assert_eq!(dirty_count, 1);

        // Advance to StatusBrightness (continuous, repeats every PAD_REPEAT_TICKS).
        let _ = m.update(
            &mut p,
            MenuInput {
                click: true,
                ..parked()
            },
        );
        let initial = p.status_brightness.get();
        let mut cont_dirty = 0u8;
        for _ in 0..(PAD_REPEAT_TICKS + 1) {
            if m.update(
                &mut p,
                MenuInput {
                    right_pad: true,
                    ..parked()
                },
            )
            .dirty
            {
                cont_dirty += 1;
            }
        }
        // 1 initial edge + 1 repeat after PAD_REPEAT_TICKS ticks.
        assert_eq!(cont_dirty, 2);
        assert_eq!(p.status_brightness.get(), initial + 40);
    }
}
