use super::color::{div_by_10, div_by_43, rem_by_6, rem_by_10, rem_by_18};
use super::*;
use crate::FootpadState;
use core::num::NonZeroU8;

#[test]
fn every_effect_renders_and_advances_phase() {
    let effects = [
        Effect::Off,
        Effect::Solid,
        Effect::Battery,
        Effect::KnightRider,
        Effect::Fire,
        Effect::Rainbow,
        Effect::Breathe,
        Effect::Expand,
        Effect::Implode,
        Effect::Sparkle,
        Effect::Comet,
        Effect::Police,
        Effect::Wave,
        Effect::Classic,
    ];
    let mut animator = Animator::new();
    let mut pixels = [[255; 3]; BAR_PIXELS];
    for effect in effects {
        let phase = animator.phase();
        animator.render_effect(effect, 80, 200, &mut pixels);
        assert_eq!(animator.phase(), phase.wrapping_add(1));
    }
}

#[test]
fn zero_intensity_clears_every_pattern() {
    let mut animator = Animator::new();
    let mut pixels = [[255; 3]; BAR_PIXELS];
    for effect in [
        Effect::Off,
        Effect::Solid,
        Effect::Battery,
        Effect::KnightRider,
        Effect::Fire,
        Effect::Rainbow,
        Effect::Breathe,
        Effect::Expand,
        Effect::Implode,
        Effect::Sparkle,
        Effect::Comet,
        Effect::Police,
        Effect::Wave,
        Effect::Classic,
    ] {
        animator.render_effect(effect, 90, 0, &mut pixels);
        assert_eq!(pixels, [[0; 3]; BAR_PIXELS]);
    }
}

#[test]
fn special_patterns_clamp_and_respect_pixel_bounds() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    a.render_handtest(FootpadState::Left, 40, &mut p);
    assert!(p[..5].iter().all(|v| *v == [0, 40, 0]));
    assert!(p[5..].iter().all(|v| *v == [0; 3]));
    a.render_charging(crate::Percent::MAX, 255, 100, &mut p);
    assert!(
        p.iter()
            .all(|v| v[0] == 0 && v[1] > 0 && v[1] <= 100 && v[2] == 0)
    );
    a.render_preset_preview(crate::prefs::HeadlightPreset::Full, 50, &mut p);
    assert_eq!(p.iter().filter(|v| **v != [0; 3]).count(), 2);
    a.render_fault_bar(NonZeroU8::new(255).unwrap(), 0, 80, &mut p);
    assert!(p.iter().all(|v| *v == [80, 0, 0]));
    a.render_critical_battery_pulse(0, 0, &mut p);
    assert_eq!(p, [[0; 3]; BAR_PIXELS]);
}

#[test]
fn remaining_overrides_render_the_requested_ranges() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    a.render_lock_breathe(255, &mut p);
    assert_eq!(a.phase(), 1);
    a.render_flywheel(64, 200, &mut p);
    assert_eq!(a.phase(), 65);
    a.render_menu_bar(2, crate::Percent::MAX, 0, 100, &mut p);
    assert!(p.iter().all(|pixel| *pixel != [0; 3]));
    a.render_boot_or_shutdown(
        Effect::Implode,
        crate::Percent::try_new(30).unwrap(),
        0,
        80,
        &mut p,
    );
    assert_eq!(p.iter().filter(|pixel| **pixel != [0; 3]).count(), 3);
    assert!(p[..7].iter().all(|pixel| *pixel == [0; 3]));
    a.render_boot_or_shutdown(Effect::Off, crate::Percent::MAX, 0, 80, &mut p);
    assert_eq!(p, [[0; 3]; BAR_PIXELS]);
}

#[test]
fn helpers_have_expected_endpoints() {
    assert_eq!(scale_u8(123, 255), 123);
    assert_eq!(tri_wave(0), 0);
    assert_eq!(tri_wave(64), 128);
    assert_eq!(hsv_to_rgb(0, 255), [255, 0, 0]);
}

#[test]
fn byte_division_reciprocals_and_remainders_are_exhaustive() {
    for value in 0..=u8::MAX {
        assert_eq!(div_by_10(value), value / 10);
        assert_eq!(rem_by_10(value), value % 10);
        assert_eq!(div_by_43(value), value / 43);
        assert_eq!(rem_by_18(value), value % 18);
        assert_eq!(rem_by_6(value), value % 6);
    }
}

#[test]
fn hidden_effects_keep_the_visible_phase_and_random_sequence() {
    let mut reference = Animator::new();
    let mut hidden = Animator::new();
    let mut pixels = [[0; 3]; BAR_PIXELS];
    for _ in 0..20 {
        for id in 0..Effect::COUNT {
            let effect = Effect::from_wire_id(id).unwrap();
            reference.render_effect(effect, 40, 200, &mut pixels);
            hidden.advance(effect);
            assert_eq!(hidden, reference, "{effect:?}");
        }
    }
}
