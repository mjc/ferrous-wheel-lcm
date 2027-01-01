//! Compact Thumb-1 integer procedural renderers for the four Ferrous Wheel
//! original time-based patterns (zero float, zero division, zero 64-bit multiply,
//! zero panic).

use super::{color::gain_q8, scale_u8, tri_wave};

/// Shared RGB palette for `Temper`, `Interference`, `EddyCurrent`, and `Weld`.
const PAL: [[u8; 3]; 13] = [
    [4, 6, 20],      // 0: deep midnight background
    [255, 242, 179], // 1: temper white-gold
    [255, 142, 26],  // 2: temper amber / weld spark
    [201, 50, 105],  // 3: temper plum
    [51, 43, 187],   // 4: temper indigo
    [73, 120, 255],  // 5: temper cool echo blue
    [100, 57, 253],  // 6: interference negative lobe
    [30, 215, 255],  // 7: interference positive lobe
    [164, 235, 255], // 8: interference crest highlight
    [27, 239, 209],  // 9: eddy current forward teal
    [227, 44, 159],  // 10: eddy current reverse magenta
    [255, 251, 218], // 11: eddy white-hot overlap / weld arc
    [198, 50, 9],    // 12: weld hot trail
];

/// Spark directions by launch index: set bits travel backward along the bar.
/// The seven set/clear positions encode the alternating trail handedness used by Weld.
const WELD_SPARK_BACKWARD_MASK: u8 = 0b1001001;

#[inline(always)]
fn saturate_i32_to_u8(value: i32) -> u8 {
    if value <= 0 {
        0
    } else if value >= 255 {
        255
    } else {
        value.to_le_bytes()[0]
    }
}

#[inline(always)]
fn saturate_u16_to_u8(value: u16) -> u8 {
    if value >= 255 {
        255
    } else {
        value.to_le_bytes()[0]
    }
}

#[inline(never)]
fn scale_s4_position(position: u8, scale: u8) -> u8 {
    let scaled_position = (u16::from(position) * u16::from(scale)) >> 4;
    saturate_u16_to_u8(scaled_position)
}

#[inline(never)]
fn square_intensity(intensity: u8) -> u8 {
    scale_u8(intensity, intensity)
}

/// Rise by 16 per step, saturating at full brightness after 16 steps.
#[inline(always)]
fn ramp_s4_to_u8(value: i32) -> u8 {
    if value <= 0 {
        0
    } else if value >= 16 {
        255
    } else {
        (value << 4).to_le_bytes()[0]
    }
}

/// Squared tent falloff centered at zero. All distances are below 512 in magnitude.
#[inline(never)]
fn squared_tent_falloff(distance: i32, steepness: u8) -> u8 {
    let falloff = (distance.unsigned_abs() * u32::from(steepness)) >> 4;
    if falloff >= 255 {
        0
    } else {
        square_intensity(255 - falloff.to_le_bytes()[0])
    }
}

/// Packed RGB channels accumulated with saturating palette blends.
struct RgbAccumulator(u32);

impl RgbAccumulator {
    #[inline(always)]
    fn background() -> Self {
        Self(u32::from_le_bytes([PAL[0][0], PAL[0][1], PAL[0][2], 0]))
    }

    /// Blend one palette entry at the given strength, saturating each channel.
    #[inline(never)]
    fn add_palette(&mut self, palette_index: u8, strength: u8) {
        let Some(palette_rgb) = PAL.get(usize::from(palette_index)) else {
            return;
        };
        let gain = gain_q8(strength);
        let mut channels = self.0.to_le_bytes();
        for (channel, &component) in channels.iter_mut().zip(palette_rgb) {
            let scaled = (u32::from(component) * gain).to_le_bytes()[1];
            *channel = channel.saturating_add(scaled);
        }
        self.0 = u32::from_le_bytes(channels);
    }
}

#[inline(always)]
fn distance_from_temper_center(position: u8) -> u8 {
    if position >= 5 {
        position - 5
    } else {
        4 - position
    }
}

