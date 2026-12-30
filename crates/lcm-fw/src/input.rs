//! Shared power-button gesture recognition for local LCM controls.
#![forbid(unsafe_code)]

use core::num::NonZeroU8;
use core::time::Duration;

use crate::power::Frames;

/// Consecutive identical 1 ms samples required before the debounced button state flips.
pub const DEBOUNCE_MS: u8 = 5;
/// Gap after release (in ms) before a click sequence is finalized.
pub const INTER_CLICK_MS: u16 = 380;
/// Press duration (in ms) before entering a continuous hold.
pub const HOLD_MS: u16 = 500;
/// Gap before a click sequence is complete (legacy 76 ms cadence).
pub const INTER_CLICK_TICKS: u8 = Frames::nearest(Duration::from_millis(380)).short();
/// Time a button must stay pressed to become a long hold (legacy 76 ms cadence).
pub const LONG_HOLD_TICKS: u8 = Frames::nearest(Duration::from_millis(608)).short();

/// Local action recognized from a sequence of power-button samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureEvent {
    /// One short click: toggle headlights.
    SingleClick,
    /// Two short clicks: cycle the brightness preset and preview it.
    DoubleClick,
    /// Three short clicks: toggle buzzer mute.
    TripleClick,
    /// Four short clicks: enter or exit the parked settings menu.
    QuadClick,
    /// Five short clicks: request a parked factory reset.
    PentaClick,
    /// Six or more short clicks: unrecognized click sequence (ALCM Nack tone).
    UnknownClick,
    /// Button held for at least [`HOLD_MS`] with no prior clicks.
    Hold,
    /// One short click followed by a hold (ALCM config increase).
    ClickHold,
    /// Two short clicks followed by a hold (ALCM config decrease).
    DoubleClickHold,
}

/// Result of sampling the active-low button (already normalized to pressed=true).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureSample {
    /// Debounced button level (`true` while pressed).
    pub pressed: bool,
    /// `true` while currently in a continuous hold after the hold threshold.
    pub held: bool,
    /// Prior click count associated with an active hold (`0` = Hold, `1` = ClickHold, `2` = DoubleClickHold).
    pub held_clicks: u8,
    /// A completed click sequence or the one-shot hold-entry event.
    pub event: Option<GestureEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    WaitRelease { clear_ms: u8 },
    Idle,
    PendingClicks { clicks: NonZeroU8, gap_ms: u16 },
    Pressed { prior_clicks: u8, elapsed_ms: u16 },
    Held { held_clicks: u8 },
}

impl Default for State {
    fn default() -> Self {
        Self::WaitRelease { clear_ms: 0 }
    }
}

/// One shared click and hold state machine for all local button actions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureRecognizer {
    state: State,
    debounced_pressed: bool,
    debounce_count: u8,
}

