use super::*;
use crate::strategies::{arb_effect, arb_percent, arb_preset};
use proptest::prelude::*;

fn arb_duty() -> impl Strategy<Value = DutyAlertThreshold> {
    (70u8..=95).prop_map(|v| DutyAlertThreshold::try_new(v).expect("valid duty"))
}

fn arb_anim_slot() -> impl Strategy<Value = AnimSlot> {
    (0u8..5).prop_map(|id| AnimSlot::from_wire_id(id).expect("valid slot"))
}

fn arb_preferences() -> impl Strategy<Value = Preferences> {
    (
        0u8..=!RESERVED_FLAGS_MASK,
        arb_preset(),
        arb_percent(),
        arb_percent(),
        any::<u8>(),
        arb_duty(),
        prop::array::uniform5(arb_effect()),
    )
        .prop_map(
            |(
                flags,
                headlight_preset,
                headlight_brightness,
                status_brightness,
                personal_color_hue,
                duty_alert_pct,
                animations,
            )| Preferences {
                flags,
                headlight_preset,
                headlight_brightness,
                status_brightness,
                personal_color_hue,
                duty_alert_pct,
                animations,
            },
        )
}

fn resign(raw: &mut [u8; PREFS_BYTES]) {
    let [hi, lo] = crc16(&raw[..PREFS_BYTES - 2]).to_be_bytes();
    raw[14] = hi;
    raw[15] = lo;
}