/// Render a pixel from one of the four original effects.
#[inline(always)]
pub(super) fn original_pixel(effect: super::Effect, pos: u8, phase: u8, intensity: u8) -> [u8; 3] {
    let mut accumulator = RgbAccumulator::background();
    match effect {
        super::Effect::Temper => {
            let distance = distance_from_temper_center(pos);
            let local_phase = phase.wrapping_sub(distance.wrapping_mul(11 + (distance << 1)));
            let palette_position = (u16::from(local_phase) * 50) >> 4;
            let heat_curve = square_intensity(255 - saturate_u16_to_u8(palette_position >> 1));
            let heat_brightness = scale_u8(
                20 + scale_u8(235, heat_curve),
                if local_phase >= 16 {
                    255
                } else {
                    local_phase << 4
                },
            );
            let palette_coordinate = saturate_u16_to_u8(palette_position);
            let palette_segment = palette_coordinate >> 6;
            let segment_fraction = (palette_coordinate & 63) << 2;
            accumulator.add_palette(
                palette_segment + 1,
                scale_u8(heat_brightness, 255 - segment_fraction),
            );
            accumulator.add_palette(
                (palette_segment + 2).min(4),
                scale_u8(heat_brightness, segment_fraction),
            );
            accumulator.add_palette(
                5,
                scale_u8(
                    squared_tent_falloff(
                        i32::from(local_phase) - (174 - i32::from(distance) * 18),
                        147,
                    ),
                    163,
                ),
            );
        }
        super::Effect::Interference => {
            let spatial_offset = i32::from(pos) * 36 - 162;
            let phase_value = i32::from(phase);
            let forward_phase = (spatial_offset - (phase_value << 1)).to_le_bytes()[0];
            let offset_phase = (spatial_offset + (spatial_offset >> 3) + phase_value * 3 + 64)
                .to_le_bytes()[0];
            let forward_wave = tri_wave(forward_phase.wrapping_shl(1));
            let offset_wave = tri_wave(offset_phase.wrapping_shl(1));
            let signed_forward_wave = if forward_phase & 0x80 == 0 {
                i32::from(forward_wave)
            } else {
                -i32::from(forward_wave)
            };
            let signed_offset_wave = if offset_phase & 0x80 == 0 {
                i32::from(offset_wave)
            } else {
                -i32::from(offset_wave)
            };
            let combined_wave = (signed_forward_wave + signed_offset_wave) >> 1;
            let lobe_strength = scale_s4_position(
                square_intensity(combined_wave.unsigned_abs().to_le_bytes()[0]),
                21,
            );
            let wave_overlap = scale_u8(forward_wave, offset_wave);
            accumulator.add_palette(if combined_wave < 0 { 6 } else { 7 }, lobe_strength);
            accumulator.add_palette(
                8,
                scale_u8(square_intensity(square_intensity(wave_overlap)), 189),
            );
        }
        super::Effect::EddyCurrent => {
            let phase_offset = pos.wrapping_mul(26);
            let forward_current = square_intensity(
                255 - scale_s4_position(phase.wrapping_sub(phase_offset), 31),
            );
            let reverse_current = square_intensity(
                255 - scale_s4_position(phase.wrapping_add(phase_offset).wrapping_add(51), 31),
            );
            accumulator.add_palette(9, forward_current);
            accumulator.add_palette(10, reverse_current);
            accumulator.add_palette(11, scale_s4_position(forward_current.min(reverse_current), 23));
        }
        super::Effect::Weld => {
            let arc_position = ((i32::from(phase) * 13) >> 4) - 24;
            let pixel_position = i32::from(pos) * 16;
            let arc_distance = arc_position - pixel_position;
            let trail_heat = scale_u8(
                square_intensity(255 - saturate_i32_to_u8(arc_distance << 2)),
                ramp_s4_to_u8(arc_distance),
            );
            accumulator.add_palette(12, trail_heat);
            accumulator.add_palette(11, squared_tent_falloff(arc_distance, 159));
            // Spark launch n is visible on phases 29+27n through 63+27n inclusive.
            // Windows overlap only their immediate neighbours.
            for launch_index in 0..7u8 {
                let spark_age = phase.wrapping_sub(28 + launch_index * 27);
                if (1..=35).contains(&spark_age) {
                    let spread =
                        (i32::from(spark_age) * (150 + i32::from(launch_index & 3) * 15)) >> 5;
                    let spark_moves_backward = (WELD_SPARK_BACKWARD_MASK >> launch_index) & 1 != 0;
                    let spark_position = if spark_moves_backward {
                        arc_position - spread
                    } else {
                        arc_position + spread
                    };
                    let spark_fade = scale_u8(255 - spark_age * 7, 166);
                    let spark_distance = pixel_position - spark_position;
                    accumulator.add_palette(
                        2,
                        scale_u8(squared_tent_falloff(spark_distance, 212), spark_fade),
                    );
                }
            }
        }
        _ => return [0; 3],
    }
    scale_rgb(accumulator.0, intensity)
}

#[inline(always)]
fn scale_rgb(acc: u32, intensity: u8) -> [u8; 3] {
    // Same fixed-point gain as scale_u8. Each product fits in 16 bits
    // (255 * 256), so red and blue can share one multiply without carries.
    let gain = gain_q8(intensity);
    let rb = ((acc & 0x00ff_00ff) * gain).to_le_bytes();
    let green = ((acc & 0xff00) * gain).to_le_bytes();
    [rb[1], green[2], rb[3]]
}

#[cfg(test)]
#[test]
fn packed_gain_matches_independent_channel_scaling() {
    for level in 0..=u8::MAX {
        for x in 0..=u8::MAX {
            let rgb = [x, x.rotate_left(3), !x];
            let packed = u32::from_le_bytes([rgb[0], rgb[1], rgb[2], 0]);
            assert_eq!(scale_rgb(packed, level), rgb.map(|v| scale_u8(v, level)));
        }
    }
}
