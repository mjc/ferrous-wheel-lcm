//! Parked-only settings menu driven by button gestures and stationary footpads.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::{
    FootpadState, Percent,
    anim::Effect,
    prefs::{AnimSlot, Preferences},
};

/// Menu inactivity timeout in milliseconds.
pub const MENU_TIMEOUT_MS: u16 = 15_000;
/// Duration of the category color flash shown after entering or switching categories.
pub const CATEGORY_FLASH_MS: u16 = 400;
/// Auto-repeat interval for continuous brightness and hue sweeps.
pub const CONTINUOUS_REPEAT_MS: u16 = 100;
/// Auto-repeat interval for cycling discrete animation slots while held.
pub const ANIM_REPEAT_MS: u16 = 600;

/// Step size for headlight and status brightness edits (percent).
const BRIGHTNESS_STEP: u8 = 5;
/// Forward hue step for smooth personal-color sweeps (`+8 mod 256`).
const HUE_STEP: u8 = 8;
/// Reverse hue step for smooth personal-color sweeps (`-8 mod 256`).
const HUE_NEG_STEP: u8 = 248;

#[cfg(test)]
const PERCENT_ZERO: Percent = match Percent::try_new(0) {
    Some(p) => p,
    None => Percent::MAX,
};

/// Direction of a button-only or footpad menu value adjustment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdjustDir {
    /// No adjustment input active.
    #[default]
    None,
    /// Increment or advance the selected value (`ClickHold` or right pad).
    Up,
    /// Decrement or reverse the selected value (`DoubleClickHold` or left pad).
    Down,
}

/// Settings entry selected by the current menu cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuCategory {
    /// Cycle the headlight preset.
    #[default]
    HeadlightPreset,
    /// Adjust manual headlight brightness in 5% steps.
    HeadlightBrightness,
    /// Adjust status LED brightness in 5% steps.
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
    /// Sweep the personal color hue by +8/-8.
    PersonalColor,
    /// Enable or disable duty alerts.
    DutyAlerts,
    /// Enable or disable idle shutdown timeout.
    IdleTimeout,
    /// Enable or disable audible buzzer feedback.
    EnableBeep,
    /// Enable or disable the status LED strip.
    EnableStatusLeds,
}

impl MenuCategory {
    /// Total number of menu categories.
    pub const COUNT: u8 = 13;

    /// Stable 0-based category index used by the status-bar menu renderer.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::HeadlightPreset => 0,
            Self::HeadlightBrightness => 1,
            Self::StatusBrightness => 2,
            Self::BootAnim => 3,
            Self::IdleAnim => 4,
            Self::RideAnim => 5,
            Self::DozeAnim => 6,
            Self::ShutdownAnim => 7,
            Self::PersonalColor => 8,
            Self::DutyAlerts => 9,
            Self::IdleTimeout => 10,
            Self::EnableBeep => 11,
            Self::EnableStatusLeds => 12,
        }
    }

    const ALL: [Self; 13] = [
        Self::HeadlightPreset,
        Self::HeadlightBrightness,
        Self::StatusBrightness,
        Self::BootAnim,
        Self::IdleAnim,
        Self::RideAnim,
        Self::DozeAnim,
        Self::ShutdownAnim,
        Self::PersonalColor,
        Self::DutyAlerts,
        Self::IdleTimeout,
        Self::EnableBeep,
        Self::EnableStatusLeds,
    ];

    const fn from_index(idx: u8) -> Self {
        let mut bytes = [0u8; core::mem::size_of::<usize>()];
        bytes[0] = idx;
        let pos = usize::from_le_bytes(bytes);
        if pos < Self::ALL.len() {
            Self::ALL[pos]
        } else {
            Self::HeadlightPreset
        }
    }

    /// Advance to the next category, wrapping after [`Self::EnableStatusLeds`].
    #[must_use]
    pub const fn next(self) -> Self {
        let idx = self.index();
        Self::from_index(if idx + 1 >= Self::COUNT { 0 } else { idx + 1 })
    }

    /// Step back to the previous category, wrapping before [`Self::HeadlightPreset`].
    #[must_use]
    pub const fn prev(self) -> Self {
        let idx = self.index();
        Self::from_index(if idx == 0 { Self::COUNT - 1 } else { idx - 1 })
    }

    const fn anim_slot(self) -> Option<AnimSlot> {
        match self {
            Self::BootAnim => Some(AnimSlot::Boot),
            Self::IdleAnim => Some(AnimSlot::Idle),
            Self::RideAnim => Some(AnimSlot::Ride),
            Self::DozeAnim => Some(AnimSlot::Doze),
            Self::ShutdownAnim => Some(AnimSlot::Shutdown),
            Self::HeadlightPreset
            | Self::HeadlightBrightness
            | Self::StatusBrightness
            | Self::PersonalColor
            | Self::DutyAlerts
            | Self::IdleTimeout
            | Self::EnableBeep
            | Self::EnableStatusLeds => None,
        }
    }

    const fn repeat_interval_ms(self) -> Option<u16> {
        match self {
            Self::HeadlightBrightness | Self::StatusBrightness | Self::PersonalColor => {
                Some(CONTINUOUS_REPEAT_MS)
            }
            Self::BootAnim
            | Self::IdleAnim
            | Self::RideAnim
            | Self::DozeAnim
            | Self::ShutdownAnim => Some(ANIM_REPEAT_MS),
            Self::HeadlightPreset
            | Self::DutyAlerts
            | Self::IdleTimeout
            | Self::EnableBeep
            | Self::EnableStatusLeds => None,
        }
    }
}

