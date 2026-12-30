//! Debounced power button and parked shortcuts.
#![forbid(unsafe_code)]

#[cfg(not(target_os = "none"))]
use crate::power::IDLE_TICK_MS;

/// Consecutive identical 1 ms samples required before the debounced button state flips.
pub const DEBOUNCE_MS: u8 = 5;
/// Maximum released gap (in ms) between chained clicks (`1x -> 2x -> 3x`).
pub const INTER_CLICK_MS: u16 = 380;
/// Press duration (in ms) above which release is treated as a hold rather than a click.
pub const HOLD_MS: u16 = 500;
/// Three clicks complete the longest shortcut.
pub const MAX_CLICK_RUN: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonAction {
    ToggleLights,
    ToggleSound,
    OpenMenu,
    NextSetting,
}

/// Result of one button sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ButtonSample {
    /// Debounced button level (`true` while pressed).
    pub pressed: bool,
    /// Immediate 1-based click-chain index emitted on release (`0` when no click completed).
    pub click: u8,
}

/// Compact 6-byte debounced button recognizer emitting clicks immediately on release.
///
/// Boot initializes `down = true` and `timer_ms = HOLD_MS`, so a button held across
/// startup (or released without a prior press) can never emit a spurious click until
/// a full [`DEBOUNCE_MS`] release has been observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Button {
    timer_ms: u16,
    bounce: u8,
    run: u8,
    down: bool,
}

const _: () = assert!(core::mem::size_of::<Button>() == 6);

impl Default for Button {
    fn default() -> Self {
        Self::new()
    }
}

