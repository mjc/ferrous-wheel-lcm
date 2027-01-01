//! Debounced power button and parked shortcuts.
#![forbid(unsafe_code)]

use core::num::NonZeroU8;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Button {
    timer_ms: u16,
    bounce: u8,
    run: Option<ClickCount>,
    state: ButtonState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonState {
    Released,
    Pressed,
    BootDisarmed,
}

/// Non-zero click count in `1..=MAX_CLICK_RUN`, niche-packed into 1 byte inside `Option`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClickCount(NonZeroU8);

impl ClickCount {
    const ONE: Self = match NonZeroU8::new(1) {
        Some(v) => Self(v),
        #[expect(clippy::unreachable, reason = "1 is statically non-zero")]
        None => unreachable!(),
    };
    const THREE: Self = match NonZeroU8::new(MAX_CLICK_RUN) {
        Some(v) => Self(v),
        #[expect(
            clippy::unreachable,
            reason = "MAX_CLICK_RUN (3) is statically non-zero"
        )]
        None => unreachable!(),
    };

    #[inline(always)]
    const fn get(self) -> u8 {
        self.0.get()
    }

    #[inline(always)]
    const fn next_after(current: Option<Self>) -> Self {
        let prev = match current {
            Some(count) => count.get(),
            None => 0,
        };
        let next = if prev >= MAX_CLICK_RUN {
            MAX_CLICK_RUN
        } else {
            prev + 1
        };
        match NonZeroU8::new(next) {
            Some(v) => Self(v),
            None => Self::ONE,
        }
    }
}

