use super::*;
use crate::strategies::{arb_brightness, arb_footpad_state, arb_percent};
use crate::{Decivolts, RefloatState};
use core::num::NonZeroU8;
use proptest::prelude::*;

fn arb_source() -> impl Strategy<Value = Source> {
    prop_oneof![
        Just(Source::Vesc),
        (
            (0u8..16).prop_map(|n| RefloatState::from_nibble(n).expect("state")),
            any::<bool>(),
            prop::option::of(arb_brightness()),
        )
            .prop_map(|(state, handtest, brightness)| Source::Refloat {
                state,
                handtest,
                brightness,
            }),
    ]
}

fn arb_motion() -> impl Strategy<Value = Motion> {
    prop_oneof![
        (0u8..=180).prop_map(|pitch| Motion::Parked { pitch }),
        (0u8..=100, any::<bool>()).prop_map(|(duty, inverted)| Motion::Riding { duty, inverted }),
    ]
}

fn arb_telemetry() -> impl Strategy<Value = Telemetry> {
    (
        arb_source(),
        arb_motion(),
        arb_footpad_state(),
        prop::option::of(1u8..=u8::MAX),
        any::<i32>(),
        any::<i32>(),
        1u16..=i16::MAX as u16,
    )
        .prop_map(|(source, motion, pads, fault, erpm, ca, dv)| Telemetry {
            source,
            motion,
            pads,
            fault: fault.and_then(NonZeroU8::new),
            erpm,
            input_current: crate::CentiampCurrent::from_centiamps(ca),
            decivolts: Decivolts::try_new(dv).expect("valid dv"),
        })
}

fn model_battery_pixels(percent: u8, intensity: u8, show_healthy: bool) -> [[u8; 3]; BAR_PIXELS] {
    if percent > 40 && !show_healthy {
        return [[0; 3]; BAR_PIXELS];
    }
    let color = if percent <= 20 {
        [intensity, 0, 0]
    } else if percent <= 40 {
        [intensity, intensity / 3, 0]
    } else {
        [intensity, intensity, intensity]
    };
    let mut out = [[0u8; 3]; BAR_PIXELS];
    if percent == 0 {
        out[0] = color;
        return out;
    }
    let full = usize::from(percent / 10);
    let rem = percent % 10;
    for px in &mut out[..full] {
        *px = color;
    }
    if rem > 0 {
        out[full] = color.map(|c| {
            if c == 0 {
                0
            } else {
                ((u32::from(c) * u32::from(rem)) / 10).max(1) as u8
            }
        });
    }
    out
}

#[test]
fn charge_gauge_matches_every_level_and_intensity() {
    for (visibility, show_healthy) in [
        (BatteryVisibility::Always, true),
        (BatteryVisibility::LowOnly, false),
    ] {
        for level in 0..=100 {
            let percent = Percent::try_new(level).expect("valid percent");
            for intensity in 0..=u8::MAX {
                let mut pixels = [[255; 3]; BAR_PIXELS];
                Display::paint_charge(percent, visibility, intensity, &mut pixels);
                assert_eq!(
                    pixels,
                    model_battery_pixels(level, intensity, show_healthy),
                    "level={level}, intensity={intensity}, show_healthy={show_healthy}"
                );
            }
        }
    }
}

fn model_footpad_pixels(pads: FootpadState, rgb: [u8; 3]) -> [[u8; 3]; BAR_PIXELS] {
    let mut out = [[0u8; 3]; BAR_PIXELS];
    let (lo, hi) = match pads {
        FootpadState::None => (0, 0),
        FootpadState::Left => (0, 5),
        FootpadState::Right => (5, BAR_PIXELS),
        FootpadState::Both => (0, BAR_PIXELS),
    };
    for px in &mut out[lo..hi] {
        *px = rgb;
    }
    out
}

fn model_fade(motion: Motion, erpm: i32) -> Option<u8> {
    let Motion::Riding { .. } = motion else {
        return Some(255);
    };
    let abs_erpm = erpm.unsigned_abs();
    if abs_erpm <= FOOTPAD_FADE_START_ERPM {
        Some(255)
    } else if abs_erpm >= FOOTPAD_FADE_END_ERPM {
        None
    } else {
        let step = (abs_erpm - FOOTPAD_FADE_START_ERPM) / 25;
        Some(FOOTPAD_FADE_RECIP[step as usize])
    }
}

#[test]
fn footpad_fade_matches_every_step_in_both_directions() {
    let riding = Motion::Riding {
        duty: 20,
        inverted: false,
    };
    for erpm in -500..=500 {
        assert_eq!(
            Display::footpad_fade_scale(riding, erpm),
            model_fade(riding, erpm),
            "erpm={erpm}"
        );
    }
}

