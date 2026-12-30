//! Compact Thumb-1 integer procedural renderers for the six Ferrous Wheel
//! original time-based patterns (zero float, zero division, zero 64-bit multiply,
//! zero panic).

use super::{Effect, scale_u8};

/// Shared RGB palette for `Temper`, `Aurora`, `Flux`, `Interference`,
/// `EddyCurrent`, and `Weld`.
const PAL: [[u8; 3]; 20] = [
    [4, 6, 20],      // 0: deep midnight background
    [255, 242, 179], // 1: temper white-gold
    [255, 142, 26],  // 2: temper amber / weld spark
    [201, 50, 105],  // 3: temper plum
    [51, 43, 187],   // 4: temper indigo
    [73, 120, 255],  // 5: temper cool echo blue
    [18, 240, 142],  // 6: aurora green
    [133, 46, 209],  // 7: aurora violet
    [16, 122, 156],  // 8: aurora teal
    [42, 255, 196],  // 9: flux turquoise
    [113, 92, 255],  // 10: flux violet
    [120, 174, 190], // 11: flux pearl overlap
    [6, 52, 64],     // 12: flux bed
    [100, 57, 253],  // 13: interference negative lobe
    [30, 215, 255],  // 14: interference positive lobe
    [164, 235, 255], // 15: interference crest highlight
    [27, 239, 209],  // 16: eddy current forward teal
    [227, 44, 159],  // 17: eddy current reverse magenta
    [255, 251, 218], // 18: eddy white-hot overlap / weld arc
    [198, 50, 9],    // 19: weld hot trail
];

const BG_PACKED: u32 = u32::from_le_bytes([4, 6, 20, 0]);

#[inline(always)]
fn q8(a: u8, b: u8) -> u8 {
    ((u16::from(a) * u16::from(b)) >> 8).to_le_bytes()[0]
}

#[inline(never)]
fn c8(x: i32) -> u8 {
    if x <= 0 {
        0
    } else if x >= 255 {
        255
    } else {
        x.to_le_bytes()[0]
    }
}

#[inline(never)]
fn s4(x: i32, k: u8) -> u8 {
    c8((x * i32::from(k)) >> 4)
}

#[inline(always)]
fn sq(x: u8) -> u8 {
    q8(x, x)
}

/// Squared tent falloff centered at `d = 0`. Bounding `|d|` to `4096` avoids
/// pulling in `__aeabi_lmul` on Cortex-M0 while remaining exact for all `k: u8`.
#[inline(never)]
fn pk(d: i32, k: u8) -> u8 {
    let t = (d.unsigned_abs().min(4096) * u32::from(k)) >> 4;
    if t >= 255 {
        0
    } else {
        sq(255 - t.to_le_bytes()[0])
    }
}

/// Parabolic sine approximation in `-255..=255` over a 256-step period.
#[inline(never)]
fn sin_s(phase: u8) -> i32 {
    let u = i32::from(phase & 0x7f);
    let y = ((u * (128 - u)) >> 4).min(255);
    if phase & 0x80 == 0 { y } else { -y }
}

/// Unipolar parabolic wave in `0..=255`.
#[inline(never)]
fn w01(phase: i32) -> u8 {
    ((sin_s(phase.to_le_bytes()[0]) + 255) >> 1).to_le_bytes()[0]
}

/// Add palette entry `id` scaled by `s` onto packed little-endian RGB `dst`,
/// saturating each channel independently.
#[inline(never)]
fn ap(mut dst: u32, id: u8, s: u8) -> u32 {
    let Some(rgb) = PAL.get(usize::from(id)) else {
        return dst;
    };
    let mut shift = 0u32;
    for &ch in rgb {
        let a = (dst >> shift).to_le_bytes()[0];
        let v = u32::from(a.saturating_add(q8(ch, s)));
        dst = (dst & !(0xff << shift)) | (v << shift);
        shift += 8;
    }
    dst
}

#[inline(always)]
fn dist_h(pos: u8) -> u8 {
    if pos >= 5 { pos - 5 } else { 4 - pos }
}