const _: () = assert!(core::mem::size_of::<Button>() == 6);
const _: () = assert!(core::mem::size_of::<Option<ClickCount>>() == 1);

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
            run: None,
            state: ButtonState::BootDisarmed,
        }
    }

    /// Clear any in-progress multi-click chain so the next click starts at `1`.
    #[inline(always)]
    pub fn reset_chain(&mut self) {
        self.run = None;
    }

    pub(crate) const fn has_clicks(&self) -> bool {
        self.run.is_some()
    }

    /// Commit a shortcut only once a longer one is impossible. In the menu
    /// each release stands alone, even immediately after the entry click.
    pub(crate) fn take_action(&mut self, in_menu: bool) -> Option<ButtonAction> {
        let (ButtonState::Released, Some(run)) = (self.state, self.run) else {
            return None;
        };
        let action = if in_menu {
            ButtonAction::NextSetting
        } else if run == ClickCount::THREE {
            ButtonAction::OpenMenu
        } else if self.timer_ms < INTER_CLICK_MS {
            return None;
        } else if run == ClickCount::ONE {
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
        let down = match self.state {
            ButtonState::BootDisarmed | ButtonState::Pressed => true,
            ButtonState::Released => false,
        };
        if raw_pressed == down {
            self.bounce = 0;
            return ButtonSample {
                pressed: down,
                click: 0,
            };
        }
        self.bounce = self.bounce.wrapping_add(1);
        if self.bounce < debounce_ticks {
            return ButtonSample {
                pressed: down,
                click: 0,
            };
        }
        self.bounce = 0;
        let elapsed = core::mem::take(&mut self.timer_ms);
        let click = if raw_pressed {
            if elapsed > INTER_CLICK_MS {
                self.run = None;
            }
            self.state = ButtonState::Pressed;
            0
        } else {
            self.state = ButtonState::Released;
            if elapsed >= HOLD_MS {
                self.run = None;
                0
            } else {
                let next = ClickCount::next_after(self.run);
                self.run = Some(next);
                next.get()
            }
        };
        ButtonSample {
            pressed: raw_pressed,
            click,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use proptest::prelude::*;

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

    struct ButtonModel {
        down: bool,
        timer_ms: u16,
        bounce: u8,
        run: u8,
        dt_ms: u16,
        debounce_ticks: u8,
        seen_release: bool,
        seen_press_after_release: bool,
    }

    impl ButtonModel {
        fn new(dt_ms: u16, debounce_ticks: u8) -> Self {
            Self {
                down: true,
                timer_ms: HOLD_MS,
                bounce: 0,
                run: 0,
                dt_ms,
                debounce_ticks,
                seen_release: false,
                seen_press_after_release: false,
            }
        }

        fn reset_chain(&mut self) {
            self.run = 0;
        }

        fn take_action(&mut self, in_menu: bool) -> Option<ButtonAction> {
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
            self.run = 0;
            Some(action)
        }

        fn sample(&mut self, raw: bool) -> ButtonSample {
            self.timer_ms = self.timer_ms.saturating_add(self.dt_ms);
            if raw == self.down {
                self.bounce = 0;
                return ButtonSample {
                    pressed: self.down,
                    click: 0,
                };
            }
            self.bounce = self.bounce.wrapping_add(1);
            if self.bounce < self.debounce_ticks {
                return ButtonSample {
                    pressed: self.down,
                    click: 0,
                };
            }
            self.bounce = 0;
            self.down = raw;
            let elapsed = core::mem::take(&mut self.timer_ms);
            if raw {
                if self.seen_release {
                    self.seen_press_after_release = true;
                }
                if elapsed > INTER_CLICK_MS {
                    self.run = 0;
                }
                return ButtonSample {
                    pressed: true,
                    click: 0,
                };
            }
            self.seen_release = true;
            let click = if elapsed >= HOLD_MS {
                self.run = 0;
                0
            } else {
                self.run = (self.run + 1).min(MAX_CLICK_RUN);
                self.run
            };
            ButtonSample {
                pressed: false,
                click,
            }
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum ButtonOp {
        Feed { raw: bool, ticks: u16 },
        ResetChain,
        TakeAction { in_menu: bool },
    }

    fn button_op_strategy() -> impl Strategy<Value = ButtonOp> {
        prop_oneof![
            6 => (
                any::<bool>(),
                prop_oneof![
                    3 => 1u16..=u16::from(DEBOUNCE_MS) + 2,
                    2 => 10u16..=80,
                    1 => (INTER_CLICK_MS - 2)..=(INTER_CLICK_MS + 2),
                    1 => (HOLD_MS - 2)..=(HOLD_MS + 2),
                ],
            ).prop_map(|(raw, ticks)| ButtonOp::Feed { raw, ticks }),
            1 => Just(ButtonOp::ResetChain),
            2 => any::<bool>().prop_map(|in_menu| ButtonOp::TakeAction { in_menu }),
        ]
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

    proptest! {
        #[test]
        fn button_1ms_matches_reference_model_and_safety_invariants(
            ops in prop::collection::vec(button_op_strategy(), 0..=40),
        ) {
            let mut dut = Button::new();
            let mut model = ButtonModel::new(1, DEBOUNCE_MS);

            for op in ops {
                match op {
                    ButtonOp::Feed { raw, ticks } => {
                        for _ in 0..ticks {
                            let prev_pressed = model.down;
                            let prev_armed_press = model.seen_press_after_release;
                            let got = dut.sample_ms(raw);
                            let exp = model.sample(raw);
                            prop_assert_eq!(got, exp);
                            prop_assert!(got.click <= MAX_CLICK_RUN);
                            if got.click != 0 {
                                // Never emits a click before a full release + fresh press.
                                prop_assert!(prev_armed_press);
                                // Only emits on the falling edge of the debounced level.
                                prop_assert!(prev_pressed && !got.pressed);
                            }
                        }
                    }
                    ButtonOp::ResetChain => {
                        dut.reset_chain();
                        model.reset_chain();
                    }
                    ButtonOp::TakeAction { in_menu } => {
                        let got = dut.take_action(in_menu);
                        let exp = model.take_action(in_menu);
                        prop_assert_eq!(got, exp);
                        if got.is_some() {
                            // Double-take never fires twice for the same release.
                            prop_assert_eq!(dut.take_action(in_menu), None);
                            prop_assert_eq!(model.take_action(in_menu), None);
                        }
                    }
                }
            }
        }

        #[test]
        fn glitches_shorter_than_debounce_never_flip_state(
            start_released in any::<bool>(),
            glitches in prop::collection::vec(
                (1u16..u16::from(DEBOUNCE_MS), 1u16..=20),
                1..=16,
            ),
        ) {
            let mut b = Button::new();
            let steady = !start_released;
            if start_released {
                arm_ms(&mut b);
            }
            for (glitch_len, stable_len) in glitches {
                for _ in 0..glitch_len {
                    let s = b.sample_ms(!steady);
                    prop_assert_eq!(s.pressed, steady);
                    prop_assert_eq!(s.click, 0);
                }
                for _ in 0..stable_len {
                    let s = b.sample_ms(steady);
                    prop_assert_eq!(s.pressed, steady);
                    prop_assert_eq!(s.click, 0);
                }
            }
        }

        #[test]
        fn click_chains_holds_and_shortcuts_obey_timing_bounds(
            clicks in 1u8..=5,
            holds in prop::collection::vec(u16::from(DEBOUNCE_MS)..HOLD_MS, 5..=5),
            gaps in prop::collection::vec(0u16..=(INTER_CLICK_MS - u16::from(DEBOUNCE_MS)), 4..=4),
            post_hold in HOLD_MS..=(HOLD_MS + 300),
            timeout_extra in 1u16..=100,
        ) {
            let mut b = Button::new();
            arm_ms(&mut b);

            let mut last = 0u8;
            for i in 0..usize::from(clicks) {
                if i > 0 {
                    prop_assert_eq!(feed_ms(&mut b, false, gaps[i - 1]), 0);
                }
                let got = click_ms(&mut b, holds[i]);
                let expected = (u8::try_from(i).unwrap() + 1).min(MAX_CLICK_RUN);
                prop_assert_eq!(got, expected);
                last = got;
            }

            // 3x opens menu immediately; 1x/2x wait for INTER_CLICK_MS.
            if last == MAX_CLICK_RUN {
                prop_assert_eq!(b.take_action(false), Some(ButtonAction::OpenMenu));
                prop_assert_eq!(b.take_action(false), None);
            } else {
                prop_assert_eq!(b.take_action(false), None);
                feed_ms(&mut b, false, INTER_CLICK_MS - 1);
                prop_assert_eq!(b.take_action(false), None);
                feed_ms(&mut b, false, 1);
                let expected_action = if last == 1 {
                    ButtonAction::ToggleLights
                } else {
                    ButtonAction::ToggleSound
                };
                prop_assert_eq!(b.take_action(false), Some(expected_action));
                prop_assert_eq!(b.take_action(false), None);
            }

            // In menu mode, every click fires NextSetting immediately with no wait.
            prop_assert_eq!(click_ms(&mut b, holds[0]), 1);
            prop_assert_eq!(b.take_action(true), Some(ButtonAction::NextSetting));
            prop_assert_eq!(b.take_action(true), None);

            // A hold >= HOLD_MS emits 0 and resets any active chain.
            prop_assert_eq!(click_ms(&mut b, holds[0]), 1);
            prop_assert_eq!(feed_ms(&mut b, false, 20), 0);
            prop_assert_eq!(click_ms(&mut b, post_hold), 0);
            prop_assert_eq!(feed_ms(&mut b, false, 20), 0);
            prop_assert_eq!(click_ms(&mut b, holds[0]), 1);

            // Waiting strictly past INTER_CLICK_MS resets the chain to 1.
            prop_assert_eq!(feed_ms(&mut b, false, INTER_CLICK_MS + timeout_extra), 0);
            prop_assert_eq!(click_ms(&mut b, holds[0]), 1);
        }

        #[test]
        fn legacy_76ms_sampling_matches_reference_model(
            samples in prop::collection::vec(any::<bool>(), 0..=80),
        ) {
            let mut dut = Button::new();
            let [lo, hi, ..] = IDLE_TICK_MS.to_le_bytes();
            let mut model = ButtonModel::new(u16::from_le_bytes([lo, hi]), 1);

            for raw in samples {
                let got = dut.sample(raw);
                let exp = model.sample(raw);
                prop_assert_eq!(got, exp);
            }
        }
    }
}
