use super::*;
use crate::strategies::{arb_board, arb_brightness, arb_footpad_state, arb_percent};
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
        let expected_q16 = if intensity == 0 || rem == 0 {
            0
        } else {
            ((u32::from(intensity) * u32::from(rem)) / 10).max(1) as u8
        };
        prop_assert_eq!(scale_q16_nonzero(intensity, u16::from(rem) * TENTH_Q16), expected_q16);
        let bar = Brightness::from_raw(Some(LcmBrightness::new(pct, pct, pct))).bar_intensity;
        prop_assert_eq!(bar, (u16::from(pct.get()) * 255 / 100) as u8);
    }

    #[test]
    fn footpad_fade_scale_is_even_monotonic_and_matches_table(
        erpm in -1000i32..=1000,
        delta in 0u32..500,
    ) {
        let riding = Motion::Riding { duty: 20, inverted: false };
        let parked = Motion::Parked { pitch: 0 };
        prop_assert_eq!(footpad_fade_scale(parked, erpm), Some(255));
        let s = footpad_fade_scale(riding, erpm);
        prop_assert_eq!(s, model_fade(riding, erpm));
        prop_assert_eq!(s, footpad_fade_scale(riding, -erpm));

        let abs1 = erpm.unsigned_abs();
        let abs2 = abs1.saturating_add(delta);
        let s1 = footpad_fade_scale(riding, abs1 as i32).unwrap_or(0);
        let s2 = footpad_fade_scale(riding, abs2 as i32).unwrap_or(0);
        prop_assert!(s2 <= s1);
    }

    #[test]
    fn display_sequence_matches_independent_model_and_render_into(
        board in arb_board(),
        frames in prop::collection::vec(arb_telemetry(), 1..40),
    ) {
        let mut d_render = Display::default();
        let mut d_into = Display::default();
        let mut d_dir = Display::default();
        let mut d_hl = Display::default();

        let mut model_reverse = false;
        let mut model_warning = false;

        for t in frames {
            let out = d_render.render(board, &t);
            let mut dirty = Lights {
                headlight: Headlight::reverse(Percent::MAX),
                pixels: [[99; 3]; BAR_PIXELS],
                alarm: !out.alarm,
            };
            d_into.render_into(board, &t, &mut dirty);
            prop_assert_eq!(dirty, out);

            let dir = d_dir.headlight_dir(&t);
            let hl = d_hl.headlight(&t);
            prop_assert_eq!(hl, out.headlight);

            let b = t.brightness().unwrap_or(DEFAULT_BRIGHTNESS);
            let bar_intensity = (u16::from(b.status().get()) * 255 / 100) as u8;
            let (expected_hl, expected_dir, duty) = match t.motion {
                Motion::Riding { duty, inverted } => {
                    if t.erpm.unsigned_abs() > DIRECTION_ERPM_DEADBAND {
                        model_reverse = (t.erpm < 0) ^ inverted;
                    }
                    if model_reverse {
                        (Headlight::reverse(b.riding()), HeadlightDir::Reverse, duty)
                    } else {
                        (Headlight::forward(b.riding()), HeadlightDir::Forward, duty)
                    }
                }
                Motion::Parked { pitch } => {
                    model_reverse = false;
                    if (76..105).contains(&pitch) {
                        (Headlight::OFF, HeadlightDir::Off, 0)
                    } else {
                        (Headlight::forward(b.idle()), HeadlightDir::Forward, 0)
                    }
                }
            };
            model_warning = duty >= DUTY_ALARM_SET || (model_warning && duty >= DUTY_ALARM_CLEAR);
            let expected_alarm = t.fault.is_some() || model_warning;

            prop_assert_eq!(out.headlight, expected_hl);
            prop_assert_eq!(dir, expected_dir);
            prop_assert_eq!(out.alarm, expected_alarm);

            let expected_pixels = if t.fault.is_some() {
                [[bar_intensity, 0, 0]; BAR_PIXELS]
            } else if let Motion::Riding { duty: d @ 70.., .. } = t.motion {
                let count = usize::from(d.min(100) / 10);
                let color = if d >= 90 { [bar_intensity, 0, 0] } else { [0, bar_intensity, 0] };
                let mut p = [[0; 3]; BAR_PIXELS];
                for px in &mut p[..count] {
                    *px = color;
                }
                p
            } else if let Some(scale) = (!t.pads.is_clear())
                .then(|| model_fade(t.motion, t.erpm))
                .flatten()
                .filter(|&sc| scale_u8(bar_intensity, sc) > 0)
            {
                let lvl = scale_u8(bar_intensity, scale);
                let rgb = match t.source {
                    Source::Refloat { .. } => [0, lvl, lvl],
                    Source::Vesc => [0, 0, lvl],
                };
                model_footpad_pixels(t.pads, rgb)
            } else {
                let pct = board.battery(t.decivolts.get());
                model_battery_pixels(pct, bar_intensity, matches!(t.motion, Motion::Parked { .. }))
            };
            prop_assert_eq!(out.pixels, expected_pixels);
        }
    }

    #[test]
    fn status_bar_into_blank_matches_for_percent_without_fault(
        pct in arb_percent(),
        mut t in arb_telemetry(),
    ) {
        t.fault = None;
        let mut blank = [[0u8; 3]; BAR_PIXELS];
        let mut full = [[55u8; 3]; BAR_PIXELS];
        Display::status_bar_into_blank(pct, &t, &mut blank);
        Display::status_bar_for_percent(pct, &t, &mut full);
        prop_assert_eq!(blank, full);
    }

    #[test]
    fn status_bar_with_options_matches_independent_model(
        pct in arb_percent(),
        t in arb_telemetry(),
        bar_intensity in any::<u8>(),
        duty_alarm_pct in any::<u8>(),
        pad_color_rgb in prop::option::of(prop::array::uniform3(any::<u8>())),
        slow_ride_battery in any::<bool>(),
    ) {
        let mut pixels = [[123u8; 3]; BAR_PIXELS];
        Display::status_bar_with_options(
            pct,
            &t,
            bar_intensity,
            duty_alarm_pct,
            pad_color_rgb,
            slow_ride_battery,
            &mut pixels,
        );

        let expected = if duty_alarm_pct != 0
            && let Motion::Riding { duty: d @ 70.., .. } = t.motion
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
