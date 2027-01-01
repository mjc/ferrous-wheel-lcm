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

/// Saturating ramp with a slope in sixteenths. Distances stay below 512
/// and the largest slope is 212, so the product fits in a single word.
#[inline(never)]
fn ramp_q4(x: u32, slope: u32) -> u8 {
    let v = (x * slope) >> 4;
    v.min(255).to_le_bytes()[0]
}

#[inline(never)]
fn sq(x: u8) -> u8 {
    scale_u8(x, x)
}

/// Fade in by 16 levels per step, clamped at both ends.
#[inline(always)]
fn ramp16(x: i32) -> u8 {
    if x <= 0 {
        0
    } else if x >= 16 {
        255
    } else {
        (x << 4).to_le_bytes()[0]
    }
}

/// Squared falloff from a peak at distance zero.
#[inline(never)]
fn peak(distance: i32, slope: u32) -> u8 {
    sq(255 - ramp_q4(distance.unsigned_abs(), slope))
}

/// Add palette entry `id` scaled by `s` onto packed RGB `acc`, saturating each channel.
#[inline(never)]
fn ap(acc: u32, id: u8, s: u8) -> u32 {
    let Some(rgb) = PAL.get(usize::from(id)) else {
        return acc;
    };
    let gain = gain_q8(s);
    let mut out = 0u32;
    let mut shift = 0u32;
    for &p in rgb {
        let ch =
            (acc >> shift).to_le_bytes()[0].saturating_add((u32::from(p) * gain).to_le_bytes()[1]);
        out |= u32::from(ch) << shift;
        shift += 8;
    }
    out
}

#[inline(always)]
fn dist_h(pos: u8) -> u8 {
    if pos >= 5 { pos - 5 } else { 4 - pos }
}

/// Render a pixel from one of the four original effects.
#[inline(always)]
pub(super) fn original_pixel(effect: super::Effect, pos: u8, phase: u8, intensity: u8) -> [u8; 3] {
    let mut acc = u32::from_le_bytes([PAL[0][0], PAL[0][1], PAL[0][2], 0]);
    match effect {
        super::Effect::Temper => {
            let d = dist_h(pos);
            let t = phase.wrapping_sub(d.wrapping_mul(11 + (d << 1)));
            let f = scale_u8(
                20 + scale_u8(235, peak(i32::from(t), 25)),
                ramp16(i32::from(t)),
            );
            let uc = ramp_q4(u32::from(t), 50);
            let seg = uc >> 6;
            let q = (uc & 63) << 2;
            acc = ap(acc, seg + 1, scale_u8(f, 255 - q));
            acc = ap(acc, (seg + 2).min(4), scale_u8(f, q));
            acc = ap(
                acc,
                5,
                scale_u8(peak(i32::from(t) - (174 - i32::from(d) * 18), 147), 163),
            );
        }
        super::Effect::Interference => {
            let x = i32::from(pos) * 36 - 162;
            let p = i32::from(phase);
            let pa = (x - (p << 1)).to_le_bytes()[0];
            let pb = (x + (x >> 3) + p * 3 + 64).to_le_bytes()[0];
            let ma = tri_wave(pa.wrapping_shl(1));
            let mb = tri_wave(pb.wrapping_shl(1));
            let a = if pa & 0x80 == 0 {
                i32::from(ma)
            } else {
                -i32::from(ma)
            };
            let b = if pb & 0x80 == 0 {
                i32::from(mb)
            } else {
                -i32::from(mb)
            };
            let m = (a + b) >> 1;
            let m2 = ramp_q4(u32::from(sq(m.unsigned_abs().to_le_bytes()[0])), 21);
            let ab = scale_u8(ma, mb);
            acc = ap(acc, if m < 0 { 6 } else { 7 }, m2);
            acc = ap(acc, 8, scale_u8(sq(sq(ab)), 189));
        }
        super::Effect::EddyCurrent => {
            let off = pos.wrapping_mul(26);
            let u = peak(i32::from(phase.wrapping_sub(off)), 31);
            let t = peak(i32::from(phase.wrapping_add(off).wrapping_add(51)), 31);
            acc = ap(acc, 9, u);
            acc = ap(acc, 10, t);
            acc = ap(acc, 11, ramp_q4(u32::from(u.min(t)), 23));
        }
        super::Effect::Weld => {
            let xq = ((i32::from(phase) * 13) >> 4) - 24;
            let iq = i32::from(pos) * 16;
            let dq = xq - iq;
            acc = ap(acc, 12, scale_u8(peak(dq.max(0), 64), ramp16(dq)));
            acc = ap(acc, 11, peak(dq, 159));
            // Spark k is visible on phases 29+27k through 63+27k inclusive.
            // Windows overlap only their immediate neighbours.
            for k in 0..7u8 {
                let age = phase.wrapping_sub(28 + k * 27);
                if (1..=35).contains(&age) {
                    let spread = (i32::from(age) * (150 + i32::from(k & 3) * 15)) >> 5;
                    let yq = if (WELD_SPARK_BACKWARD_MASK >> k) & 1 != 0 {
                        xq - spread
                    } else {
                        xq + spread
                    };
                    let fade = scale_u8(255 - age * 7, 166);
                    acc = ap(acc, 2, scale_u8(peak(iq - yq, 212), fade));
                }
            }
        }
        _ => return [0; 3],
    }
    scale_rgb(acc, intensity)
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