impl GestureRecognizer {
    /// Start waiting for a release so a button held across boot cannot trigger.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::WaitRelease { clear_ms: 0 },
            debounced_pressed: false,
            debounce_count: 0,
        }
    }

    /// Sample the normalized raw button level at 1 kHz (1 ms cadence) with
    /// [`DEBOUNCE_MS`] debounce, [`INTER_CLICK_MS`] click gap, and [`HOLD_MS`] hold detection.
    #[inline(never)]
    pub fn sample_ms(&mut self, raw_pressed: bool) -> GestureSample {
        let prev_pressed = self.debounced_pressed;
        if raw_pressed == self.debounced_pressed {
            self.debounce_count = 0;
        } else {
            let next = self.debounce_count.saturating_add(1);
            if next >= DEBOUNCE_MS {
                self.debounced_pressed = raw_pressed;
                self.debounce_count = 0;
            } else {
                self.debounce_count = next;
            }
        }
        let pressed = self.debounced_pressed;
        if let State::WaitRelease { clear_ms } = self.state {
            if prev_pressed && !pressed {
                // Debouncer just confirmed DEBOUNCE_MS consecutive released samples.
                self.state = State::Idle;
            } else if !raw_pressed && !pressed {
                let next = clear_ms.saturating_add(1);
                if next >= DEBOUNCE_MS {
                    self.state = State::Idle;
                } else {
                    self.state = State::WaitRelease { clear_ms: next };
                }
            } else {
                self.state = State::WaitRelease { clear_ms: 0 };
            }
            return GestureSample {
                pressed,
                held: false,
                held_clicks: 0,
                event: None,
            };
        }
        self.step_debounced(pressed, INTER_CLICK_MS, HOLD_MS, true)
    }

    /// Sample the normalized button level once per legacy 76 ms foreground tick.
    pub fn sample(&mut self, pressed: bool) -> GestureSample {
        self.debounced_pressed = pressed;
        self.debounce_count = 0;
        if let State::WaitRelease { .. } = self.state {
            if !pressed {
                self.state = State::Idle;
            }
            return GestureSample {
                pressed,
                held: false,
                held_clicks: 0,
                event: None,
            };
        }
        self.step_debounced(
            pressed,
            u16::from(INTER_CLICK_TICKS),
            u16::from(LONG_HOLD_TICKS),
            false,
        )
    }

    fn step_debounced(
        &mut self,
        pressed: bool,
        inter_click: u16,
        hold: u16,
        emit_hold: bool,
    ) -> GestureSample {
        let mut event = None;
        match self.state {
            State::WaitRelease { .. } => {}
            State::Idle if pressed => {
                self.state = State::Pressed {
                    prior_clicks: 0,
                    elapsed_ms: 1,
                };
            }
            State::Idle => {}
            State::PendingClicks { clicks, .. } if pressed => {
                self.state = State::Pressed {
                    prior_clicks: clicks.get(),
                    elapsed_ms: 1,
                };
            }
            State::PendingClicks { clicks, gap_ms } => {
                let next = gap_ms.saturating_add(1);
                if next >= inter_click {
                    event = click_event(clicks.get());
                    self.state = State::Idle;
                } else {
                    self.state = State::PendingClicks {
                        clicks,
                        gap_ms: next,
                    };
                }
            }
            State::Pressed {
                prior_clicks,
                elapsed_ms,
            } => {
                if pressed {
                    let next = elapsed_ms.saturating_add(1);
                    if next >= hold {
                        let (hold_ev, held_clicks) = hold_event(prior_clicks);
                        self.state = State::Held { held_clicks };
                        if emit_hold {
                            event = Some(hold_ev);
                        }
                    } else {
                        self.state = State::Pressed {
                            prior_clicks,
                            elapsed_ms: next,
                        };
                    }
                } else {
                    let raw_clicks = prior_clicks.saturating_add(1).min(6);
                    let clicks = match NonZeroU8::new(raw_clicks) {
                        Some(n) => n,
                        None => NonZeroU8::MIN,
                    };
                    self.state = State::PendingClicks { clicks, gap_ms: 0 };
                }
            }
            State::Held { .. } => {
                if !pressed {
                    self.state = State::Idle;
                }
            }
        }
        let (held, held_clicks) = match self.state {
            State::Held { held_clicks } => (true, held_clicks),
            State::WaitRelease { .. }
            | State::Idle
            | State::PendingClicks { .. }
            | State::Pressed { .. } => (false, 0),
        };
        GestureSample {
            pressed,
            held,
            held_clicks,
            event,
        }
    }
}

const fn click_event(clicks: u8) -> Option<GestureEvent> {
    match clicks {
        0 => None,
        1 => Some(GestureEvent::SingleClick),
        2 => Some(GestureEvent::DoubleClick),
        3 => Some(GestureEvent::TripleClick),
        4 => Some(GestureEvent::QuadClick),
        5 => Some(GestureEvent::PentaClick),
        _ => Some(GestureEvent::UnknownClick),
    }
}

