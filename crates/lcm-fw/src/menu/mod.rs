//! Parked-only settings menu driven by button gestures and stationary footpads.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use lcm_core::{FootpadState, Percent, anim::Effect, prefs::Preferences};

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
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuCategory {
    /// Adjust headlight brightness in 5% steps (unified with headlight presets).
    #[default]
    HeadlightBrightness = 0,
    /// Adjust status LED brightness in 5% steps.
    StatusBrightness = 1,
    /// Cycle the boot animation.
    BootAnim = 2,
    /// Cycle the idle animation.
    IdleAnim = 3,
    /// Cycle the riding animation.
    RideAnim = 4,
    /// Cycle the doze animation.
    DozeAnim = 5,
    /// Cycle the shutdown animation.
    ShutdownAnim = 6,
    /// Sweep the personal color hue by +8/-8.
    PersonalColor = 7,
    /// Enable or disable duty alerts.
    DutyAlerts = 8,
    /// Enable or disable idle shutdown timeout.
    IdleTimeout = 9,
    /// Enable or disable audible buzzer feedback.
    EnableBeep = 10,
    /// Enable or disable the status LED strip.
    EnableStatusLeds = 11,
}

impl MenuCategory {
    /// Total number of menu categories.
    pub const COUNT: u8 = 12;

    /// Stable 0-based category index used by the status-bar menu renderer.
    #[must_use]
    pub const fn index(self) -> u8 {
        match self {
            Self::HeadlightBrightness => 0,
            Self::StatusBrightness => 1,
            Self::BootAnim => 2,
            Self::IdleAnim => 3,
            Self::RideAnim => 4,
            Self::DozeAnim => 5,
            Self::ShutdownAnim => 6,
            Self::PersonalColor => 7,
            Self::DutyAlerts => 8,
            Self::IdleTimeout => 9,
            Self::EnableBeep => 10,
            Self::EnableStatusLeds => 11,
        }
    }

