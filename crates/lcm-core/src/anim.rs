//! Integer-only animation patterns for the ten-pixel light bar.
use core::num::NonZeroU8;

/// Number of pixels in the LCM bar.
pub const BAR_PIXELS: usize = 10;

/// Selectable bar animation.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Effect {
    /// Turn the bar off.
    #[default]
    Off,
    /// Show a solid hue.
    Solid,
    /// Show a ten-segment battery level.
    Battery,
    /// Sweep a bright pixel back and forth.
    KnightRider,
    /// Flickering warm fire.
    Fire,
    /// Cycle through the hue wheel.
    Rainbow,
    /// Breathe a solid hue.
    Breathe,
    /// Expand from the center.
    Expand,
    /// Collapse toward the center.
    Implode,
    /// Twinkle random pixels.
    Sparkle,
    /// Sweep a colored comet.
    Comet,
    /// Alternate red and blue flashes.
    Police,
    /// Move a soft wave across the bar.
    Wave,
    /// Classic scan pattern.
    Classic,
}

impl Effect {
    /// Number of stable effect identifiers.
    pub const COUNT: u8 = 14;

    /// Convert a stable wire value to an effect.
    #[must_use]
    pub const fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Off,
            1 => Self::Solid,
            2 => Self::Battery,
            3 => Self::KnightRider,
            4 => Self::Fire,
            5 => Self::Rainbow,
            6 => Self::Breathe,
            7 => Self::Expand,
            8 => Self::Implode,
            9 => Self::Sparkle,
            10 => Self::Comet,
            11 => Self::Police,
            12 => Self::Wave,
            13 => Self::Classic,
            _ => return None,
        })
    }

    /// Return the stable wire value for this effect.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Solid => 1,
            Self::Battery => 2,
            Self::KnightRider => 3,
            Self::Fire => 4,
            Self::Rainbow => 5,
            Self::Breathe => 6,
            Self::Expand => 7,
            Self::Implode => 8,
            Self::Sparkle => 9,
            Self::Comet => 10,
            Self::Police => 11,
            Self::Wave => 12,
            Self::Classic => 13,
        }
    }

    /// Return the next effect, wrapping from the last to the first.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Solid,
            Self::Solid => Self::Battery,
            Self::Battery => Self::KnightRider,
            Self::KnightRider => Self::Fire,
            Self::Fire => Self::Rainbow,
            Self::Rainbow => Self::Breathe,
            Self::Breathe => Self::Expand,
            Self::Expand => Self::Implode,
            Self::Implode => Self::Sparkle,
            Self::Sparkle => Self::Comet,
            Self::Comet => Self::Police,
            Self::Police => Self::Wave,
            Self::Wave => Self::Classic,
            Self::Classic => Self::Off,
        }
    }

    /// Return the previous effect, wrapping from the first to the last.
    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Off => Self::Classic,
            Self::Solid => Self::Off,
            Self::Battery => Self::Solid,
            Self::KnightRider => Self::Battery,
            Self::Fire => Self::KnightRider,
            Self::Rainbow => Self::Fire,
            Self::Breathe => Self::Rainbow,
            Self::Expand => Self::Breathe,
            Self::Implode => Self::Expand,
            Self::Sparkle => Self::Implode,
            Self::Comet => Self::Sparkle,
            Self::Police => Self::Comet,
            Self::Wave => Self::Police,
            Self::Classic => Self::Wave,
        }
    }
}

/// Animation state. Keep this small enough for the Cortex-M0 display task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Animator {
    phase: u8,
    random: u16,
}

/// Scale an 8-bit value by an 8-bit factor, preserving exact full scale.
#[inline(always)]
#[must_use]
pub fn scale_u8(val: u8, scale: u8) -> u8 {
    let factor = u16::from(scale) + u16::from(scale >> 7);
    ((u16::from(val) * factor) >> 8).to_le_bytes()[0]
}

/// Triangle wave spanning `0..=255` over one 256-tick period.
#[inline(always)]
#[must_use]
pub const fn tri_wave(phase: u8) -> u8 {
    if phase & 0x80 == 0 {
        phase << 1
    } else {
        (u8::MAX - phase) << 1
    }
}

/// Convert an 8-bit hue and value into a full-saturation RGB color.
#[inline]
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

