//! Integer-only color and wave math helpers for the ten-pixel WS2812 status bar.

/// Number of pixels in the LCM status bar.
pub const BAR_PIXELS: usize = 10;

/// Scale an 8-bit value by an 8-bit factor, preserving exact full scale.
#[inline(never)]
#[must_use]
pub fn scale_u8(val: u8, scale: u8) -> u8 {
    let factor = u16::from(scale) + u16::from(scale >> 7);
    ((u16::from(val) * factor) >> 8).to_le_bytes()[0]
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
#[inline(never)]
#[must_use]
pub const fn scale_pct_to_u8(percent: u8) -> u8 {
    let clamped = if percent > 100 { 100 } else { percent };
    vesc_math::scale_ratio_floor::<255, 100, 100>(u32::from_le_bytes([clamped, 0, 0, 0]))
        .to_le_bytes()[0]
}

/// Convert an 8-bit hue and value into a full-saturation RGB color.
#[must_use]
pub fn hsv_to_rgb(hue: u8, val: u8) -> [u8; 3] {
    let region = div_by_43(hue);
    let remainder = hue - region * 43;
    let ramp = remainder.saturating_mul(6);
    let rising = scale_u8(val, ramp);
    let falling = scale_u8(val, u8::MAX - ramp);
    match region {
        0 => [val, rising, 0],
        1 => [falling, val, 0],
        2 => [0, val, rising],
        3 => [0, falling, val],
        4 => [rising, 0, val],
        _ => [val, 0, falling],
    }
}

#[inline(never)]
pub(crate) fn div_by_10(value: u8) -> u8 {
    vesc_math::div_const_u8::<10>(value)
}

/// Compute `value % 10` without linking software division on Thumb-1.
#[inline(never)]
#[must_use]
pub fn rem_by_10(value: u8) -> u8 {
    vesc_math::rem_const_u8::<10>(value)
}

/// Compute `ceil(value / 10)` without linking software division on Thumb-1.
#[inline(never)]
#[must_use]
pub fn ceil_div_by_10(value: u8) -> u8 {
    div_by_10(value.saturating_add(9))
}

#[inline(always)]
pub(super) fn div_by_43(value: u8) -> u8 {
    (((u32::from(value) * 191) >> 13).to_le_bytes())[0]
}

#[cfg(test)]
#[inline(always)]
pub(super) fn rem_by_18(value: u8) -> u8 {
    let q = ((u32::from(value) * 1_821) >> 15).to_le_bytes()[0];
    value - q * 18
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
