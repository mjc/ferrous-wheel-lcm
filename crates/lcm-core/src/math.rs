//! Zero-division fixed-point math helpers for Cortex-M0 firmware.
//!
//! Every helper is a pure `const fn` implemented with integer multiply-shift
//! and saturating arithmetic so LLVM never links `u32_div_rem`,
//! `__aeabi_uidiv`, or `__aeabi_idiv` on targets without hardware division.

#![forbid(unsafe_code)]

/// Clamp a percentage to `0..=100`.
#[inline(always)]
#[must_use]
pub const fn clamp_percent(percent: u8) -> u8 {
    if percent > 100 { 100 } else { percent }
}

/// Scale an 8-bit channel by `brightness` with exact endpoints.
///
/// Maps `255 -> 256` (`brightness + (brightness >> 7)`) so
/// `scale_u8(value, 255) == value` and `scale_u8(value, 0) == 0`.
#[inline(always)]
#[must_use]
pub const fn scale_u8(value: u8, brightness: u8) -> u8 {
    let scale = brightness as u16 + (brightness >> 7) as u16;
    ((value as u16 * scale) >> 8) as u8
}

/// Scale an 8-bit value by `(scale + 1) / 256`.
///
/// Matches FastLED's `scale8` endpoint behavior where `scale8(x, 255) == x`.
#[inline(always)]
#[must_use]
pub const fn scale8(value: u8, scale: u8) -> u8 {
    ((value as u16 * (scale as u16 + 1)) >> 8) as u8
}

/// Compute exact `clamp_percent(percent) * 255 / 100` without division.
#[inline(always)]
#[must_use]
pub const fn scale_percent_to_u8(percent: u8) -> u8 {
    ((clamp_percent(percent) as u32 * 5_223) >> 11) as u8
}

/// Compute exact `value / 10` for all `u8` values (`0..=255`) without division.
#[inline(always)]
#[must_use]
pub const fn div_by_10(value: u8) -> u8 {
    ((value as u32 * 205) >> 11) as u8
}

/// Compute exact `value / 3` for all `u8` values (`0..=255`) without division.
#[inline(always)]
#[must_use]
pub const fn div_by_3(value: u8) -> u8 {
    ((value as u32 * 171) >> 9) as u8
}

/// Compute exact `value / 25` for `value` in `0..=10_000` without division.
///
/// The reciprocal multiplier `5_243 / 2^17` is exact through `43_690` and never
/// overflows `u32`.
#[inline(always)]
#[must_use]
pub const fn div_by_25(value: u16) -> u16 {
    ((value as u32 * 5_243) >> 17) as u16
}

/// Advance an integer exponential moving average by `1 / 2^shift`.
///
/// Clamps `shift` to `31` and uses saturating arithmetic so extreme inputs
/// never panic or trigger undefined shift behavior.
#[inline(always)]
#[must_use]
pub const fn ema_step(current: i32, target: i32, shift: u8) -> i32 {
    let shift = if shift >= 31 { 31 } else { shift };
    current.saturating_add(target.saturating_sub(current) >> shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_percent_bounds_all_u8_values() {
        for p in 0..=u8::MAX {
            assert_eq!(clamp_percent(p), p.min(100));
        }
    }

    #[test]
    fn scale_u8_matches_alcm_formula_and_endpoints_exhaustively() {
        for value in 0..=u8::MAX {
            assert_eq!(scale_u8(value, 0), 0);
            assert_eq!(scale_u8(value, 255), value);
            for brightness in 0..=u8::MAX {
                let scale = u16::from(brightness) + u16::from(brightness >> 7);
                let expected = ((u16::from(value) * scale) >> 8) as u8;
                assert_eq!(scale_u8(value, brightness), expected);
            }
        }
    }

    #[test]
    fn scale8_matches_formula_and_full_scale_endpoint_exhaustively() {
        for value in 0..=u8::MAX {
            assert_eq!(scale8(value, 255), value);
            for scale in 0..=u8::MAX {
                let expected = ((u16::from(value) * (u16::from(scale) + 1)) >> 8) as u8;
                assert_eq!(scale8(value, scale), expected);
            }
        }
    }

    #[test]
    fn scale_percent_to_u8_matches_exact_division() {
        for p in 0..=u8::MAX {
            let expected = (u16::from(p.min(100)) * 255 / 100) as u8;
            assert_eq!(scale_percent_to_u8(p), expected, "p={p}");
        }
    }

    #[test]
    fn div_by_10_and_div_by_3_are_exact_for_all_u8() {
        for v in 0..=u8::MAX {
            assert_eq!(div_by_10(v), v / 10, "div_by_10({v})");
            assert_eq!(div_by_3(v), v / 3, "div_by_3({v})");
        }
    }

    #[test]
    fn div_by_25_is_exact_over_supported_range() {
        for v in 0..=10_000u16 {
            assert_eq!(div_by_25(v), v / 25, "div_by_25({v})");
        }
        // Verify documented overflow-free ceiling holds too.
        for v in 10_001..=43_690u16 {
            assert_eq!(div_by_25(v), v / 25, "div_by_25({v})");
        }
    }

    #[test]
    fn ema_step_tracks_positive_negative_and_extreme_inputs() {
        assert_eq!(ema_step(0, 100, 0), 100);
        assert_eq!(ema_step(0, 100, 1), 50);
        assert_eq!(ema_step(0, 100, 2), 25);
        assert_eq!(ema_step(100, 0, 2), 75);
        assert_eq!(ema_step(0, -100, 2), -25);
        assert_eq!(ema_step(-100, 100, 2), -50);
        assert_eq!(ema_step(42, 42, 255), 42);
        assert_eq!(ema_step(i32::MIN, i32::MAX, 31), i32::MIN);
        assert_eq!(ema_step(i32::MIN, i32::MAX, 255), i32::MIN);
        assert_eq!(ema_step(i32::MAX, i32::MIN, 31), i32::MAX - 1);
        assert_eq!(ema_step(i32::MAX, i32::MIN, 255), i32::MAX - 1);
    }
}
