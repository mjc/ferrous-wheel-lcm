use super::color::{div_by_10, rem_by_6, rem_by_10};
use super::*;
use crate::FootpadState;

#[test]
fn every_effect_renders_and_advances_phase() {
    assert_eq!(Effect::COUNT, 25);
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
        if let Some(percent) = crate::Percent::try_new(value) {
            assert_eq!(pixels_for_percent(percent), value.div_ceil(10));
        }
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
fn knight_rider_aliases_personal_scan_in_supplied_hue() {
    let mut a = Animator::new();
    let mut b = Animator::new();
    let mut pa = [[0; 3]; BAR_PIXELS];
    let mut pb = [[0; 3]; BAR_PIXELS];
    for _ in 0..160 {
        a.render_effect(Effect::KnightRider, 120, 200, &mut pa);
        b.render_effect(Effect::PersonalScan, 120, 200, &mut pb);
        assert_eq!(pa, pb);
    }
    let mut r = Animator::new();
    r.render_effect(Effect::PersonalScan, 0, 200, &mut pa);
    assert_eq!(pa[0], [200, 0, 0]);
    assert!(pa.iter().all(|px| px[1] == 0 && px[2] == 0));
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
fn deduplicated_classics_and_flip_bar_behave_as_specified() {
    let mut normal = Animator::new();
    let mut flipped = Animator::new();
    let mut p_norm = [[0; 3]; BAR_PIXELS];
    let mut p_flip = [[0; 3]; BAR_PIXELS];
    let normal_options = RenderOptions::new(StepOrder::AdvanceAfter, Direction::Normal);
    let flipped_options = RenderOptions::new(StepOrder::AdvanceAfter, Direction::Flipped);

    for effect in [Effect::RainbowBar, Effect::Comet] {
        for _ in 0..24 {
            normal.render_effect_with_step(effect, 0, 200, normal_options, Some(&mut p_norm));
            flipped.render_effect_with_step(effect, 0, 200, flipped_options, Some(&mut p_flip));
            for i in 0..BAR_PIXELS {
                assert_eq!(
                    p_flip[i],
                    p_norm[BAR_PIXELS - 1 - i],
                    "{effect:?} pixel {i}"
                );
            }
        }
    }

    // Retired legacy IDs render identically to their retained counterpart.
    let aliases = [
        (Effect::KnightRider, Effect::PersonalScan),
        (Effect::RainbowScan, Effect::PersonalScan),
        (Effect::Rainbow, Effect::RainbowBar),
        (Effect::RainbowMirror, Effect::RainbowBar),
        (Effect::Scroll120, Effect::RainbowBar),
        (Effect::Implode, Effect::Expand),
        (Effect::Police, Effect::TheFuzz),
        (Effect::ComplementaryWave, Effect::Wave),
    ];
    for (retired, kept) in aliases {
        let mut a = Animator::new();
        let mut b = Animator::new();
        let mut pa = [[0; 3]; BAR_PIXELS];
        let mut pb = [[0; 3]; BAR_PIXELS];
        for _ in 0..32 {
            a.render_effect(retired, 86, 200, &mut pa);
            b.render_effect(kept, 86, 200, &mut pb);
            assert_eq!(pa, pb, "{retired:?} must alias {kept:?}");
        }
    }

    // TheFuzz flashes left red then right blue (64 ticks per side at 125 Hz = 512 ms).
    let mut p = [[0; 3]; BAR_PIXELS];
    let mut f = Animator::new();
    f.render_effect(Effect::TheFuzz, 0, 100, &mut p);
    assert!(p[..5].iter().all(|px| *px == [100, 0, 0]));
    assert!(p[5..].iter().all(|px| *px == [0; 3]));
    for _ in 1..64 {
        f.render_effect(Effect::TheFuzz, 0, 100, &mut p);
    }
    f.render_effect(Effect::TheFuzz, 0, 100, &mut p);
    assert!(p[..5].iter().all(|px| *px == [0; 3]));
    assert!(p[5..].iter().all(|px| *px == [0, 0, 100]));

    // PersonalScan uses the supplied hue and stays within bounds.
    let mut s = Animator::new();
    s.render_effect(Effect::PersonalScan, 86, 200, &mut p);
    assert_eq!(p[0], [0, 200, 0]);
}

#[test]
fn effect_step_cycles_17_visible_looks_and_skips_retired_ids() {
    let expected = [
        Effect::Off,
        Effect::Solid,
        Effect::Battery,
        Effect::Fire,
        Effect::Breathe,
        Effect::Expand,
        Effect::Sparkle,
        Effect::Comet,
        Effect::Wave,
        Effect::Classic,
        Effect::RainbowBar,
        Effect::TheFuzz,
        Effect::PersonalScan,
        Effect::Temper,
        Effect::Interference,
        Effect::EddyCurrent,
        Effect::Weld,
    ];
    let mut cur = Effect::Off;
    for &exp in &expected {
        assert_eq!(cur, exp);
        cur = cur.next();
    }
    assert_eq!(cur, Effect::Off);
    for &exp in expected.iter().rev() {
        cur = cur.prev();
        assert_eq!(cur, exp);
    }
    assert_eq!(cur, Effect::Off);

    for retired in [
        Effect::KnightRider,
        Effect::Rainbow,
        Effect::Implode,
        Effect::Police,
        Effect::RainbowScan,
        Effect::RainbowMirror,
        Effect::Scroll120,
        Effect::ComplementaryWave,
    ] {
        assert!(expected.contains(&retired.next()), "{retired:?}.next()");
        assert!(expected.contains(&retired.prev()), "{retired:?}.prev()");
    }
}

#[test]
fn battery_fallback_scales_uniformly_without_treating_intensity_as_percent() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    for intensity in [1u8, 30, 50, 90, 200] {
        a.render_effect(Effect::Battery, 0, intensity, &mut p);
        assert_eq!(
            p,
            [hsv_to_rgb(86, intensity); BAR_PIXELS],
            "intensity {intensity}"
        );
    }
}

#[test]
fn four_originals_animate_within_intensity_bounds() {
    let originals = [
        Effect::Temper,
        Effect::Interference,
        Effect::EddyCurrent,
        Effect::Weld,
    ];
    for effect in originals {
        let mut a = Animator::new();
        let mut p = [[0; 3]; BAR_PIXELS];
        let mut first = None;
        let mut changed = false;
        let mut max_channel = 0u8;
        for _ in 0..64 {
            a.render_effect(effect, 123, 200, &mut p);
            for px in p {
                for ch in px {
                    assert!(ch <= 200, "{effect:?} exceeded intensity: {ch}");
                    max_channel = max_channel.max(ch);
                }
            }
            if let Some(prev) = first {
                if prev != p {
                    changed = true;
                }
            } else {
                first = Some(p);
            }
        }
        assert!(changed, "{effect:?} stayed static across 64 ticks");
        assert!(max_channel > 40, "{effect:?} too dim: max={max_channel}");
    }
}

#[test]
fn special_surfdado_and_alcm_renderers_match_spec() {
    let mut a = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];

    // Flywheel cycles 0..10 in R, then G, then B.
    for expected in [[100, 0, 0], [0, 100, 0], [0, 0, 100]] {
        for pos in 0..BAR_PIXELS {
            a.render_flywheel_with_step(100, StepOrder::AdvanceAfter, &mut p);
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
}

#[test]
fn fire_has_thermal_gradient_and_sparkle_fades_smoothly() {
    let hold = RenderOptions::new(StepOrder::Hold, Direction::Normal);
    let advance = RenderOptions::new(StepOrder::AdvanceBefore, Direction::Normal);
    let mut fire = Animator::new();
    let mut p = [[0; 3]; BAR_PIXELS];
    fire.render_effect_with_step(Effect::Fire, 0, 200, hold, Some(&mut p));
    // Base is hotter (brighter amber/yellow) than tips.
    let base_luma = u16::from(p[0][0]) + u16::from(p[0][1]) + u16::from(p[0][2]);
    let tip_luma = u16::from(p[9][0]) + u16::from(p[9][1]) + u16::from(p[9][2]);
    assert!(
        base_luma > tip_luma,
        "base {p:?} should be brighter than tip"
    );
    // Fire uses warm red/orange/amber (no blue channel).
    assert!(
        p.iter().all(|px| px[2] == 0),
        "unexpected blue in fire: {p:?}"
    );

    let mut sparkle = Animator::new();
    let mut s0 = [[0; 3]; BAR_PIXELS];
    let mut s1 = [[0; 3]; BAR_PIXELS];
    sparkle.render_effect_with_step(Effect::Sparkle, 40, 200, hold, Some(&mut s0));
    sparkle.render_effect_with_step(Effect::Sparkle, 40, 200, advance, Some(&mut s1));
    let max0 = s0.iter().flat_map(|px| px.iter()).copied().max().unwrap();
    let max1 = s1.iter().flat_map(|px| px.iter()).copied().max().unwrap();
    assert!(
        max1 < max0,
        "sparkle should fade between retriggers: {max0} -> {max1}"
    );
    assert!(
        s0.iter()
            .zip(s1.iter())
            .all(|(a, b)| (*a == [0; 3]) == (*b == [0; 3])),
        "sparkle pixel mask must stay fixed during fade"
    );
}

#[test]
fn render_options_fit_in_one_byte() {
    assert_eq!(core::mem::size_of::<StepOrder>(), 1);
    assert_eq!(core::mem::size_of::<Direction>(), 1);
    assert_eq!(core::mem::size_of::<RenderOptions>(), 1);
}

#[test]
fn typed_sparkle_keeps_rng_timing_when_hidden() {
    let mut visible = Animator {
        phase: 15,
        ..Animator::new()
    };
    let mut hidden = visible;
    for (step, phase, random, lit_pixel, value) in [
        (StepOrder::Hold, 15, 0xace1, 3, 0),
        (StepOrder::AdvanceBefore, 16, 0xd30f, 5, 255),
        // AdvanceAfter uses the old phase (16), but the new random value.
        (StepOrder::AdvanceAfter, 17, 0xf1a5, 7, 255),
        (StepOrder::Hold, 17, 0xf1a5, 7, 238),
        (StepOrder::AdvanceBefore, 18, 0xf1a5, 7, 221),
    ] {
        let options = RenderOptions::new(step, Direction::Normal);
        let mut pixels = [[255; 3]; BAR_PIXELS];
        visible.render_effect_with_step(Effect::Sparkle, 0, 255, options, Some(&mut pixels));
        hidden.render_effect_with_step(Effect::Sparkle, 0, 255, options, None);
        let mut expected_pixels = [[0; 3]; BAR_PIXELS];
        expected_pixels[lit_pixel] = [value, 0, 0];
        assert_eq!(visible.phase, phase, "{step:?}");
        assert_eq!(visible.random, random, "{step:?}");
        assert_eq!(hidden, visible, "{step:?}");
        assert_eq!(pixels, expected_pixels, "{step:?}");
    }
}

#[test]
fn paced_render_holds_state_until_advance_is_true() {
    let hold = RenderOptions::new(StepOrder::Hold, Direction::Normal);
    let advance = RenderOptions::new(StepOrder::AdvanceBefore, Direction::Normal);
    for effect in [
        Effect::RainbowBar,
        Effect::Fire,
        Effect::Sparkle,
        Effect::Temper,
    ] {
        let mut paced = Animator::new();
        let mut first = [[0; 3]; BAR_PIXELS];
        let mut held = [[0; 3]; BAR_PIXELS];
        let mut next = [[0; 3]; BAR_PIXELS];

        paced.render_effect_with_step(effect, 80, 200, hold, Some(&mut first));
        for _ in 0..5 {
            paced.render_effect_with_step(effect, 80, 200, hold, Some(&mut held));
            assert_eq!(held, first, "{effect:?} drifted while held");
        }
        paced.render_effect_with_step(effect, 80, 200, advance, Some(&mut next));
        assert_eq!(paced.phase(), 1, "{effect:?} must advance phase once");
        if effect == Effect::Temper {
            // Temper's 125 Hz subphase step (218) rolls its high byte on tick 2.
            paced.render_effect_with_step(effect, 80, 200, advance, Some(&mut next));
            assert_eq!(paced.phase(), 2);
            assert_ne!(next, first, "{effect:?} did not advance across two ticks");
        } else if effect != Effect::Sparkle {
            assert_ne!(next, first, "{effect:?} did not advance on AdvanceBefore");
        }
    }

    let mut fw = Animator::new();
    let mut a = [[0; 3]; BAR_PIXELS];
    let mut b = [[0; 3]; BAR_PIXELS];
    fw.render_flywheel_with_step(100, StepOrder::Hold, &mut a);
    for _ in 0..5 {
        fw.render_flywheel_with_step(100, StepOrder::Hold, &mut b);
        assert_eq!(b, a);
    }
    fw.render_flywheel_with_step(100, StepOrder::AdvanceBefore, &mut b);
    assert_eq!(fw.phase(), 1);
    assert_ne!(b, a);
}

#[cfg(not(target_arch = "arm"))]
mod properties;
