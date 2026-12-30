use super::color::{div_by_10, div_by_43, rem_by_6, rem_by_10, rem_by_18};
use super::*;
use crate::FootpadState;
use core::num::NonZeroU8;

#[test]
fn every_effect_renders_and_advances_phase() {
    assert_eq!(Effect::COUNT, 21);
    let mut animator = Animator::new();
    let mut pixels = [[255; 3]; BAR_PIXELS];
    for id in 0..Effect::COUNT {
        let effect = Effect::from_wire_id(id).unwrap();
        let phase = animator.phase();
        animator.render_effect(effect, 80, 200, &mut pixels);
        assert_eq!(animator.phase(), phase.wrapping_add(1));
    }
}

#[test]
fn zero_intensity_clears_every_pattern() {
    let mut animator = Animator::new();
    let mut pixels = [[255; 3]; BAR_PIXELS];
    for id in 0..Effect::COUNT {
        let effect = Effect::from_wire_id(id).unwrap();
        animator.render_effect(effect, 90, 0, &mut pixels);
        assert_eq!(pixels, [[0; 3]; BAR_PIXELS], "{effect:?}");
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
    a.render_menu_bar(2, crate::Percent::MAX, 0, 100, &mut p);
    assert!(p.iter().all(|pixel| *pixel != [0; 3]));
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

#[test]
fn knight_rider_bounces_red_within_bar_bounds() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    let mut expected_heads = [0usize; 20];
    for (i, head) in expected_heads.iter_mut().enumerate() {
        let raw = i % 18;
        *head = if raw >= 10 { 18 - raw } else { raw };
    }
    for (step, &expected_head) in expected_heads.iter().enumerate() {
        for _ in 0..8 {
            a.render_effect(Effect::KnightRider, 120, 200, &mut p);
            let peak = p
                .iter()
                .enumerate()
                .max_by_key(|(_, px)| px[0])
                .map(|(idx, _)| idx)
                .unwrap();
            assert_eq!(peak, expected_head, "step {step}");
            assert_eq!(p[peak], [200, 0, 0], "KnightRider stays red");
            assert!(p.iter().all(|px| px[1] == 0 && px[2] == 0));
        }
    }
}

#[test]
fn classic_progressively_fills_and_holds_full() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    let mut prev_lit = 0usize;
    for phase in 0..=u8::MAX {
        a.render_effect(Effect::Classic, 0, 200, &mut p);
        let lit = p.iter().filter(|px| px[0] > 0).count();
        assert!(
            lit >= prev_lit,
            "phase {phase}: lit dropped {prev_lit} -> {lit}"
        );
        if phase == 0 {
            assert_eq!(lit, 0);
        }
        if phase >= 160 {
            assert!(p.iter().all(|px| *px == [200, 0, 0]), "phase {phase}");
        }
        prev_lit = lit;
    }
    a.render_effect(Effect::Classic, 0, 200, &mut p);
    assert_eq!(p, [[0; 3]; BAR_PIXELS]);
}