/// Inputs sampled by the menu once per foreground tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuInput {
    /// Single click: open the menu when closed, or advance to the next category when open.
    pub next_category: bool,
    /// Double click: step back to the previous category.
    pub prev_category: bool,
    /// Hold or quad-click: close the menu immediately.
    pub exit_requested: bool,
    /// Button-only value adjustment (`ClickHold` = `Up`, `DoubleClickHold` = `Down`).
    pub button_adjust: AdjustDir,
    /// Contacts from a fresh stationary sample. `None` (unsafe/moving) closes the menu.
    pub stationary_pads: Option<FootpadState>,
    /// Elapsed milliseconds since the previous update.
    pub dt_ms: u16,
}

/// Sound or interaction hint for the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuFeedback {
    /// Menu opened.
    Enter,
    /// Selected value was adjusted.
    Tick,
    /// Category cursor changed.
    Confirm,
    /// Menu closed due to exit request, unsafe motion, or timeout.
    Exit,
}

/// Live visual preview for the active menu category and value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPreview {
    /// Brief category color flash shown when entering or switching categories.
    CategoryFlash {
        /// Newly selected category.
        category: MenuCategory,
    },
    /// Live headlight output and proportional bar level.
    HeadlightLevel(Percent),
    /// Live white status bar at the chosen brightness.
    StatusBrightness(Percent),
    /// Live running animation preview for the selected slot.
    Animation(Effect),
    /// Live full-bar preview of the chosen personal color hue.
    PersonalColor(u8),
    /// Boolean toggle preview (`true` = green/on, `false` = red/off).
    Toggle(bool),
}

/// Exhaustive visible menu state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuStatus {
    /// Menu is closed.
    #[default]
    Closed,
    /// Menu is open with a selected category and live preview.
    Open {
        /// Selected settings category.
        category: MenuCategory,
        /// Live preview to render for this category.
        preview: MenuPreview,
    },
}

/// Result of one menu update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MenuOutcome {
    /// Current menu state, display value, and live preview.
    pub status: MenuStatus,
    /// Whether persistent settings changed on this update.
    pub dirty: bool,
    /// Optional sound or interaction feedback.
    pub feedback: Option<MenuFeedback>,
}

/// Map single-pad stationary contact to an adjustment direction (`Both` behaves like `None`).
const fn pad_to_dir(pads: FootpadState) -> AdjustDir {
    match pads {
        FootpadState::Right => AdjustDir::Up,
        FootpadState::Left => AdjustDir::Down,
        FootpadState::None | FootpadState::Both => AdjustDir::None,
    }
}

/// Combine button-only and footpad adjustment inputs (button input takes priority).
const fn effective_dir(button: AdjustDir, pads: FootpadState) -> AdjustDir {
    match button {
        AdjustDir::Up | AdjustDir::Down => button,
        AdjustDir::None => pad_to_dir(pads),
    }
}

const fn clamp_percent(raw: u8) -> Percent {
    let bounded = if raw > 100 { 100 } else { raw };
    match Percent::try_new(bounded) {
        Some(p) => p,
        None => Percent::MAX,
    }
}

#[cfg(test)]
const fn bool_percent(enabled: bool) -> Percent {
    if enabled { Percent::MAX } else { PERCENT_ZERO }
}

#[cfg(test)]
const fn hue_to_percent(hue: u8) -> Percent {
    // `(hue * 101) >> 8` maps `0..=255` monotonically onto `0..=100` without division or casts.
    let scaled = u16::from_le_bytes([hue, 0]).wrapping_mul(101) >> 8;
    clamp_percent(scaled.to_le_bytes()[0])
}

const fn step_percent(current: Percent, increment: bool, step: u8) -> Percent {
    let level = current.get();
    let next = if increment {
        level.saturating_add(step)
    } else {
        level.saturating_sub(step)
    };
    clamp_percent(next)
}

