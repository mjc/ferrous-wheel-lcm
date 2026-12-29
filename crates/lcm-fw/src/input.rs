//! Shared power-button gesture recognition for local LCM controls.
#![forbid(unsafe_code)]

use core::num::NonZeroU8;
use core::time::Duration;

use crate::power::Frames;

/// Gap before a click sequence is complete.
pub const INTER_CLICK_TICKS: u8 = Frames::nearest(Duration::from_millis(380)).short();
/// Time a button must stay pressed to become a long hold.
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
    /// The button crossed the long-hold threshold while still pressed.
    LongHoldTick,
}

/// Result of sampling the active-low button (already normalized to pressed=true).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureSample {
    /// Whether the button is pressed on this sample.
    pub pressed: bool,
    /// A completed click sequence or the one-shot long-hold event.
    pub event: Option<GestureEvent>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    WaitRelease,
    Idle,
    PendingClicks {
        clicks: NonZeroU8,
        gap_ticks: u8,
    },
    Pressed {
        prior_clicks: u8,
        ticks: u8,
    },
    Held,
}

/// One shared click and hold state machine for all local button actions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureRecognizer {
    state: State,
}

impl GestureRecognizer {
    /// Start waiting for a release so a button held across boot cannot trigger.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::WaitRelease,
        }
    }

    /// Sample the normalized button level once per foreground tick.
    pub fn sample(&mut self, pressed: bool) -> GestureSample {
        let mut event = None;
        match self.state {
            State::WaitRelease => {
                if !pressed {
                    self.state = State::Idle;
                }
            }
            State::Idle if pressed => {
                self.state = State::Pressed {
                    prior_clicks: 0,
                    ticks: 1,
                };
            }
            State::Idle => {}
            State::PendingClicks { clicks, .. } if pressed => {
                self.state = State::Pressed {
                    prior_clicks: clicks.get(),
                    ticks: 1,
                };
            }
            State::PendingClicks { clicks, gap_ticks } => {
                let next = gap_ticks.saturating_add(1);
                if next >= INTER_CLICK_TICKS {
                    event = click_event(clicks.get());
                    self.state = State::Idle;
                } else {
                    self.state = State::PendingClicks {
                        clicks,
                        gap_ticks: next,
                    };
                }
            }
            State::Pressed {
                prior_clicks,
                ticks,
            } => {
                if pressed {
                    let next = ticks.saturating_add(1);
                    if next >= LONG_HOLD_TICKS {
                        event = Some(GestureEvent::LongHoldTick);
                        self.state = State::Held;
                    } else {
                        self.state = State::Pressed {
                            prior_clicks,
                            ticks: next,
                        };
                    }
                } else if ticks < LONG_HOLD_TICKS {
                    let clicks = prior_clicks.saturating_add(1).min(5);
                    self.state = State::PendingClicks {
                        clicks: NonZeroU8::new(clicks).unwrap_or(NonZeroU8::MIN),
                        gap_ticks: 0,
                    };
                } else {
                    self.state = State::Idle;
                }
            }
            State::Held => {
                if !pressed {
                    self.state = State::Idle;
                }
            }
        }
        GestureSample { pressed, event }
    }

    /// Forget a pending click sequence and wait for a fresh release.
    pub fn reset(&mut self) {
        self.state = State::WaitRelease;
    }
}

const fn click_event(clicks: u8) -> Option<GestureEvent> {
    match clicks {
        1 => Some(GestureEvent::SingleClick),
        2 => Some(GestureEvent::DoubleClick),
        3 => Some(GestureEvent::TripleClick),
        4 => Some(GestureEvent::QuadClick),
        5 => Some(GestureEvent::PentaClick),
        _ => None,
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
    fn recognizes_one_through_five_clicks() {
        let expected = [
            GestureEvent::SingleClick,
            GestureEvent::DoubleClick,
            GestureEvent::TripleClick,
            GestureEvent::QuadClick,
            GestureEvent::PentaClick,
        ];
        for (count, event) in (1_u8..=5).zip(expected) {
            let mut g = GestureRecognizer::new();
            let _ = g.sample(false);
            for _ in 0..count {
                click(&mut g);
            }
            assert_eq!(finish(&mut g), Some(event));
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
    fn hold_emits_once_and_never_becomes_click() {
        let mut g = GestureRecognizer::new();
        let _ = g.sample(false);
        let mut events = 0;
        for _ in 0..LONG_HOLD_TICKS + 3 {
            if g.sample(true).event == Some(GestureEvent::LongHoldTick) {
                events += 1;
            }
        }
        assert_eq!(events, 1);
        let _ = g.sample(false);
        assert_eq!(finish(&mut g), None);
    }
    #[test]
    fn reset_requires_release_again() {
        let mut g = GestureRecognizer::new();
        g.reset();
        assert_eq!(g.sample(true).event, None);
        assert_eq!(g.sample(false).event, None);
    }

    #[test]
    fn exact_gesture_thresholds_are_preserved() {
        assert_eq!(INTER_CLICK_TICKS, 5);
        assert_eq!(LONG_HOLD_TICKS, 8);
    }
}