/// Render one pixel of a Ferrous Wheel original effect at `(pos, packed)`
/// where `packed = [phase, unused, intensity, flip_bar]`.
#[inline(never)]
pub(super) fn original_pixel(effect: Effect, pos: u8, packed: u32) -> [u8; 3] {
    let [phase, _, intensity, _] = packed.to_le_bytes();
    let bg = BG_PACKED;
    let raw = match effect {
        Effect::Temper => {
            let d = dist_h(pos);
            let t = phase.wrapping_sub(d.wrapping_mul(11 + (d << 1)));
            let u = (i32::from(t) * 50) >> 4;
            let f = q8(20 + q8(235, sq(255 - s4(u, 8))), s4(i32::from(t), 255));
            let uc = c8(u);
            let seg = uc >> 6;
            let q = (uc & 63) << 2;
            const STOPS: [u8; 4] = [1, 2, 3, 4];
            let a = STOPS[usize::from(seg)];
            let b = STOPS[usize::from((seg + 1).min(3))];
            let c = ap(ap(bg, a, q8(f, 255 - q)), b, q8(f, q));
            ap(
                c,
                5,
                q8(pk(i32::from(t) - (174 - i32::from(d) * 18), 147), 163),
            )
        }
        Effect::Aurora => {
            let x = i32::from(pos) * 28;
            let p = i32::from(phase);
            let s2 = (sin_s(phase.wrapping_mul(2)) * 44) >> 8;
            let c3 = (sin_s(phase.wrapping_mul(3).wrapping_add(64)) * 33) >> 8;
            let a = w01(x - (x >> 3) - p + s2);
            let b = w01(x - (x >> 3) + (p << 1) + c3 + 64);
            let cv = w01(x + (x >> 1) - p + 64);
            ap(ap(ap(bg, 6, sq(a)), 7, sq(b)), 8, q8(sq(cv), cv))
        }
        Effect::Flux => {
            let s = i32::from(sq(w01(i32::from(phase) + 64)));
            let ctr = 72 + ((sin_s(phase.wrapping_mul(2)) * 7) >> 8);
            let sep = (s * 55) >> 8;
            let iq = i32::from(pos) * 16;
            let x = pk(iq - (ctr - sep), 116);
            let y = pk(iq - (ctr + sep), 116);
            let f = i32::from(x) + i32::from(y);
            let c = ap(ap(bg, 9, x), 10, y);
            ap(ap(c, 11, s4(f - 128, 22)), 12, c8(f << 1))
        }
        Effect::Interference => {
            let x = (i32::from(pos) * 2 - 9) * 18;
            let p = i32::from(phase);
            let a = sin_s((x - (p << 1)).to_le_bytes()[0]);
            let b = sin_s((x + (x >> 3) + p * 3 + 64).to_le_bytes()[0]);
            let m = (a + b) >> 1;
            let m2 = s4(i32::from(sq(c8(m.abs()))), 21);
            let ab = c8((a.abs() * b.abs()) >> 8);
            let c = ap(bg, if m < 0 { 13 } else { 14 }, m2);
            ap(c, 15, q8(sq(sq(ab)), 189))
        }
        Effect::EddyCurrent => {
            let off = pos.wrapping_mul(26);
            let u = sq(255 - s4(i32::from(phase.wrapping_sub(off)), 31));
            let t = sq(255 - s4(i32::from(phase.wrapping_add(off).wrapping_add(51)), 31));
            let c = ap(ap(bg, 16, u), 17, t);
            ap(c, 18, s4(i32::from(u.min(t)), 23))
        }
        Effect::Weld => {
            let xq = ((i32::from(phase) * 13) >> 4) - 24;
            let iq = i32::from(pos) * 16;
            let dq = xq - iq;
            let mut c = ap(bg, 19, q8(sq(255 - s4(dq, 64)), s4(dq, 255)));
            c = ap(c, 18, pk(iq - xq, 159));
            for k in 0..7i32 {
                let age = i32::from(phase) - (28 + k * 27);
                if age.cast_unsigned().wrapping_sub(1) < 35 {
                    let dir = if (0b1001001 >> k) & 1 != 0 { -1 } else { 1 };
                    let yq = xq + dir * ((age * (10 + (k & 3)) * 15) >> 5);
                    let fade = q8(255 - (age * 7).to_le_bytes()[0], 166);
                    c = ap(c, 2, q8(pk(iq - yq, 212), fade));
                }
            }
            c
        }
        _ => 0,
    };
    let [r, g, b, _] = raw.to_le_bytes();
    [
        scale_u8(r, intensity),
        scale_u8(g, intensity),
        scale_u8(b, intensity),
    ]
}