proptest! {
    #[test]
    fn preferences_roundtrip_and_decode_into(
        prefs in arb_preferences(),
        mut target in arb_preferences(),
    ) {
        let raw = prefs.encode();
        prop_assert_eq!(&raw[0..2], b"LP");
        prop_assert_eq!(raw[2], VERSION);
        prop_assert_eq!(u16::from_be_bytes([raw[14], raw[15]]), crc16(&raw[..14]));
        prop_assert_eq!(Preferences::decode(&raw), Some(prefs));
        prop_assert!(target.decode_into(&raw));
        prop_assert_eq!(target, prefs);
    }

    #[test]
    fn any_single_byte_corruption_is_rejected_without_mutating_target(
        prefs in arb_preferences(),
        target in arb_preferences(),
        idx in 0..PREFS_BYTES,
        mask in 1u8..=u8::MAX,
    ) {
        let mut raw = prefs.encode();
        raw[idx] ^= mask;
        let mut dest = target;
        prop_assert!(!dest.decode_into(&raw));
        prop_assert_eq!(dest, target);
        prop_assert_eq!(Preferences::decode(&raw), None);
    }

    #[test]
    fn valid_crc_with_invalid_domain_byte_is_rejected(
        prefs in arb_preferences(),
        target in arb_preferences(),
        case in 0u8..7,
        bad_byte in any::<u8>(),
    ) {
        let mut raw = prefs.encode();
        match case {
            0 => {
                prop_assume!(bad_byte != b'L');
                raw[0] = bad_byte;
            }
            1 => {
                prop_assume!(bad_byte != VERSION);
                raw[2] = bad_byte;
            }
            2 => {
                prop_assume!(bad_byte & RESERVED_FLAGS_MASK != 0);
                raw[3] = bad_byte;
            }
            3 => {
                prop_assume!(bad_byte >= 4);
                raw[4] = bad_byte;
            }
            4 => {
                prop_assume!(bad_byte > 100);
                raw[5] = bad_byte;
            }
            5 => {
                prop_assume!(!(70..=95).contains(&bad_byte));
                raw[8] = bad_byte;
            }
            _ => {
                prop_assume!(bad_byte >= Effect::COUNT);
                raw[9 + usize::from(bad_byte % 5)] = bad_byte;
            }
        }
        resign(&mut raw);
        let mut dest = target;
        prop_assert!(!dest.decode_into(&raw));
        prop_assert_eq!(dest, target);
        prop_assert_eq!(Preferences::decode(&raw), None);
    }

    #[test]
    fn arbitrary_bytes_decode_is_canonical(raw in prop::array::uniform16(any::<u8>())) {
        if let Some(decoded) = Preferences::decode(&raw) {
            prop_assert_eq!(decoded.encode(), raw);
        }
    }

    #[test]
    fn preset_cycle_and_clamped_step_invariants(preset in arb_preset()) {
        prop_assert_eq!(preset.next().prev(), preset);
        prop_assert_eq!(preset.prev().next(), preset);
        prop_assert_eq!(preset.next().next().next().next(), preset);

        match preset.step_clamped(true) {
            None => prop_assert_eq!(preset, HeadlightPreset::Full),
            Some(brighter) => {
                prop_assert_eq!(brighter.id() + 1, preset.id());
                prop_assert!(brighter.percent().get() > preset.percent().get());
            }
        }
        match preset.step_clamped(false) {
            None => prop_assert_eq!(preset, HeadlightPreset::Dim),
            Some(dimmer) => {
                prop_assert_eq!(dimmer.id(), preset.id() + 1);
                prop_assert!(dimmer.percent().get() < preset.percent().get());
            }
        }
    }

    #[test]
    fn duty_threshold_domain_stop_index_and_steps(value in any::<u8>(), higher in any::<bool>()) {
        let valid = (70..=95).contains(&value);
        prop_assert_eq!(DutyAlertThreshold::try_new(value).is_some(), valid);
        if let Some(th) = DutyAlertThreshold::try_new(value) {
            prop_assert_eq!(th.get(), value);
            let expected_idx = if value < 80 {
                0
            } else if value < 90 {
                1
            } else if value < 95 {
                2
            } else {
                3
            };
            prop_assert_eq!(th.stop_index(), expected_idx);
            match th.step_clamped(higher) {
                None => prop_assert_eq!(expected_idx, if higher { 3 } else { 0 }),
                Some((next, pips)) => {
                    let next_idx = if higher { expected_idx + 1 } else { expected_idx - 1 };
                    prop_assert_eq!(next.get(), DutyAlertThreshold::STOPS[usize::from(next_idx)]);
                    prop_assert_eq!(pips, next_idx + 1);
                }
            }
        }
    }

    #[test]
    fn preferences_mutators_and_reset_invariants(
        prefs in arb_preferences(),
        slot in arb_anim_slot(),
        effect in arb_effect(),
        preset in arb_preset(),
        duty in arb_duty(),
        increment in any::<bool>(),
        enabled in any::<bool>(),
        preserve_mask in 0u8..=!RESERVED_FLAGS_MASK,
        bit in (0u8..6).prop_map(|s| 1u8 << s),
    ) {
        let mut p = prefs;
        let before_hl = p.headlight_brightness.get();
        p.step_headlight_brightness(increment);
        let expected_hl = if increment {
            before_hl.saturating_add(5).min(100)
        } else {
            before_hl.saturating_sub(5)
        };
        prop_assert_eq!(p.headlight_brightness.get(), expected_hl);

        let before_st = p.status_brightness.get();
        p.step_status_brightness(increment);
        let expected_st = if increment {
            before_st.saturating_add(5).min(100)
        } else {
            before_st.saturating_sub(5)
        };
        prop_assert_eq!(p.status_brightness.get(), expected_st);

        let mut s = prefs;
        s.set_animation(slot, effect);
        prop_assert_eq!(s.animation(slot), effect);

        let mut h = prefs;
        h.apply_headlight_preset(preset);
        prop_assert_eq!(h.headlight_preset, preset);
        prop_assert_eq!(h.headlight_brightness, preset.percent());

        let mut b = prefs;
        b.apply_bar_effect(effect);
        prop_assert_eq!(b.animation(AnimSlot::Idle), effect);
        prop_assert_eq!(
            b.animation(AnimSlot::Ride),
            if effect == Effect::Battery { Effect::Rainbow } else { effect }
        );
        prop_assert_eq!(b.enable_status_leds(), effect != Effect::Off);
        prop_assert_eq!(b.animation(AnimSlot::Boot), prefs.animation(AnimSlot::Boot));
        prop_assert_eq!(b.animation(AnimSlot::Doze), prefs.animation(AnimSlot::Doze));
        prop_assert_eq!(b.animation(AnimSlot::Shutdown), prefs.animation(AnimSlot::Shutdown));

        let mut d = prefs;
        d.apply_duty_alarm(duty);
        prop_assert_eq!(d.duty_alert_pct, duty);
        prop_assert!(d.enable_duty_alerts());

        let mut i = prefs;
        i.apply_idle_timeout(enabled);
        prop_assert_eq!(i.idle_timeout_enabled(), enabled);

        let mut l = prefs;
        l.apply_lights_enabled(enabled);
        prop_assert_eq!(l.enable_headlights(), enabled);
        prop_assert_eq!(l.enable_status_leds(), enabled);

        let mut snd = prefs;
        snd.apply_sound_enabled(enabled);
        prop_assert_eq!(snd.enable_beep(), enabled);

        let mut f = prefs;
        let was = f.flag(bit);
        prop_assert_eq!(f.toggle_flag(bit), !was);
        prop_assert_eq!(f.flag(bit), !was);
        f.set_flag(bit, was);
        prop_assert_eq!(f.flags, prefs.flags);

        let mut r = prefs;
        r.reset_to_defaults(preserve_mask);
        let mut expected_reset = Preferences::defaults();
        expected_reset.flags |= prefs.flags & preserve_mask;
        prop_assert_eq!(r, expected_reset);
    }
}