/// Compact local configuration menu; preferences remain in their validated types.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettingsMenu {
    open: bool,
    category: MenuCategory,
    idle_ms: u16,
    flash_ms: u16,
    hold_ms: u16,
    last_dir: AdjustDir,
    enter_pending: bool,
}

impl SettingsMenu {
    /// Create a closed menu at the first category.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            open: false,
            category: MenuCategory::HeadlightPreset,
            idle_ms: 0,
            flash_ms: 0,
            hold_ms: 0,
            last_dir: AdjustDir::None,
            enter_pending: false,
        }
    }

    /// Return whether the menu is currently open.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.open
    }

    /// Open the menu at the first category using the current stationary pad state.
    ///
    /// Returns [`MenuFeedback::Enter`] and also latches it for the first [`Self::update`]
    /// call so callers invoking `open()` followed by `update()` never drop the enter cue.
    pub fn open(&mut self, pads: FootpadState) -> MenuFeedback {
        self.open = true;
        self.category = MenuCategory::HeadlightPreset;
        self.idle_ms = 0;
        self.flash_ms = CATEGORY_FLASH_MS;
        self.hold_ms = 0;
        self.last_dir = pad_to_dir(pads);
        self.enter_pending = true;
        MenuFeedback::Enter
    }

    /// Close the menu immediately.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Update menu state and mutate validated persistent preferences directly.
    pub fn update(&mut self, prefs: &mut Preferences, input: MenuInput) -> MenuOutcome {
        let Some(pads) = input.stationary_pads else {
            let was_open = self.open;
            self.open = false;
            return MenuOutcome {
                status: MenuStatus::Closed,
                dirty: false,
                feedback: if was_open {
                    Some(MenuFeedback::Exit)
                } else {
                    None
                },
            };
        };

        if !self.open {
            if input.next_category {
                let _ = self.open(pads);
                self.enter_pending = false;
                return self.outcome(false, Some(MenuFeedback::Enter), prefs);
            }
            return MenuOutcome::default();
        }

        if input.exit_requested {
            self.open = false;
            return MenuOutcome {
                status: MenuStatus::Closed,
                dirty: false,
                feedback: Some(MenuFeedback::Exit),
            };
        }

        let enter_pending = self.enter_pending;
        self.enter_pending = false;
        let mut feedback = if enter_pending {
            Some(MenuFeedback::Enter)
        } else {
            None
        };
        let mut dirty = false;
        let mut switched = false;

        match (input.next_category, input.prev_category) {
            (true, false) => {
                self.category = self.category.next();
                switched = true;
            }
            (false, true) => {
                self.category = self.category.prev();
                switched = true;
            }
            (true, true) | (false, false) => {}
        }

        if switched {
            feedback = Some(MenuFeedback::Confirm);
            self.idle_ms = 0;
            self.hold_ms = 0;
            self.flash_ms = CATEGORY_FLASH_MS;
        } else if !enter_pending {
            self.flash_ms = self.flash_ms.saturating_sub(input.dt_ms);
        }

        let dir = effective_dir(input.button_adjust, pads);
        match dir {
            AdjustDir::Up | AdjustDir::Down => {
                let increment = match dir {
                    AdjustDir::Up => true,
                    AdjustDir::Down | AdjustDir::None => false,
                };
                let trigger = if dir != self.last_dir {
                    self.hold_ms = 0;
                    true
                } else {
                    self.hold_ms = self.hold_ms.saturating_add(input.dt_ms);
                    match self.category.repeat_interval_ms() {
                        Some(interval) if self.hold_ms >= interval => {
                            self.hold_ms = 0;
                            true
                        }
                        Some(_) | None => false,
                    }
                };
                self.last_dir = dir;
                self.idle_ms = 0;
                if trigger {
                    dirty = adjust(prefs, self.category, increment);
                    self.flash_ms = 0;
                    feedback = Some(MenuFeedback::Tick);
                }
            }
            AdjustDir::None => {
                self.last_dir = AdjustDir::None;
                self.hold_ms = 0;
                if !switched && !enter_pending {
                    self.idle_ms = self.idle_ms.saturating_add(input.dt_ms);
                    if self.idle_ms >= MENU_TIMEOUT_MS {
                        self.open = false;
                        return MenuOutcome {
                            status: MenuStatus::Closed,
                            dirty,
                            feedback: Some(MenuFeedback::Exit),
                        };
                    }
                }
            }
        }

        self.outcome(dirty, feedback, prefs)
    }

    fn outcome(
        &self,
        dirty: bool,
        feedback: Option<MenuFeedback>,
        prefs: &Preferences,
    ) -> MenuOutcome {
        let status = if self.open {
            MenuStatus::Open {
                category: self.category,
                preview: preview(prefs, self.category, self.flash_ms),
            }
        } else {
            MenuStatus::Closed
        };
        MenuOutcome {
            status,
            dirty,
            feedback,
        }
    }
}

