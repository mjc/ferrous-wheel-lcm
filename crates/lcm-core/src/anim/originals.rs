//! Thin LCM adapter over `vesc_leds::pattern::ferrous` preserving the
//! ten-pixel status bar's exact truncating Q8 gain output.

#[cfg(test)]
use vesc_leds::pattern::ferrous::lcm_scale_rgb;
use vesc_leds::pattern::ferrous::{LcmOriginal, render_lcm};

use super::{BAR_PIXELS, Effect};

/// Map an original time-based [`Effect`] to its SDK descriptor.
#[inline]
pub(super) const fn from_effect(effect: Effect) -> Option<LcmOriginal> {
    match effect {
        Effect::Temper => Some(LcmOriginal::Temper),
        Effect::Interference => Some(LcmOriginal::Interference),
        Effect::EddyCurrent => Some(LcmOriginal::EddyCurrent),
        Effect::Weld => Some(LcmOriginal::Weld),
        Effect::Off
        | Effect::Solid
        | Effect::Battery
        | Effect::KnightRider
        | Effect::Fire
        | Effect::Rainbow
        | Effect::Breathe
        | Effect::Expand
        | Effect::Implode
        | Effect::Sparkle
        | Effect::Comet
        | Effect::Police
        | Effect::Wave
        | Effect::Classic
        | Effect::RainbowScan
        | Effect::RainbowMirror
        | Effect::RainbowBar
        | Effect::TheFuzz
        | Effect::Scroll120
        | Effect::ComplementaryWave
        | Effect::PersonalScan => None,
    }
}

/// Render a full 10-pixel frame for an original effect via `Pattern::frame`.
#[inline]
pub(super) fn render(
    effect: LcmOriginal,
    phase: u8,
    intensity: u8,
    pixels: &mut [[u8; 3]; BAR_PIXELS],
) {
    render_lcm(effect, phase, intensity, pixels);
}

#[cfg(test)]
#[test]
fn packed_gain_matches_independent_channel_scaling() {
    use super::scale_u8;
    use vesc_leds::Color;

    for level in 0..=u8::MAX {
        for x in 0..=u8::MAX {
            let rgb = [x, x.rotate_left(3), !x];
            let color = Color::rgb(rgb[0], rgb[1], rgb[2]);
            assert_eq!(lcm_scale_rgb(color, level), rgb.map(|v| scale_u8(v, level)));
        }
    }
}