impl Animator {
    /// Create a new animation state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: 0,
            random: 0xace1,
        }
    }

    /// Return the current animation phase.
    #[must_use]
    pub const fn phase(&self) -> u8 {
        self.phase
    }

    #[inline(always)]
    fn next_random(&mut self) -> u8 {
        let mut x = self.random;
        x ^= x << 7;
        x ^= x >> 9;
        x ^= x << 8;
        self.random = x;
        x.to_le_bytes()[0]
    }

    /// Render one animation frame and advance the animation by one tick.
    pub fn render_effect(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let phase = self.phase;
        let mut random = 0u8;
        if effect == Effect::Fire || effect == Effect::Sparkle {
            random = self.next_random();
        }
        let solid = hsv_to_rgb(hue, intensity);
        let mut i = 0usize;
        while i < BAR_PIXELS {
            let position = i.to_le_bytes()[0];
            let color = match effect {
                Effect::Off => [0; 3],
                Effect::Solid => solid,
                Effect::Battery => {
                    let level = div_by_10(intensity) + u8::from(rem_by_10(intensity) != 0);
                    if position < level {
                        [0, intensity, 0]
                    } else {
                        [0; 3]
                    }
                }
                Effect::KnightRider | Effect::Classic => {
                    let head = rem_by_18(phase >> 3);
                    let distance = position.abs_diff(head);
                    let brightness = intensity.saturating_sub(distance.saturating_mul(44));
                    hsv_to_rgb(hue, brightness)
                }
                Effect::Fire => {
                    let heat = intensity
                        .saturating_sub(position.saturating_mul(12))
                        .saturating_add(random & 31)
                        .min(intensity);
                    [heat, scale_u8(heat, 72), 0]
                }
                Effect::Rainbow => {
                    hsv_to_rgb(phase.wrapping_add(position.wrapping_mul(25)), intensity)
                }
                Effect::Breathe => hsv_to_rgb(hue, scale_u8(tri_wave(phase), intensity)),
                Effect::Expand | Effect::Implode => {
                    let radius = rem_by_6(phase >> 4);
                    let distance = if position < 5 {
                        4 - position
                    } else {
                        position - 5
                    };
                    let lit = if effect == Effect::Expand {
                        distance <= radius
                    } else {
                        distance >= radius
                    };
                    if lit { solid } else { [0; 3] }
                }
                Effect::Sparkle => {
                    if random.wrapping_add(position.wrapping_mul(29)) & 7 == 0 {
                        solid
                    } else {
                        [0; 3]
                    }
                }
                Effect::Comet => {
                    let head = rem_by_10(phase >> 3);
                    let distance = position.abs_diff(head);
                    hsv_to_rgb(hue, intensity.saturating_sub(distance.saturating_mul(48)))
                }
                Effect::Police => {
                    if (position + (phase >> 4)) & 1 == 0 {
                        [intensity, 0, 0]
                    } else {
                        [0, 0, intensity]
                    }
                }
                Effect::Wave => {
                    let local = phase.wrapping_add(position.wrapping_mul(21));
                    hsv_to_rgb(hue, scale_u8(tri_wave(local), intensity))
                }
            };
            pixels[i] = color;
            i += 1;
        }
        self.phase = self.phase.wrapping_add(1);
    }

    /// Render the Refloat disabled-state breathing bar.
    pub fn render_lock_breathe(&mut self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        self.render_effect(Effect::Breathe, 0, intensity, pixels);
    }

    /// Render Surfdado handtest feedback, lighting the pressed half of the bar.
    pub fn render_handtest(
        &mut self,
        pads: crate::FootpadState,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let color = [0, intensity, 0];
        let mut i = 0usize;
        while i < BAR_PIXELS {
            let active = match pads {
                crate::FootpadState::None => false,
                crate::FootpadState::Left => i < 5,
                crate::FootpadState::Right => i >= 5,
                crate::FootpadState::Both => true,
            };
            pixels[i] = if active { color } else { [0; 3] };
            i += 1;
        }
    }

    /// Render the classic flywheel spinner.
    pub fn render_flywheel(
        &mut self,
        phase: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.phase = phase;
        self.render_effect(Effect::Comet, phase, intensity, pixels);
    }

    /// Render a pulsing charging progress bar, selecting green, amber, or red by charge.
    pub fn render_charging(
        &mut self,
        percent: crate::Percent,
        phase: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let bounded = percent.get();
        let count = div_by_10(bounded) + u8::from(rem_by_10(bounded) != 0);
        let pulse = scale_u8(intensity, 128 + (tri_wave(phase) >> 1));
        let color = if bounded < 20 {
            [pulse, 0, 0]
        } else if bounded < 50 {
            [pulse, pulse >> 1, 0]
        } else {
            [0, pulse, 0]
        };
        fill_bar(pixels, count, color);
    }

    /// Render a fault-code blink followed by a red fault bar.
    pub fn render_fault_bar(
        &mut self,
        fault_code: NonZeroU8,
        phase: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let blink = (phase >> 5) & 1 == 0;
        let count = fault_code.get().min(10);
        fill_bar(
            pixels,
            count,
            if blink {
                [intensity, 0, 0]
            } else {
                [intensity >> 2, 0, 0]
            },
        );
    }

    /// Preview one of four brightness presets as a bar.
    pub fn render_preset_preview(
        &mut self,
        preset_idx: crate::prefs::HeadlightPreset,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let count = match preset_idx.as_u8() {
            0 => 2,
            1 => 4,
            2 => 7,
            3 => 10,
            _ => 0,
        };
        fill_bar(pixels, count, [intensity; 3]);
    }

    /// Render a compact category/value marker for the local configuration menu.
    pub fn render_menu_bar(
        &mut self,
        category: u8,
        value: crate::Percent,
        hue: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let count = div_by_10(value.get()) + u8::from(rem_by_10(value.get()) != 0);
        let color = hsv_to_rgb(hue.wrapping_add(category.wrapping_mul(32)), intensity);
        fill_bar(pixels, count, color);
    }

    /// Render a red critical-battery pulse.
    pub fn render_critical_battery_pulse(
        &mut self,
        phase: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let pulse = scale_u8(intensity, tri_wave(phase));
        let color = [pulse, 0, 0];
        let mut i = 0usize;
        while i < BAR_PIXELS {
            pixels[i] = color;
            i += 1;
        }
    }

    /// Render a startup or shutdown sweep with progress clamped to `0..=100`.
    pub fn render_boot_or_shutdown(
        &mut self,
        effect: Effect,
        progress: crate::Percent,
        hue: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let count = div_by_10(progress.get()) + u8::from(rem_by_10(progress.get()) != 0);
        let color = hsv_to_rgb(hue, intensity);
        match effect {
            Effect::Off => pixels.fill([0; 3]),
            Effect::Implode => {
                let mut i = 0usize;
                while i < BAR_PIXELS {
                    pixels[i] = if i >= BAR_PIXELS - usize::from(count) {
                        color
                    } else {
                        [0; 3]
                    };
                    i += 1;
                }
            }
            _ => fill_bar(pixels, count, color),
        }
    }
}