fn preview(p: &Preferences, c: MenuCategory, flash_ms: u16) -> MenuPreview {
    if flash_ms > 0 {
        return MenuPreview::CategoryFlash { category: c };
    }
    if let Some(slot) = c.anim_slot() {
        return MenuPreview::Animation(p.animation(slot));
    }
    match c {
        MenuCategory::HeadlightPreset => MenuPreview::HeadlightLevel(p.headlight_preset.percent()),
        MenuCategory::HeadlightBrightness => MenuPreview::HeadlightLevel(p.headlight_brightness),
        MenuCategory::StatusBrightness => MenuPreview::StatusBrightness(p.status_brightness),
        MenuCategory::PersonalColor => MenuPreview::PersonalColor(p.personal_color_hue),
        MenuCategory::DutyAlerts => MenuPreview::Toggle(p.enable_duty_alerts),
        MenuCategory::IdleTimeout => MenuPreview::Toggle(p.idle_timeout_enabled),
        MenuCategory::EnableBeep => MenuPreview::Toggle(p.enable_beep),
        MenuCategory::EnableStatusLeds => MenuPreview::Toggle(p.enable_status_leds),
        MenuCategory::BootAnim
        | MenuCategory::IdleAnim
        | MenuCategory::RideAnim
        | MenuCategory::DozeAnim
        | MenuCategory::ShutdownAnim => MenuPreview::Animation(Effect::Off),
    }
}

#[cfg(test)]
#[allow(dead_code)]
fn value(p: &Preferences, c: MenuCategory) -> Percent {
    if let Some(slot) = c.anim_slot() {
        return clamp_percent(p.animation(slot).id());
    }
    match c {
        MenuCategory::HeadlightPreset => p.headlight_preset.percent(),
        MenuCategory::HeadlightBrightness => p.headlight_brightness,
        MenuCategory::StatusBrightness => p.status_brightness,
        MenuCategory::PersonalColor => hue_to_percent(p.personal_color_hue),
        MenuCategory::DutyAlerts => bool_percent(p.enable_duty_alerts),
        MenuCategory::IdleTimeout => bool_percent(p.idle_timeout_enabled),
        MenuCategory::EnableBeep => bool_percent(p.enable_beep),
        MenuCategory::EnableStatusLeds => bool_percent(p.enable_status_leds),
        MenuCategory::BootAnim
        | MenuCategory::IdleAnim
        | MenuCategory::RideAnim
        | MenuCategory::DozeAnim
        | MenuCategory::ShutdownAnim => PERCENT_ZERO,
    }
}

/// Apply one adjustment step and return whether persistent state actually changed.
fn adjust(p: &mut Preferences, c: MenuCategory, increment: bool) -> bool {
    if let Some(slot) = c.anim_slot() {
        let current = p.animation(slot);
        let next = if increment {
            current.next()
        } else {
            current.prev()
        };
        p.set_animation(slot, next);
        return next != current;
    }
    match c {
        MenuCategory::HeadlightPreset => {
            let prev = p.headlight_preset;
            let next = if increment { prev.next() } else { prev.prev() };
            p.headlight_preset = next;
            next != prev
        }
        MenuCategory::HeadlightBrightness => {
            let prev = p.headlight_brightness;
            let next = step_percent(prev, increment, BRIGHTNESS_STEP);
            p.headlight_brightness = next;
            next != prev
        }
        MenuCategory::StatusBrightness => {
            let prev = p.status_brightness;
            let next = step_percent(prev, increment, BRIGHTNESS_STEP);
            p.status_brightness = next;
            next != prev
        }
        MenuCategory::PersonalColor => {
            p.personal_color_hue =
                p.personal_color_hue
                    .wrapping_add(if increment { HUE_STEP } else { HUE_NEG_STEP });
            true
        }
        MenuCategory::DutyAlerts
        | MenuCategory::IdleTimeout
        | MenuCategory::EnableBeep
        | MenuCategory::EnableStatusLeds => {
            let flag = match c {
                MenuCategory::DutyAlerts => &mut p.enable_duty_alerts,
                MenuCategory::IdleTimeout => &mut p.idle_timeout_enabled,
                MenuCategory::EnableBeep => &mut p.enable_beep,
                _ => &mut p.enable_status_leds,
            };
            *flag = !*flag;
            true
        }
        MenuCategory::BootAnim
        | MenuCategory::IdleAnim
        | MenuCategory::RideAnim
        | MenuCategory::DozeAnim
        | MenuCategory::ShutdownAnim => false,
    }
}
