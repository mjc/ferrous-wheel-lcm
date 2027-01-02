//! Golden frame hashes recorded independently from main at 87b1442 (125 Hz animations).
use lcm_core::anim::{Animator, BAR_PIXELS, Direction, Effect, RenderOptions, StepOrder};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

fn hash_frame(hash: &mut u64, pixels: &[[u8; 3]; BAR_PIXELS]) {
    for pixel in pixels {
        hash_bytes(hash, pixel);
    }
}

#[expect(
    clippy::expect_used,
    reason = "a missing stable wire ID must fail this test"
)]
fn effect(id: u8) -> Effect {
    Effect::from_wire_id(id).expect("every stable effect ID is defined")
}

fn advance_after(flip: bool) -> RenderOptions {
    RenderOptions::new(StepOrder::AdvanceAfter, Direction::from_flip(flip))
}

#[test]
fn every_effect_matches_old_behavior_at_representative_phases() {
    let phases = [0, 1, 7, 31, 63, 127, 191, 255];
    let intensities = [0, 1, 63, 127, 200, 255];
    let mut hash = FNV_OFFSET;

    for id in 0..Effect::COUNT {
        for (phase_index, &phase) in phases.iter().enumerate() {
            let selected_effect = effect(id);
            let hue = 13u8.wrapping_add(id.wrapping_mul(37)).wrapping_add(phase);
            let intensity = intensities[(usize::from(id) + phase_index) % intensities.len()];
            let flip = (usize::from(id) + phase_index) % 2 != 0;
            let options = advance_after(flip);
            let mut animator = Animator::new();
            let mut pixels = [[0xa5, 0x5a, 0xc3]; BAR_PIXELS];

            for _ in 0..phase {
                animator.render_effect_with_step(selected_effect, hue, intensity, options, None);
            }
            animator.render_effect_with_step(
                selected_effect,
                hue,
                intensity,
                options,
                Some(&mut pixels),
            );

            hash_bytes(&mut hash, &[id, phase, hue, intensity, u8::from(flip)]);
            hash_frame(&mut hash, &pixels);
        }
    }

    assert_eq!(hash, 0xa178_b8d5_1e39_e1db);
}

#[test]
fn hidden_fire_and_sparkle_ticks_preserve_pixels_and_rng_behavior() {
    let mut animator = Animator::new();
    let mut pixels = [[0x39, 0x72, 0xb4]; BAR_PIXELS];
    let mut hash = FNV_OFFSET;

    for tick in 0..1024u16 {
        let id = if tick % 5 < 3 { 4 } else { 9 };
        let hue = (tick as u8).wrapping_mul(19);
        let intensity = 211u8.wrapping_sub(tick as u8);
        let flip = tick & 1 != 0;
        animator.render_effect_with_step(effect(id), hue, intensity, advance_after(flip), None);

        if tick % 17 == 0 {
            hash_bytes(&mut hash, &[id, tick as u8, (tick >> 8) as u8]);
            hash_frame(&mut hash, &pixels);
        }
    }

    for id in [4, 9, 4, 9] {
        animator.render_effect_with_step(
            effect(id),
            73,
            197,
            advance_after(id == 9),
            Some(&mut pixels),
        );
        hash_bytes(&mut hash, &[id]);
        hash_frame(&mut hash, &pixels);
    }

    assert_eq!(hash, 0xfade_11fc_6bc0_ac2c);
}

#[test]
fn mixed_visible_and_hidden_sequence_matches_old_behavior() {
    let mut animator = Animator::new();
    let mut pixels = [[0; 3]; BAR_PIXELS];
    let mut hash = FNV_OFFSET;

    for tick in 0..768u16 {
        let id = ((tick.wrapping_mul(17) + tick / 7) % 25) as u8;
        let hue = (tick as u8).wrapping_mul(43).wrapping_add(9);
        let intensity = (tick as u8).wrapping_mul(29).wrapping_add(51);
        let flip = tick % 3 == 1;
        let draw = tick % 4 != 0;
        animator.render_effect_with_step(
            effect(id),
            hue,
            intensity,
            advance_after(flip),
            draw.then_some(&mut pixels),
        );

        if draw {
            hash_bytes(&mut hash, &[id, tick as u8, hue, intensity, u8::from(flip)]);
            hash_frame(&mut hash, &pixels);
        }
    }

    assert_eq!(hash, 0x3ab3_2e84_6ca4_dda0);
}