const fn hold_event(prior_clicks: u8) -> (GestureEvent, u8) {
    match prior_clicks {
        0 => (GestureEvent::Hold, 0),
        1 => (GestureEvent::ClickHold, 1),
        2 => (GestureEvent::DoubleClickHold, 2),
        _ => (GestureEvent::Hold, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(g: &mut GestureRecognizer) {
        let _ = g.sample(true);
        let _ = g.sample(false);
    }
    fn finish(g: &mut GestureRecognizer) -> Option<GestureEvent> {
        let mut result = None;
        for _ in 0..INTER_CLICK_TICKS {
            result = g.sample(false).event.or(result);
        }
        result
    }
    fn feed_ms(g: &mut GestureRecognizer, raw_pressed: bool, ms: u16) -> GestureSample {
        let mut last = GestureSample::default();
        for _ in 0..ms {
            last = g.sample_ms(raw_pressed);
        }
        last
    }
    fn arm_ms(g: &mut GestureRecognizer) {
        let _ = feed_ms(g, false, u16::from(DEBOUNCE_MS));
    }
    fn press_and_release_ms(g: &mut GestureRecognizer, hold_ms: u16) {
        let _ = feed_ms(g, true, hold_ms);
        let _ = feed_ms(g, false, u16::from(DEBOUNCE_MS));
    }
    fn finish_ms(g: &mut GestureRecognizer) -> Option<GestureEvent> {
        for _ in 1..INTER_CLICK_MS {
            assert_eq!(g.sample_ms(false).event, None);
        }
        g.sample_ms(false).event
    }

    #[test]
    fn boot_held_button_is_ignored_until_release() {
        let mut g = GestureRecognizer::new();
        for _ in 0..20 {
            assert_eq!(g.sample(true).event, None);
        }
        assert_eq!(g.sample(false).event, None);
        click(&mut g);
        assert_eq!(finish(&mut g), Some(GestureEvent::SingleClick));
    }
    #[test]
    fn recognizes_configured_click_counts() {
        let expected = [
            Some(GestureEvent::SingleClick),
            Some(GestureEvent::DoubleClick),
            Some(GestureEvent::TripleClick),
            Some(GestureEvent::QuadClick),
            Some(GestureEvent::PentaClick),
        ];
        for (count, event) in (1_u8..=5).zip(expected) {
            let mut g = GestureRecognizer::new();
            let _ = g.sample(false);
            for _ in 0..count {
                click(&mut g);
            }
            assert_eq!(finish(&mut g), event);
        }
    }
    #[test]
    fn second_click_at_last_window_tick_is_included() {
        let mut g = GestureRecognizer::new();
        let _ = g.sample(false);
        click(&mut g);
        for _ in 0..INTER_CLICK_TICKS - 1 {
            assert_eq!(g.sample(false).event, None);
        }
        click(&mut g);
        assert_eq!(finish(&mut g), Some(GestureEvent::DoubleClick));
    }
    #[test]
    fn hold_never_becomes_click() {
        let mut g = GestureRecognizer::new();
        let _ = g.sample(false);
        for _ in 0..LONG_HOLD_TICKS + 3 {
            assert_eq!(g.sample(true).event, None);
        }
        let _ = g.sample(false);
        assert_eq!(finish(&mut g), None);
    }

    #[test]
    fn exact_gesture_thresholds_are_preserved() {
        assert_eq!(INTER_CLICK_TICKS, 5);
        assert_eq!(LONG_HOLD_TICKS, 8);
    }

    #[test]
    fn exact_ms_thresholds_are_preserved() {
        assert_eq!(DEBOUNCE_MS, 5);
        assert_eq!(INTER_CLICK_MS, 380);
        assert_eq!(HOLD_MS, 500);
    }

    #[test]
    fn sample_ms_boot_held_lockout_survives_bounces_until_debounced_release() {
        let mut g = GestureRecognizer::new();
        for ms in 1_u16..=600 {
            let s = g.sample_ms(true);
            assert_eq!(s.pressed, ms >= u16::from(DEBOUNCE_MS));
            assert!(!s.held);
            assert_eq!(s.held_clicks, 0);
            assert_eq!(s.event, None);
        }
        // Short 4 ms low bounce does not unlock.
        let s = feed_ms(&mut g, false, u16::from(DEBOUNCE_MS) - 1);
        assert!(s.pressed);
        assert!(!s.held);
        assert_eq!(s.event, None);
        let s = feed_ms(&mut g, true, 20);
        assert!(s.pressed);
        assert!(!s.held);
        assert_eq!(s.event, None);
        // Full 5 ms release unlocks.
        let s = feed_ms(&mut g, false, u16::from(DEBOUNCE_MS) - 1);
        assert!(s.pressed);
        assert_eq!(s.event, None);
        let s = g.sample_ms(false);
        assert!(!s.pressed);
        assert!(!s.held);
        assert_eq!(s.event, None);
        // Subsequent click works normally.
        press_and_release_ms(&mut g, 40);
        assert_eq!(finish_ms(&mut g), Some(GestureEvent::SingleClick));
    }

    #[test]
    fn sample_ms_rejects_glitches_shorter_than_debounce() {
        let mut g = GestureRecognizer::new();
        arm_ms(&mut g);
        // Repeated 4 ms press glitches never flip debounced state or emit events.
        for _ in 0..10 {
            for _ in 0..(DEBOUNCE_MS - 1) {
                let s = g.sample_ms(true);
                assert!(!s.pressed);
                assert!(!s.held);
                assert_eq!(s.event, None);
            }
            let s = g.sample_ms(false);
            assert!(!s.pressed);
            assert_eq!(s.event, None);
        }
        // A 4 ms release glitch during a press does not break the hold.
        let _ = feed_ms(&mut g, true, u16::from(DEBOUNCE_MS));
        let s = feed_ms(&mut g, false, u16::from(DEBOUNCE_MS) - 1);
        assert!(s.pressed);
        assert!(!s.held);
        assert_eq!(s.event, None);
        let s = feed_ms(&mut g, true, HOLD_MS - u16::from(DEBOUNCE_MS) - 1);
        assert!(s.pressed);
        assert!(!s.held);
        assert_eq!(s.event, None);
        let s = g.sample_ms(true);
        assert_eq!(
            s,
            GestureSample {
                pressed: true,
                held: true,
                held_clicks: 0,
                event: Some(GestureEvent::Hold),
            }
        );
        // A 4 ms release glitch while held keeps held true without re-emitting Hold.
        let s = feed_ms(&mut g, false, u16::from(DEBOUNCE_MS) - 1);
        assert!(s.pressed);
        assert!(s.held);
        assert_eq!(s.event, None);
        let s = g.sample_ms(true);
        assert!(s.pressed);
        assert!(s.held);
        assert_eq!(s.event, None);
    }

    #[test]
    fn sample_ms_recognizes_one_through_five_clicks_and_unknown_for_six_plus() {
        let cases = [
            (1_u8, GestureEvent::SingleClick),
            (2, GestureEvent::DoubleClick),
            (3, GestureEvent::TripleClick),
            (4, GestureEvent::QuadClick),
            (5, GestureEvent::PentaClick),
            (6, GestureEvent::UnknownClick),
            (7, GestureEvent::UnknownClick),
            (10, GestureEvent::UnknownClick),
        ];
        for (count, expected) in cases {
            let mut g = GestureRecognizer::new();
            arm_ms(&mut g);
            for i in 0..count {
                if i > 0 {
                    let s = feed_ms(&mut g, false, 60);
                    assert_eq!(s.event, None);
                }
                press_and_release_ms(&mut g, 40);
            }
            assert_eq!(finish_ms(&mut g), Some(expected), "count={count}");
        }
    }

    #[test]
    fn sample_ms_includes_click_at_last_inter_click_ms() {
        let mut g = GestureRecognizer::new();
        arm_ms(&mut g);
        press_and_release_ms(&mut g, 50);
        // Wait so the debounced rising edge lands on ms 379 (< 380).
        let _ = feed_ms(&mut g, false, INTER_CLICK_MS - u16::from(DEBOUNCE_MS) - 1);
        press_and_release_ms(&mut g, 50);
        assert_eq!(finish_ms(&mut g), Some(GestureEvent::DoubleClick));
    }

    #[test]
    fn sample_ms_recognizes_hold_click_hold_and_double_click_hold() {
        let cases = [
            (0_u8, GestureEvent::Hold, 0_u8),
            (1, GestureEvent::ClickHold, 1),
            (2, GestureEvent::DoubleClickHold, 2),
            (3, GestureEvent::Hold, 0),
        ];
        for (prior_clicks, expected_event, expected_held_clicks) in cases {
            let mut g = GestureRecognizer::new();
            arm_ms(&mut g);
            for i in 0..prior_clicks {
                if i > 0 {
                    let _ = feed_ms(&mut g, false, 50);
                }
                press_and_release_ms(&mut g, 40);
            }
            if prior_clicks > 0 {
                let _ = feed_ms(&mut g, false, 50);
            }
            let _ = feed_ms(&mut g, true, u16::from(DEBOUNCE_MS));
            let before = feed_ms(&mut g, true, HOLD_MS - 2);
            assert!(before.pressed, "prior_clicks={prior_clicks}");
            assert!(!before.held, "prior_clicks={prior_clicks}");
            assert_eq!(before.held_clicks, 0, "prior_clicks={prior_clicks}");
            assert_eq!(before.event, None, "prior_clicks={prior_clicks}");

            let entered = g.sample_ms(true);
            assert_eq!(
                entered,
                GestureSample {
                    pressed: true,
                    held: true,
                    held_clicks: expected_held_clicks,
                    event: Some(expected_event),
                },
                "prior_clicks={prior_clicks}"
            );

            // Remains held continuously with no duplicate event.
            let continued = feed_ms(&mut g, true, 50);
            assert_eq!(
                continued,
                GestureSample {
                    pressed: true,
                    held: true,
                    held_clicks: expected_held_clicks,
                    event: None,
                },
                "prior_clicks={prior_clicks}"
            );

            // Releasing clears held and does not emit a trailing click.
            let released = feed_ms(&mut g, false, u16::from(DEBOUNCE_MS));
            assert_eq!(
                released,
                GestureSample {
                    pressed: false,
                    held: false,
                    held_clicks: 0,
                    event: None,
                },
                "prior_clicks={prior_clicks}"
            );
            assert_eq!(feed_ms(&mut g, false, INTER_CLICK_MS + 10).event, None);
        }
    }
}