impl Button {
    /// Start disarmed until a full debounced release has been observed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            timer_ms: HOLD_MS,
            bounce: 0,
            run: 0,
            down: true,
        }
    }

    /// Clear any in-progress multi-click chain so the next click starts at `1`.
    #[inline(always)]
    pub fn reset_chain(&mut self) {
        self.run = 0;
    }

    /// Commit a shortcut only once a longer one is impossible. In the menu
    /// each release stands alone, even immediately after the entry click.
    pub(crate) fn take_action(&mut self, in_menu: bool) -> Option<ButtonAction> {
        if self.down || self.run == 0 {
            return None;
        }
        let action = if in_menu {
            ButtonAction::NextSetting
        } else if self.run == MAX_CLICK_RUN {
            ButtonAction::OpenMenu
        } else if self.timer_ms < INTER_CLICK_MS {
            return None;
        } else if self.run == 1 {
            ButtonAction::ToggleLights
        } else {
            ButtonAction::ToggleSound
        };
        self.reset_chain();
        Some(action)
    }

    /// Sample the normalized active-low button (`true` = pressed) at 1 kHz (1 ms cadence).
    pub fn sample_ms(&mut self, raw_pressed: bool) -> ButtonSample {
        self.step(raw_pressed, 1, DEBOUNCE_MS)
    }

    /// Sample the normalized button once per host 76 ms foreground tick (`App::step`).
    #[cfg(not(target_os = "none"))]
    pub fn sample(&mut self, pressed: bool) -> ButtonSample {
        let [lo, hi, ..] = IDLE_TICK_MS.to_le_bytes();
        self.step(pressed, u16::from_le_bytes([lo, hi]), 1)
    }

    fn step(&mut self, raw_pressed: bool, dt_ms: u16, debounce_ticks: u8) -> ButtonSample {
        self.timer_ms = self.timer_ms.saturating_add(dt_ms);
        if raw_pressed == self.down {
            self.bounce = 0;
            return ButtonSample {
                pressed: self.down,
                click: 0,
            };
        }
        self.bounce = self.bounce.wrapping_add(1);
        if self.bounce < debounce_ticks {
            return ButtonSample {
                pressed: self.down,
                click: 0,
            };
        }
        self.bounce = 0;
        self.down = raw_pressed;
        let elapsed = core::mem::take(&mut self.timer_ms);
        if raw_pressed {
            if elapsed > INTER_CLICK_MS {
                self.run = 0;
            }
            return ButtonSample {
                pressed: true,
                click: 0,
            };
        }
        let click = if elapsed >= HOLD_MS {
            self.run = 0;
            0
        } else {
            let next = if self.run < MAX_CLICK_RUN {
                self.run + 1
            } else {
                MAX_CLICK_RUN
            };
            self.run = next;
            next
        };
        ButtonSample {
            pressed: false,
            click,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_ms(b: &mut Button, raw: bool, ms: u16) -> u8 {
        let mut click = 0;
        for _ in 0..ms {
            let s = b.sample_ms(raw);
            if s.click != 0 {
                assert_eq!(click, 0, "expected at most one click per press/release");
                click = s.click;
            }
        }
        click
    }

    fn arm_ms(b: &mut Button) {
        assert_eq!(feed_ms(b, false, u16::from(DEBOUNCE_MS)), 0);
    }

    fn click_ms(b: &mut Button, hold_ms: u16) -> u8 {
        assert_eq!(feed_ms(b, true, hold_ms), 0);
        feed_ms(b, false, u16::from(DEBOUNCE_MS))
    }

    #[test]
    fn boot_held_and_boot_released_never_emit_spurious_click() {
        let mut held = Button::new();
        assert_eq!(feed_ms(&mut held, true, 1_000), 0);
        assert_eq!(feed_ms(&mut held, false, 20), 0);
        assert_eq!(click_ms(&mut held, 40), 1);

        let mut released = Button::new();
        assert_eq!(feed_ms(&mut released, false, 2), 0);
        assert_eq!(feed_ms(&mut released, true, 3), 0);
        assert_eq!(feed_ms(&mut released, false, 20), 0);
        assert_eq!(click_ms(&mut released, 40), 1);
    }

    #[test]
    fn glitches_shorter_than_debounce_are_ignored() {
        let mut b = Button::new();
        arm_ms(&mut b);
        for _ in 0..5 {
            assert_eq!(feed_ms(&mut b, true, u16::from(DEBOUNCE_MS) - 1), 0);
            assert_eq!(feed_ms(&mut b, false, 10), 0);
        }
        // Short release glitch during a press does not emit early.
        assert_eq!(feed_ms(&mut b, true, 30), 0);
        assert_eq!(feed_ms(&mut b, false, u16::from(DEBOUNCE_MS) - 1), 0);
        assert_eq!(feed_ms(&mut b, true, 20), 0);
        assert_eq!(feed_ms(&mut b, false, u16::from(DEBOUNCE_MS)), 1);
    }

    #[test]
    fn clicks_fire_immediately_on_release_and_chain_within_window() {
        let mut b = Button::new();
        arm_ms(&mut b);
        for expected in 1..=MAX_CLICK_RUN {
            assert_eq!(click_ms(&mut b, 50), expected);
            assert_eq!(feed_ms(&mut b, false, 100), 0);
        }
        // Saturates at MAX_CLICK_RUN.
        assert_eq!(click_ms(&mut b, 50), MAX_CLICK_RUN);

        // Waiting past INTER_CLICK_MS starts a fresh 1x click.
        assert_eq!(feed_ms(&mut b, false, INTER_CLICK_MS + 10), 0);
        assert_eq!(click_ms(&mut b, 50), 1);
    }

    #[test]
    fn shortcuts_wait_for_the_last_possible_click_and_fire_once() {
        let mut b = Button::new();
        arm_ms(&mut b);
        for (count, action) in [
            (1, ButtonAction::ToggleLights),
            (2, ButtonAction::ToggleSound),
        ] {
            for n in 1..=count {
                assert_eq!(click_ms(&mut b, 40), n);
                assert_eq!(b.take_action(false), None);
            }
            feed_ms(&mut b, false, INTER_CLICK_MS - 1);
            assert_eq!(b.take_action(false), None);
            feed_ms(&mut b, false, 1);
            assert_eq!(b.take_action(false), Some(action));
            assert_eq!(b.take_action(false), None);
        }
    }

    #[test]
    fn hold_emits_no_click_and_resets_chain() {
        let mut b = Button::new();
        arm_ms(&mut b);
        assert_eq!(click_ms(&mut b, 40), 1);
        assert_eq!(feed_ms(&mut b, false, 50), 0);
        // Holding >= HOLD_MS emits 0 and breaks the chain.
        assert_eq!(click_ms(&mut b, HOLD_MS + 20), 0);
        assert_eq!(feed_ms(&mut b, false, 50), 0);
        assert_eq!(click_ms(&mut b, 40), 1);
    }

    #[test]
    fn legacy_76ms_host_sampling_chains_and_times_out() {
        let mut b = Button::new();
        assert_eq!(b.sample(true).click, 0);
        assert_eq!(b.sample(false).click, 0);
        assert_eq!(b.sample(true).click, 0);
        assert_eq!(b.sample(false).click, 1);
        assert_eq!(b.sample(true).click, 0);
        assert_eq!(b.sample(false).click, 2);
        // 6 * 76 ms = 456 ms > INTER_CLICK_MS resets chain.
        for _ in 0..6 {
            assert_eq!(b.sample(false).click, 0);
        }
        assert_eq!(b.sample(true).click, 0);
        assert_eq!(b.sample(false).click, 1);
    }
}