#[test]
fn alcm_effects_and_flip_bar_behave_as_specified() {
    let mut normal = Animator::new();
    let mut flipped = Animator::new();
    let mut p_norm = [[0; 3]; BAR_PIXELS];
    let mut p_flip = [[0; 3]; BAR_PIXELS];

    for effect in [Effect::RainbowBar, Effect::Scroll120, Effect::Comet] {
        for _ in 0..24 {
            normal.render_effect_oriented(effect, 0, 200, false, &mut p_norm);
            flipped.render_effect_oriented(effect, 0, 200, true, &mut p_flip);
            for i in 0..BAR_PIXELS {
                assert_eq!(
                    p_flip[i],
                    p_norm[BAR_PIXELS - 1 - i],
                    "{effect:?} pixel {i}"
                );
            }
        }
    }

    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    // RainbowMirror is symmetric around center.
    a.render_effect(Effect::RainbowMirror, 0, 200, &mut p);
    for i in 0..5 {
        assert_eq!(p[i], p[BAR_PIXELS - 1 - i]);
    }
    // Scroll120 with hue 0 stays within 0..=85 (zero blue channel).
    for _ in 0..64 {
        a.render_effect(Effect::Scroll120, 0, 200, &mut p);
        assert!(p.iter().all(|px| px[2] == 0));
    }
    // TheFuzz flashes left red then right blue.
    let mut f = Animator::new();
    f.render_effect(Effect::TheFuzz, 0, 100, &mut p);
    assert!(p[..5].iter().all(|px| *px == [100, 0, 0]));
    assert!(p[5..].iter().all(|px| *px == [0; 3]));
    for _ in 1..32 {
        f.render_effect(Effect::TheFuzz, 0, 100, &mut p);
    }
    f.render_effect(Effect::TheFuzz, 0, 100, &mut p);
    assert!(p[..5].iter().all(|px| *px == [0; 3]));
    assert!(p[5..].iter().all(|px| *px == [0, 0, 100]));
    // ComplementaryWave keeps opposite hues on left and right halves.
    let mut c = Animator::new();
    c.render_effect(Effect::ComplementaryWave, 0, 200, &mut p);
    assert!(p[..5].iter().all(|px| px[1] == 0 && px[2] == 0));
    assert!(p[5..].iter().all(|px| px[0] == 0));
    // PersonalScan uses the supplied hue and stays within bounds.
    let mut s = Animator::new();
    s.render_effect(Effect::PersonalScan, 86, 200, &mut p);
    assert_eq!(p[0], [0, 200, 0]);
}

#[test]
fn special_surfdado_and_alcm_renderers_match_spec() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];

    // Flywheel cycles 0..10 in R, then G, then B.
    for expected in [[100, 0, 0], [0, 100, 0], [0, 0, 100]] {
        for pos in 0..BAR_PIXELS {
            a.render_flywheel(100, &mut p);
            for (i, px) in p.iter().enumerate() {
                assert_eq!(*px, if i == pos { expected } else { [0; 3] });
            }
        }
    }

    // Handtest idle shows 4 pulsing center amber LEDs plus blue edge pads.
    a.render_handtest_idle(FootpadState::None, 0, 100, &mut p);
    assert!(p[..3].iter().all(|px| *px == [0; 3]));
    assert!(
        p[3..7]
            .iter()
            .all(|px| px[0] > 0 && px[1] > 0 && px[2] == 0)
    );
    assert!(p[7..].iter().all(|px| *px == [0; 3]));
    a.render_handtest_idle(FootpadState::Left, 0, 100, &mut p);
    assert_eq!(p[0], [0, 0, 100]);
    assert_eq!(p[9], [0; 3]);
    a.render_handtest_idle(FootpadState::Right, 0, 100, &mut p);
    assert_eq!(p[0], [0; 3]);
    assert_eq!(p[9], [0, 0, 100]);
    a.render_handtest_idle(FootpadState::Both, 0, 100, &mut p);
    assert_eq!(p[0], [0, 0, 100]);
    assert_eq!(p[9], [0, 0, 100]);

    // Fully charged is solid green-tinted white.
    a.render_fully_charged(255, &mut p);
    assert_eq!(p, [[50, 150, 50]; BAR_PIXELS]);

    // Toggle flash is green when enabled and red when disabled.
    render_toggle_flash(true, 80, &mut p);
    assert_eq!(p, [[0, 80, 0]; BAR_PIXELS]);
    render_toggle_flash(false, 80, &mut p);
    assert_eq!(p, [[80, 0, 0]; BAR_PIXELS]);

    // Color split is 3R-4G-3B.
    render_color_split(60, &mut p);
    assert!(p[..3].iter().all(|px| *px == [60, 0, 0]));
    assert!(p[3..7].iter().all(|px| *px == [0, 60, 0]));
    assert!(p[7..].iter().all(|px| *px == [0, 0, 60]));

    // fade_pixels scales every channel in place.
    fade_pixels(&mut p, 255);
    assert_eq!(p[0], [60, 0, 0]);
    fade_pixels(&mut p, 128);
    assert_eq!(p[0], [scale_u8(60, 128), 0, 0]);
    fade_pixels(&mut p, 0);
    assert_eq!(p, [[0; 3]; BAR_PIXELS]);

    // Critical battery pulse stays visible at phase 0 when intensity > 0.
    a.render_critical_battery_pulse(0, 100, &mut p);
    assert!(p.iter().all(|px| px[0] > 0 && px[1] == 0 && px[2] == 0));
}
