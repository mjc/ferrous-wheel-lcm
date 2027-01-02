use super::*;
use crate::Percent;
use crate::strategies::{arb_effect, arb_footpad_state};
use proptest::prelude::*;

fn arb_pixels() -> impl Strategy<Value = [[u8; 3]; BAR_PIXELS]> {
    prop::array::uniform10(prop::array::uniform3(any::<u8>()))
}

fn arb_step_order() -> impl Strategy<Value = StepOrder> {
    prop_oneof![
        Just(StepOrder::Hold),
        Just(StepOrder::AdvanceBefore),
        Just(StepOrder::AdvanceAfter),
    ]
}

proptest! {
    #[test]
    fn scale_u8_endpoints_monotonic_and_error_bound(
        val1 in any::<u8>(),
        val2 in any::<u8>(),
        s1 in any::<u8>(),
        s2 in any::<u8>(),
    ) {
        let (vlo, vhi) = if val1 <= val2 { (val1, val2) } else { (val2, val1) };
        let (slo, shi) = if s1 <= s2 { (s1, s2) } else { (s2, s1) };

        prop_assert_eq!(scale_u8(val1, 0), 0);
        prop_assert_eq!(scale_u8(0, s1), 0);
        prop_assert_eq!(scale_u8(val1, 255), val1);
        prop_assert!(scale_u8(val1, s1) <= val1);

        // Monotonic in both value and scale.
        prop_assert!(scale_u8(vlo, s1) <= scale_u8(vhi, s1));
        prop_assert!(scale_u8(val1, slo) <= scale_u8(val1, shi));

        // Tracks floor(val * scale / 255) within 1 LSB.
        let exact = u16::from(val1) * u16::from(s1) / 255;
        let got = u16::from(scale_u8(val1, s1));
        prop_assert!(got.abs_diff(exact) <= 1, "val={val1} scale={s1} got={got} exact={exact}");
    }

    #[test]
    fn tri_wave_range_symmetry_and_parity(phase in any::<u8>()) {
        let w = tri_wave(phase);
        prop_assert_eq!(w % 2, 0);
        prop_assert!(w <= 254);
        prop_assert_eq!(w, tri_wave(u8::MAX - phase));
        if phase < 128 {
            prop_assert_eq!(w, phase * 2);
        } else {
            prop_assert_eq!(w, (u8::MAX - phase) * 2);
        }
    }

    #[test]
    fn scale_pct_to_u8_clamps_and_matches_division(p1 in any::<u8>(), p2 in any::<u8>()) {
        let (lo, hi) = if p1 <= p2 { (p1, p2) } else { (p2, p1) };
        let expected = (u16::from(p1.min(100)) * 255 / 100) as u8;
        let p1 = Percent::try_new(p1.min(100)).expect("clamped test percentage");
        prop_assert_eq!(scale_pct_to_u8(p1), expected);
        prop_assert!(scale_pct_to_u8(Percent::try_new(lo.min(100)).expect("range")) <= scale_pct_to_u8(Percent::try_new(hi.min(100)).expect("range")));
    }

    #[test]
    fn hsv_to_rgb_preserves_value_and_full_saturation(hue in any::<u8>(), val in any::<u8>()) {
        let rgb = hsv_to_rgb(hue, val);
        let max_ch = rgb[0].max(rgb[1]).max(rgb[2]);
        let min_ch = rgb[0].min(rgb[1]).min(rgb[2]);
        prop_assert_eq!(max_ch, val);
        prop_assert_eq!(min_ch, 0);
        prop_assert_eq!(hsv_to_rgb(hue, 0), [0; 3]);
    }

    #[test]
    fn fill_range_and_fill_bar_partition_pixels(
        mut pixels in arb_pixels(),
        start in any::<u8>(),
        end in any::<u8>(),
        color in prop::array::uniform3(any::<u8>()),
    ) {
        fill_range(&mut pixels, start, end, color);
        for (idx, px) in pixels.iter().enumerate() {
            let inside = idx >= usize::from(start) && idx < usize::from(end);
            prop_assert_eq!(*px, if inside { color } else { [0; 3] });
        }

        let mut via_bar = [[9u8; 3]; BAR_PIXELS];
        let mut via_range = [[7u8; 3]; BAR_PIXELS];
        fill_bar(&mut via_bar, end, color);
        fill_range(&mut via_range, 0, end, color);
        prop_assert_eq!(via_bar, via_range);
    }

    #[test]
    fn pulse_half_bounds(intensity in any::<u8>(), phase in any::<u8>()) {
        let out = pulse_half(intensity, phase);
        prop_assert!(out >= scale_u8(intensity, 128));
        prop_assert!(out <= intensity);
        prop_assert_eq!(pulse_half(0, phase), 0);
        prop_assert_eq!(pulse_half(intensity, phase), pulse_half(intensity, u8::MAX - phase));
    }

    #[test]
    fn decay_pixels_invariants(mut pixels in arb_pixels()) {
        let before = pixels;
        decay_pixels(&mut pixels);
        for (old_px, new_px) in before.iter().zip(pixels.iter()) {
            for (&old_ch, &new_ch) in old_px.iter().zip(new_px.iter()) {
                if old_ch == 0 {
                    prop_assert_eq!(new_ch, 0);
                } else {
                    prop_assert!(new_ch < old_ch);
                }
            }
        }
    }

    #[test]
    fn effect_step_is_cyclic_bijection(effect in arb_effect()) {
        const HIDDEN: u32 =
            (1 << 3) | (1 << 5) | (1 << 8) | (1 << 11) | (1 << 14) | (1 << 15) | (1 << 18) | (1 << 19);
        let visible_count = (0..Effect::COUNT)
            .filter(|&id| HIDDEN & (1u32 << id) == 0)
            .count();
        prop_assert_eq!(effect.step(true), effect.next());
        prop_assert_eq!(effect.step(false), effect.prev());
        prop_assert_eq!(HIDDEN & (1u32 << effect.next().id()), 0);
        prop_assert_eq!(HIDDEN & (1u32 << effect.prev().id()), 0);

        if HIDDEN & (1u32 << effect.id()) == 0 {
            prop_assert_eq!(effect.next().prev(), effect);
            prop_assert_eq!(effect.prev().next(), effect);

            let mut cur = effect;
            for _ in 0..visible_count {
                cur = cur.next();
            }
            prop_assert_eq!(cur, effect);
        }
    }

    #[test]
    fn animator_sequence_bounds_saturation_and_hidden_equivalence(
        ops in prop::collection::vec((arb_effect(), any::<u8>(), any::<u8>(), any::<bool>()), 0..48),
    ) {
        let mut visible = Animator::new();
        let mut hidden = Animator::new();
        let mut pixels = [[255u8; 3]; BAR_PIXELS];

        for (effect, hue, intensity, flip) in ops {
            let prev_phase = visible.phase();
            visible.render_effect_oriented(effect, hue, intensity, flip, &mut pixels);
            hidden.advance(effect);

            prop_assert_eq!(visible, hidden);
            prop_assert_eq!(visible.phase(), prev_phase.wrapping_add(1));

            for px in pixels {
                let max_ch = px[0].max(px[1]).max(px[2]);
                let min_ch = px[0].min(px[1]).min(px[2]);
                prop_assert!(max_ch <= intensity);
                if effect.id() < Effect::Temper.id() {
                    prop_assert_eq!(min_ch, 0);
                }
                if intensity == 0 {
                    prop_assert_eq!(px, [0; 3]);
                }
            }
        }
    }

    #[test]
    fn typed_effect_matches_legacy_renderers(
        phase in any::<u8>(),
        random in any::<u16>(),
        subphase in any::<u16>(),
        initial_pixels in arb_pixels(),
        ticks in prop::collection::vec(
            (
                arb_effect(), any::<u8>(), any::<u8>(),
                any::<u8>(), any::<bool>(), any::<bool>(),
            ),
            1..48,
        ),
    ) {
        let mut typed = Animator { phase, random, subphase };
        let mut legacy = typed;
        for (effect, hue, intensity, flags, advance_after, visible) in ticks {
            let flip = flags & ANIM_FLIP != 0;
            let advance_before = flags & ANIM_ADVANCE_BEFORE != 0;
            let step = if advance_after {
                StepOrder::AdvanceAfter
            } else if advance_before {
                StepOrder::AdvanceBefore
            } else {
                StepOrder::Hold
            };
            let direction = if flip { Direction::Flipped } else { Direction::Normal };
            let mut typed_pixels = initial_pixels;
            let mut legacy_pixels = initial_pixels;
            let mut draw_only = typed;
            let mut draw_only_pixels = initial_pixels;

            typed.render_effect_with_step(
                effect, hue, intensity, RenderOptions::new(step, direction),
                visible.then_some(&mut typed_pixels),
            );
            if advance_after {
                legacy.render_or_advance_oriented(
                    effect, hue, intensity, flip, visible, &mut legacy_pixels,
                );
            } else {
                legacy.render_or_advance_paced(
                    effect, hue, intensity, flags, visible, &mut legacy_pixels,
                );
            }
            prop_assert_eq!(typed, legacy);
            prop_assert_eq!(typed_pixels, legacy_pixels);
            if !visible {
                prop_assert_eq!(typed_pixels, initial_pixels);
                continue;
            }
            match (step, flip) {
                (StepOrder::AdvanceAfter, false) => {
                    draw_only.render_effect(effect, hue, intensity, &mut draw_only_pixels);
                }
                (StepOrder::AdvanceAfter, true) => {
                    draw_only.render_effect_oriented(
                        effect, hue, intensity, true, &mut draw_only_pixels,
                    );
                }
                (_, false) => {
                    draw_only.render_effect_paced(
                        effect, hue, intensity, advance_before, &mut draw_only_pixels,
                    );
                }
                (_, true) => continue,
            }
            prop_assert_eq!(typed, draw_only);
            prop_assert_eq!(typed_pixels, draw_only_pixels);
        }
    }

    #[test]
    fn flip_bar_reverses_oriented_effects_at_any_phase(
        effect in prop_oneof![
            Just(Effect::RainbowBar), Just(Effect::Scroll120), Just(Effect::Comet), Just(Effect::Fire),
        ],
        phase in any::<u8>(),
        step in arb_step_order(),
        hue in any::<u8>(),
        intensity in any::<u8>(),
    ) {
        let mut normal = Animator { phase, ..Animator::new() };
        let mut flipped = normal;
        let mut p_norm = [[0; 3]; BAR_PIXELS];
        let mut p_flip = [[0; 3]; BAR_PIXELS];
        normal.render_effect_with_step(
            effect, hue, intensity, RenderOptions::new(step, Direction::Normal), Some(&mut p_norm),
        );
        flipped.render_effect_with_step(
            effect, hue, intensity, RenderOptions::new(step, Direction::Flipped), Some(&mut p_flip),
        );
        prop_assert_eq!(normal, flipped);
        for i in 0..BAR_PIXELS {
            prop_assert_eq!(p_flip[i], p_norm[BAR_PIXELS - 1 - i]);
        }
    }

    #[test]
    fn retired_aliases_and_expand_symmetry(
        steps in 0u8..64,
        hue in any::<u8>(),
        intensity in any::<u8>(),
    ) {
        let mut mirror = Animator::new();
        let mut bar = Animator::new();
        let mut expand = Animator::new();
        let mut implode = Animator::new();
        for _ in 0..steps {
            mirror.advance(Effect::RainbowMirror);
            bar.advance(Effect::RainbowBar);
            expand.advance(Effect::Expand);
            implode.advance(Effect::Implode);
        }
        let mut pm = [[0; 3]; BAR_PIXELS];
        let mut pb = [[0; 3]; BAR_PIXELS];
        let mut pe = [[0; 3]; BAR_PIXELS];
        let mut pi = [[0; 3]; BAR_PIXELS];
        mirror.render_effect(Effect::RainbowMirror, hue, intensity, &mut pm);
        bar.render_effect(Effect::RainbowBar, hue, intensity, &mut pb);
        expand.render_effect(Effect::Expand, hue, intensity, &mut pe);
        implode.render_effect(Effect::Implode, hue, intensity, &mut pi);
        prop_assert_eq!(pm, pb);
        prop_assert_eq!(pi, pe);
        // center_dist(pos) maps 0..=4 -> 4..=0 and 5..=9 -> 0..=4, symmetric between 4 and 5.
        for i in 0..5 {
            prop_assert_eq!(pe[i], pe[BAR_PIXELS - 1 - i]);
        }
    }

    #[test]
    fn special_renderers_satisfy_layout_and_bound_invariants(
        pads in arb_footpad_state(),
        phase in any::<u8>(),
        intensity in any::<u8>(),
    ) {
        let mut a = Animator::new();
        let mut p = [[77u8; 3]; BAR_PIXELS];

        a.render_handtest_idle(pads, phase, intensity, &mut p);
        let expected_pulse = pulse_half(intensity, phase);
        prop_assert!(p[3..7].iter().all(|px| *px == [expected_pulse, expected_pulse >> 1, 0]));
        prop_assert_eq!(p[0], if pads.id() & 1 != 0 { [0, 0, intensity] } else { [0; 3] });
        prop_assert_eq!(p[9], if pads.id() & 2 != 0 { [0, 0, intensity] } else { [0; 3] });
        prop_assert_eq!(p[1], [0; 3]);
        prop_assert_eq!(p[2], [0; 3]);
        prop_assert_eq!(p[7], [0; 3]);
        prop_assert_eq!(p[8], [0; 3]);
    }

    #[test]
    fn typed_flywheel_matches_legacy_and_lights_single_pixel(
        mut phase in any::<u8>(),
        steps in prop::collection::vec((arb_step_order(), any::<u8>()), 1..90),
    ) {
        let mut typed = Animator { phase, ..Animator::new() };
        let mut legacy = typed;
        let mut typed_pixels = [[0; 3]; BAR_PIXELS];
        let mut legacy_pixels = typed_pixels;
        for (step, intensity) in steps {
            typed.render_flywheel_with_step(intensity, step, &mut typed_pixels);
            match step {
                StepOrder::Hold => {
                    legacy.render_flywheel_paced(intensity, false, &mut legacy_pixels);
                }
                StepOrder::AdvanceBefore => {
                    legacy.render_flywheel_paced(intensity, true, &mut legacy_pixels);
                }
                StepOrder::AdvanceAfter => {
                    legacy.render_flywheel(intensity, &mut legacy_pixels);
                }
            }
            prop_assert_eq!(typed, legacy);
            prop_assert_eq!(typed_pixels, legacy_pixels);

            let next_phase = phase.wrapping_add(1);
            let paint_phase = if step == StepOrder::AdvanceBefore { next_phase } else { phase };
            let expected_pos = usize::from(paint_phase % 10);
            let expected_ch = usize::from((paint_phase / 10) % 3);
            let mut expected_px = [0u8; 3];
            expected_px[expected_ch] = intensity;
            for (idx, px) in typed_pixels.iter().enumerate() {
                prop_assert_eq!(*px, if idx == expected_pos { expected_px } else { [0; 3] });
            }
            if step != StepOrder::Hold {
                phase = next_phase;
            }
            prop_assert_eq!(typed.phase(), phase);
        }
    }
}