#[inline(always)]
fn div_by_10(value: u8) -> u8 {
    (((u32::from(value) * 205) >> 11).to_le_bytes())[0]
}
#[inline(always)]
fn rem_by_10(value: u8) -> u8 {
    value - div_by_10(value) * 10
}
#[inline(always)]
fn div_by_43(value: u8) -> u8 {
    (((u32::from(value) * 191) >> 13).to_le_bytes())[0]
}
#[inline(always)]
fn rem_by_18(mut value: u8) -> u8 {
    while value >= 18 {
        value -= 18;
    }
    value
}
#[inline(always)]
fn rem_by_6(mut value: u8) -> u8 {
    while value >= 6 {
        value -= 6;
    }
    value
}

#[inline(always)]
fn fill_bar(pixels: &mut [[u8; 3]; BAR_PIXELS], count: u8, color: [u8; 3]) {
    let mut i = 0usize;
    while i < BAR_PIXELS {
        pixels[i] = if i < usize::from(count) {
            color
        } else {
            [0; 3]
        };
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FootpadState;

    #[test]
    fn every_effect_renders_and_advances_phase() {
        let effects = [
            Effect::Off,
            Effect::Solid,
            Effect::Battery,
            Effect::KnightRider,
            Effect::Fire,
            Effect::Rainbow,
            Effect::Breathe,
            Effect::Expand,
            Effect::Implode,
            Effect::Sparkle,
            Effect::Comet,
            Effect::Police,
            Effect::Wave,
            Effect::Classic,
        ];
        let mut animator = Animator::new();
        let mut pixels = [[255; 3]; BAR_PIXELS];
        for effect in effects {
            let phase = animator.phase();
            animator.render_effect(effect, 80, 200, &mut pixels);
            assert_eq!(animator.phase(), phase.wrapping_add(1));
        }
    }

    #[test]
    fn zero_intensity_clears_every_pattern() {
        let mut animator = Animator::new();
        let mut pixels = [[255; 3]; BAR_PIXELS];
        for effect in [
            Effect::Off,
            Effect::Solid,
            Effect::Battery,
            Effect::KnightRider,
            Effect::Fire,
            Effect::Rainbow,
            Effect::Breathe,
            Effect::Expand,
            Effect::Implode,
            Effect::Sparkle,
            Effect::Comet,
            Effect::Police,
            Effect::Wave,
            Effect::Classic,
        ] {
            animator.render_effect(effect, 90, 0, &mut pixels);
            assert_eq!(pixels, [[0; 3]; BAR_PIXELS]);
        }
    }

    #[test]
    fn special_patterns_clamp_and_respect_pixel_bounds() {
        let mut a = Animator::new();
        let mut p = [[0; 3]; BAR_PIXELS];
        a.render_handtest(FootpadState::Left, 40, &mut p);
        assert!(p[..5].iter().all(|v| *v == [0, 40, 0]));
        assert!(p[5..].iter().all(|v| *v == [0; 3]));
        a.render_charging(crate::Percent::MAX, 255, 100, &mut p);
        assert!(
            p.iter()
                .all(|v| v[0] == 0 && v[1] > 0 && v[1] <= 100 && v[2] == 0)
        );
        a.render_preset_preview(crate::prefs::HeadlightPreset::DEFAULT, 50, &mut p);
        assert_eq!(p.iter().filter(|v| **v != [0; 3]).count(), 2);
        a.render_fault_bar(NonZeroU8::new(255).unwrap(), 0, 80, &mut p);
        assert!(p.iter().all(|v| *v == [80, 0, 0]));
        a.render_critical_battery_pulse(0, 0, &mut p);
        assert_eq!(p, [[0; 3]; BAR_PIXELS]);
    }

    #[test]
    fn remaining_overrides_render_the_requested_ranges() {
        let mut a = Animator::new();
        let mut p = [[0; 3]; BAR_PIXELS];
        a.render_lock_breathe(255, &mut p);
        assert_eq!(a.phase(), 1);
        a.render_flywheel(64, 200, &mut p);
        assert_eq!(a.phase(), 65);
        a.render_menu_bar(2, crate::Percent::MAX, 0, 100, &mut p);
        assert!(p.iter().all(|pixel| *pixel != [0; 3]));
        a.render_boot_or_shutdown(
            Effect::Implode,
            crate::Percent::try_new(30).unwrap(),
            0,
            80,
            &mut p,
        );
        assert_eq!(p.iter().filter(|pixel| **pixel != [0; 3]).count(), 3);
        assert!(p[..7].iter().all(|pixel| *pixel == [0; 3]));
        a.render_boot_or_shutdown(Effect::Off, crate::Percent::MAX, 0, 80, &mut p);
        assert_eq!(p, [[0; 3]; BAR_PIXELS]);
    }

    #[test]
    fn helpers_have_expected_endpoints() {
        assert_eq!(scale_u8(123, 255), 123);
        assert_eq!(tri_wave(0), 0);
        assert_eq!(tri_wave(64), 128);
        assert_eq!(hsv_to_rgb(0, 255), [255, 0, 0]);
    }

    #[test]
    fn byte_division_reciprocals_and_remainders_are_exhaustive() {
        for value in 0..=u8::MAX {
            assert_eq!(div_by_10(value), value / 10);
            assert_eq!(rem_by_10(value), value % 10);
            assert_eq!(div_by_43(value), value / 43);
            assert_eq!(rem_by_18(value), value % 18);
            assert_eq!(rem_by_6(value), value % 6);
        }
    }
}
