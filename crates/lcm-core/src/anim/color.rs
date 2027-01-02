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

/// Triangle wave over one 256-tick period, peaking at 254 for phases 127 and 128.
/// It never reaches 255.
#[inline(never)]
#[must_use]
pub const fn tri_wave(phase: u8) -> u8 {
    let distance = match phase {
        0..=127 => phase,
        128.. => u8::MAX - phase,
    };
    distance * 2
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
    let (region, remainder) = vesc_math::div_rem_const_u8::<43>(hue);
    let ramp = remainder * 6;
    let mid = scale_u8(
        val,
        if region.is_multiple_of(2) {
            ramp
        } else {
            u8::MAX - ramp
        },
    );
    match region {
        0 => [val, mid, 0],
        1 => [mid, val, 0],
        2 => [0, val, mid],
        3 => [0, mid, val],
        4 => [mid, 0, val],
        _ => [val, 0, mid],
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

/// Number of lit pixels when rounding a percentage up to a whole LED.
#[must_use]
pub fn pixels_for_percent(percent: Percent) -> u8 {
    div_by_10(percent.get() + 9)
}

#[inline(never)]
pub(super) fn rem_by_6(value: u8) -> u8 {
    vesc_math::rem_const_u8::<6>(value)
}

/// Fill the first `count` pixels with `color` and clear the rest of the bar.
#[inline(always)]
pub fn fill_bar(pixels: &mut [[u8; 3]; BAR_PIXELS], count: u8, color: [u8; 3]) {
    fill_range(pixels, 0, count, color);
}

/// Fill pixels in `[start..end)` with `color` and clear all other pixels.
#[inline(never)]
pub fn fill_range(pixels: &mut [[u8; 3]; BAR_PIXELS], start: u8, end: u8, color: [u8; 3]) {
    let lit = usize::from(start)..usize::from(end);
    for (index, pixel) in pixels.iter_mut().enumerate() {
        *pixel = if lit.contains(&index) { color } else { [0; 3] };
    }
}