proptest! {
    #[test]
    fn headlight_clamps_and_drive_roundtrips(value in any::<i8>()) {
        let h = Headlight::from_signed_clamped(value);
        let expected = value.clamp(-100, 100);
        prop_assert_eq!(h.signed_percent(), expected);
        match h.drive() {
            HeadlightDrive::Off => prop_assert_eq!(expected, 0),
            HeadlightDrive::Forward(pct) => {
                prop_assert!(expected > 0);
                prop_assert_eq!(i8::try_from(pct.get()).ok(), Some(expected));
            }
            HeadlightDrive::Reverse(pct) => {
                prop_assert!(expected < 0);
                prop_assert_eq!(i8::try_from(pct.get()).ok(), expected.checked_neg());
            }
        }
    }

    #[test]
    fn fixed_point_helpers_match_reference(
        intensity in any::<u8>(),
        rem in 0u8..=9,
        value in any::<u8>(),
        pct in arb_percent(),
    ) {
        prop_assert_eq!(div_by_3(value), value / 3);
        let expected_channel = if intensity == 0 || rem == 0 {
            0
        } else {
            ((u32::from(intensity) * u32::from(rem)) / 10).max(1) as u8
        };
        let (_, fraction) = PartialPixel::split(Percent::try_new(rem).expect("valid percent"));
        prop_assert_eq!(fraction.map_or(0, |pixel| pixel.scale(intensity)), expected_channel);
        let bar = crate::anim::scale_pct_to_u8(pct);
        prop_assert_eq!(bar, (u16::from(pct.get()) * 255 / 100) as u8);
    }

    #[test]
    fn footpad_fade_scale_is_even_monotonic_and_matches_table(
        erpm in -1000i32..=1000,
        delta in 0u32..500,
    ) {
        let riding = Motion::Riding { duty: 20, inverted: false };
        let parked = Motion::Parked { pitch: 0 };
        prop_assert_eq!(Display::footpad_fade_scale(parked, erpm), Some(255));
        let s = Display::footpad_fade_scale(riding, erpm);
        prop_assert_eq!(s, model_fade(riding, erpm));
        prop_assert_eq!(s, Display::footpad_fade_scale(riding, -erpm));

        let abs1 = erpm.unsigned_abs();
        let abs2 = abs1.saturating_add(delta);
        let s1 = Display::footpad_fade_scale(riding, abs1 as i32).unwrap_or(0);
        let s2 = Display::footpad_fade_scale(riding, abs2 as i32).unwrap_or(0);
        prop_assert!(s2 <= s1);
    }

    #[test]
    fn headlight_dir_sequence_matches_independent_model(
        frames in prop::collection::vec(arb_telemetry(), 1..40),
    ) {
        let mut d_dir = Display::default();
        let mut model_reverse = false;

        for t in frames {
            let dir = d_dir.headlight_dir(&t);
            let expected_dir = match t.motion {
                Motion::Riding { inverted, .. } => {
                    if t.erpm.unsigned_abs() > DIRECTION_ERPM_DEADBAND {
                        model_reverse = (t.erpm < 0) ^ inverted;
                    }
                    if model_reverse {
                        HeadlightDir::Reverse
                    } else {
                        HeadlightDir::Forward
                    }
                }
                Motion::Parked { pitch } => {
                    model_reverse = false;
                    if (76..105).contains(&pitch) {
                        HeadlightDir::Off
                    } else {
                        HeadlightDir::Forward
                    }
                }
            };
            prop_assert_eq!(dir, expected_dir);
        }
    }

    #[test]
    fn status_bar_with_options_matches_independent_model(
        pct in arb_percent(),
        t in arb_telemetry(),
        bar_intensity in any::<u8>(),
        duty_alarm_pct in prop_oneof![Just(0), 70u8..=95],
        pad_color_rgb in prop::option::of(prop::array::uniform3(any::<u8>())),
        slow_ride_battery in any::<bool>(),
    ) {
        let mut pixels = [[123u8; 3]; BAR_PIXELS];
        status_bar_with_options(
            pct,
            &t,
            bar_intensity,
            duty_alarm_pct,
            pad_color_rgb,
            slow_ride_battery,
            &mut pixels,
        );

        let expected = if duty_alarm_pct != 0
            && let Motion::Riding { duty: d @ 70..=100, .. } = t.motion
        {
            let count = usize::from(d.min(100) / 10);
            let color = if d >= duty_alarm_pct {
                [bar_intensity, 0, 0]
            } else {
                [0, bar_intensity, 0]
            };
            let mut out = [[0u8; 3]; BAR_PIXELS];
            for px in &mut out[..count] {
                *px = color;
            }
            out
        } else if let Some(faded) = (!t.pads.is_clear())
            .then(|| model_fade(t.motion, t.erpm))
            .flatten()
            .map(|scale| {
                let base = pad_color_rgb.unwrap_or(match t.source {
                    Source::Refloat { .. } => [0, bar_intensity, bar_intensity],
                    Source::Vesc => [0, 0, bar_intensity],
                });
                base.map(|c| scale_u8(c, scale))
            })
            .filter(|&rgb| rgb != [0; 3])
        {
            model_footpad_pixels(t.pads, faded)
        } else {
            let show_healthy = matches!(t.motion, Motion::Parked { .. })
                || (slow_ride_battery
                    && matches!(t.motion, Motion::Riding { .. })
                    && t.erpm.unsigned_abs() > SLOW_RIDE_MIN_ERPM
                    && t.erpm.unsigned_abs() < SLOW_RIDE_MAX_ERPM);
            model_battery_pixels(pct.get(), bar_intensity, show_healthy)
        };
        prop_assert_eq!(pixels, expected);
    }
}