    const ALL: [Self; 12] = [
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
            Self::HeadlightBrightness
        }
    }

    const fn step(self, forward: bool) -> Self {
        let idx = self.index();
        let next_idx = if forward {
            if idx >= Self::COUNT - 1 { 0 } else { idx + 1 }
        } else if idx == 0 {
            Self::COUNT - 1
        } else {
            idx - 1
        };
        Self::from_index(next_idx)
    }

    /// Advance to the next category, wrapping after [`Self::EnableStatusLeds`].
    #[must_use]
    pub const fn next(self) -> Self {
        self.step(true)
    }

    /// Step back to the previous category, wrapping before [`Self::HeadlightBrightness`].
    #[must_use]
    pub const fn prev(self) -> Self {
        self.step(false)
    }

    const fn repeat_interval_ms(self) -> Option<u16> {
        let idx = self.index();
        if idx <= 1 || idx == 7 {
            Some(CONTINUOUS_REPEAT_MS)
        } else if idx <= 6 {
            Some(ANIM_REPEAT_MS)
        } else {
            None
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
            category: MenuCategory::HeadlightBrightness,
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

    /// Return the current visible menu status and live preview derived from `prefs`.
    ///
    /// Single source of truth so callers never need to cache a separate `MenuStatus`.
    #[inline(never)]
    #[must_use]
    pub fn status(&self, prefs: &Preferences) -> MenuStatus {
        if self.open {
            MenuStatus::Open {
                category: self.category,
                preview: preview(prefs, self.category, self.flash_ms),
            }
        } else {
            MenuStatus::Closed
        }
    }

    /// Open the menu at the first category using the current stationary pad state.
    ///
    /// Returns [`MenuFeedback::Enter`] and also latches it for the first [`Self::update`]
    /// call so callers invoking `open()` followed by `update()` never drop the enter cue.
    pub fn open(&mut self, pads: FootpadState) -> MenuFeedback {
        self.open = true;
        self.category = MenuCategory::HeadlightBrightness;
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

    fn exit_outcome(&mut self) -> MenuOutcome {
        self.open = false;
        MenuOutcome {
            status: MenuStatus::Closed,
            dirty: false,
            feedback: Some(MenuFeedback::Exit),
        }
    }

    /// Update menu state and mutate validated persistent preferences directly.
    #[inline(never)]
    pub fn update(&mut self, prefs: &mut Preferences, input: MenuInput) -> MenuOutcome {
        if !self.open {
            return MenuOutcome::default();
        }
        let Some(pads) = input.stationary_pads else {
            return self.exit_outcome();
        };
        if input.exit_requested {
            return self.exit_outcome();
        }

        let enter_pending = self.enter_pending;
        self.enter_pending = false;
        let mut feedback = if enter_pending {
            Some(MenuFeedback::Enter)
        } else {
            None
        };
        let mut dirty = false;
        let switched = input.next_category != input.prev_category;
        if switched {
            self.category = self.category.step(input.next_category);
            feedback = Some(MenuFeedback::Confirm);
            self.idle_ms = 0;
            self.hold_ms = 0;
            self.flash_ms = CATEGORY_FLASH_MS;
        } else if !enter_pending {
            self.flash_ms = self.flash_ms.saturating_sub(input.dt_ms);
        }

        let dir = effective_dir(input.button_adjust, pads);
        let prev_dir = self.last_dir;
        self.last_dir = dir;
        if dir == AdjustDir::None {
            self.hold_ms = 0;
            if !switched && !enter_pending {
                self.idle_ms = self.idle_ms.saturating_add(input.dt_ms);
                if self.idle_ms >= MENU_TIMEOUT_MS {
                    return self.exit_outcome();
                }
            }
        } else {
            self.idle_ms = 0;
            let trigger = if dir != prev_dir {
                self.hold_ms = 0;
                true
            } else {
                self.hold_ms = self.hold_ms.saturating_add(input.dt_ms);
                if let Some(interval) = self.category.repeat_interval_ms()
                    && self.hold_ms >= interval
                {
                    self.hold_ms = 0;
                    true
                } else {
                    false
                }
            };
            if trigger {
                dirty = adjust(prefs, self.category, dir == AdjustDir::Up);
                self.flash_ms = 0;
                feedback = Some(MenuFeedback::Tick);
            }
        }

        MenuOutcome {
            status: self.status(prefs),
            dirty,
            feedback,
        }
    }
}

enum FieldMut<'a> {
    Brightness(&'a mut Percent),
    Anim(&'a mut Effect),
    Hue(&'a mut u8),
    Bool(&'a mut bool),
}

/// Resolve a menu category to the backing mutable field in `Preferences`.
///
/// Single source of truth shared by both [`adjust`] and [`preview`] so neither
/// function carries its own 12-way `MenuCategory` switch.
#[inline(never)]
fn resolve_mut(p: &mut Preferences, c: MenuCategory) -> FieldMut<'_> {
    let anim_off = usize::from(c.index().wrapping_sub(2));
    if anim_off < p.animations.len() {
        // Disjoint field borrow: only `p.animations` is borrowed in `Some`.
        if let Some(slot) = p.animations.get_mut(anim_off) {
            FieldMut::Anim(slot)
        } else {
            FieldMut::Hue(&mut p.personal_color_hue)
        }
    } else {
        match c {
            MenuCategory::HeadlightBrightness => FieldMut::Brightness(&mut p.headlight_brightness),
            MenuCategory::StatusBrightness => FieldMut::Brightness(&mut p.status_brightness),
            MenuCategory::DutyAlerts => FieldMut::Bool(&mut p.enable_duty_alerts),
            MenuCategory::IdleTimeout => FieldMut::Bool(&mut p.idle_timeout_enabled),
            MenuCategory::EnableBeep => FieldMut::Bool(&mut p.enable_beep),
            MenuCategory::EnableStatusLeds => FieldMut::Bool(&mut p.enable_status_leds),
            // `BootAnim..=ShutdownAnim` (`idx` 2..=6) are handled by the `if` branch above.
            MenuCategory::PersonalColor
            | MenuCategory::BootAnim
            | MenuCategory::IdleAnim
            | MenuCategory::RideAnim
            | MenuCategory::DozeAnim
            | MenuCategory::ShutdownAnim => FieldMut::Hue(&mut p.personal_color_hue),
        }
    }
}

fn preview(p: &Preferences, c: MenuCategory, flash_ms: u16) -> MenuPreview {
    if flash_ms > 0 {
        return MenuPreview::CategoryFlash { category: c };
    }
    let mut copy = *p;
    match resolve_mut(&mut copy, c) {
        FieldMut::Brightness(v) => {
            if c == MenuCategory::HeadlightBrightness {
                MenuPreview::HeadlightLevel(*v)
            } else {
                MenuPreview::StatusBrightness(*v)
            }
        }
        FieldMut::Anim(v) => MenuPreview::Animation(*v),
        FieldMut::Hue(v) => MenuPreview::PersonalColor(*v),
        FieldMut::Bool(v) => MenuPreview::Toggle(*v),
    }
}

#[cfg(test)]
#[allow(dead_code)]
fn value(p: &Preferences, c: MenuCategory) -> Percent {
    let mut copy = *p;
    match resolve_mut(&mut copy, c) {
        FieldMut::Brightness(v) => *v,
        FieldMut::Anim(v) => clamp_percent(v.id()),
        FieldMut::Hue(v) => hue_to_percent(*v),
        FieldMut::Bool(v) => bool_percent(*v),
    }
}

/// Apply one adjustment step and return whether persistent state actually changed.
fn adjust(p: &mut Preferences, c: MenuCategory, increment: bool) -> bool {
    match resolve_mut(p, c) {
        FieldMut::Brightness(slot) => {
            let prev = *slot;
            *slot = step_percent(prev, increment, BRIGHTNESS_STEP);
            *slot != prev
        }
        FieldMut::Anim(slot) => {
            let prev = *slot;
            *slot = if increment { prev.next() } else { prev.prev() };
            *slot != prev
        }
        FieldMut::Hue(slot) => {
            *slot = slot.wrapping_add(if increment { HUE_STEP } else { HUE_NEG_STEP });
            true
        }
        FieldMut::Bool(slot) => {
            *slot = !*slot;
            true
        }
    }
}
