//! Integer-only color and wave math helpers for the ten-pixel WS2812 status bar.

use crate::Percent;

/// Number of pixels in the LCM status bar.
pub const BAR_PIXELS: usize = 10;

/// Q8 gain whose endpoints are exactly zero and one.
#[inline(always)]
pub(super) fn gain_q8(scale: u8) -> u32 {
    u32::from(scale) + u32::from(scale >> 7)
}

/// Scale an 8-bit value by an 8-bit factor, preserving exact full scale.
#[inline(never)]
#[must_use]
pub fn scale_u8(val: u8, scale: u8) -> u8 {
    (u32::from(val) * gain_q8(scale)).to_le_bytes()[1]
}

/// Triangle wave spanning `0..=255` over one 256-tick period.
#[inline(never)]
#[must_use]
pub const fn tri_wave(phase: u8) -> u8 {
    if phase & 0x80 == 0 {
        phase << 1
    } else {
        (u8::MAX - phase) << 1
    }
}

/// Scale a `0..=100` percentage onto `0..=255` without linking division.
#[must_use]
pub const fn scale_pct_to_u8(percent: Percent) -> u8 {
    vesc_math::scale_ratio_floor::<255, 100, 100>(u32::from_le_bytes([percent.get(), 0, 0, 0]))
        .to_le_bytes()[0]
}

/// Convert an 8-bit hue and value into a full-saturation RGB color.
#[must_use]
pub fn hsv_to_rgb(hue: u8, val: u8) -> [u8; 3] {
    let region = div_by_43(hue);
    let remainder = hue - region * 43;
    let ramp = remainder.wrapping_mul(6);
    let mid = scale_u8(
        val,
        if region & 1 == 0 {
            ramp
        } else {
            u8::MAX - ramp
        },
    );
    // Adjacent hue regions share the dark channel and swap the other two.
    let (a, b) = if region & 1 == 0 {
        (val, mid)
    } else {
        (mid, val)
    };
    match region >> 1 {
        0 => [a, b, 0],
        1 => [0, a, b],
        _ => [b, 0, a],
    }
}

pub fn div_by_10(value: u8) -> u8 {
    vesc_math::div_const_u8::<10>(value)
}

/// Compute `value % 10` without linking software division on Thumb-1.
#[inline(never)]
#[must_use]
pub fn rem_by_10(value: u8) -> u8 {
    vesc_math::rem_const_u8::<10>(value)
}

/// Compute `ceil(value / 10)` without linking software division on Thumb-1.
#[must_use]
pub fn ceil_div_by_10(value: u8) -> u8 {
    div_by_10(value.saturating_add(9))
}

#[inline(always)]
pub(super) fn div_by_43(value: u8) -> u8 {
    (((u32::from(value) * 191) >> 13).to_le_bytes())[0]
}

#[inline(never)]
pub(super) fn rem_by_6(value: u8) -> u8 {
    let q = ((u32::from(value) * 171) >> 10).to_le_bytes()[0];
    value - q * 6
}

/// Fill the first `count` pixels with `color` and clear the rest of the bar.
#[inline(always)]
pub fn fill_bar(pixels: &mut [[u8; 3]; BAR_PIXELS], count: u8, color: [u8; 3]) {
    fill_range(pixels, 0, count, color);
}

/// Fill pixels in `[start..end)` with `color` and clear all other pixels.
#[inline(never)]
pub fn fill_range(pixels: &mut [[u8; 3]; BAR_PIXELS], start: u8, end: u8, color: [u8; 3]) {
    let lo = usize::from(start);
    let hi = usize::from(end);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        *pixel = if index >= lo && index < hi {
            color
        } else {
            [0; 3]
        };
    }
}
