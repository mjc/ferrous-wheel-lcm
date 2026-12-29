//! Integer-only animation patterns for the ten-pixel light bar.

mod color;
#[cfg(test)]
mod tests;

use core::num::NonZeroU8;

pub(crate) use color::div_by_10;
pub use color::{BAR_PIXELS, hsv_to_rgb, scale_u8, tri_wave};
use color::{ceil_div_by_10, fill_bar, rem_by_6, rem_by_10, rem_by_18};

vesc_protocol::wire_enum! {
    /// Selectable bar animation.
    #[derive(Default)]
    pub enum Effect {
        /// Turn the bar off.
        #[default]
        Off = 0,
        /// Show a solid hue.
        Solid = 1,
        /// Show a ten-segment battery level.
        Battery = 2,
        /// Sweep a bright pixel back and forth.
        KnightRider = 3,
        /// Flickering warm fire.
        Fire = 4,
        /// Cycle through the hue wheel.
        Rainbow = 5,
        /// Breathe a solid hue.
        Breathe = 6,
        /// Expand from the center.
        Expand = 7,
        /// Collapse toward the center.
        Implode = 8,
        /// Twinkle random pixels.
        Sparkle = 9,
        /// Sweep a colored comet.
        Comet = 10,
        /// Alternate red and blue flashes.
        Police = 11,
        /// Move a soft wave across the bar.
        Wave = 12,
        /// Classic scan pattern.
        Classic = 13,
    }
}

impl Effect {
    /// Number of stable effect identifiers.
    pub const COUNT: u8 = 14;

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

const BAR_LEN: u8 = BAR_PIXELS.to_le_bytes()[0];

/// Set the whole status bar to a single color.
pub fn solid_bar(pixels: &mut [[u8; 3]; BAR_PIXELS], color: [u8; 3]) {
    fill_bar(pixels, BAR_LEN, color);
}

fn paint(pixels: &mut [[u8; 3]; BAR_PIXELS], color: impl Fn(u8) -> [u8; 3]) {
    for (position, pixel) in (0..BAR_LEN).zip(pixels) {
        *pixel = color(position);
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
    fn next_random(&mut self) {
        let mut x = self.random;
        x ^= x << 7;
        x ^= x >> 9;
        x ^= x << 8;
        self.random = x;
    }

    /// Advance the animation without drawing a bar hidden by a higher priority scene.
    pub fn advance(&mut self, effect: Effect) {
        self.phase = self.phase.wrapping_add(1);
        match effect {
            Effect::Fire | Effect::Sparkle => self.next_random(),
            Effect::Off
            | Effect::Solid
            | Effect::Battery
            | Effect::KnightRider
            | Effect::Rainbow
            | Effect::Breathe
            | Effect::Expand
            | Effect::Implode
            | Effect::Comet
            | Effect::Police
            | Effect::Wave
            | Effect::Classic => {}
        }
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
        self.phase = self.phase.wrapping_add(1);
        match effect {
            Effect::Off => solid_bar(pixels, [0; 3]),
            Effect::Solid => solid_bar(pixels, hsv_to_rgb(hue, intensity)),
            Effect::Battery => fill_bar(pixels, ceil_div_by_10(intensity), [0, intensity, 0]),
            Effect::Breathe => fill_bar(
                pixels,
                BAR_LEN,
                hsv_to_rgb(hue, scale_u8(tri_wave(phase), intensity)),
            ),
            Effect::KnightRider | Effect::Classic | Effect::Comet => {
                let (head, fade) = if effect == Effect::Comet {
                    (rem_by_10(phase >> 3), 48)
                } else {
                    (rem_by_18(phase >> 3), 44)
                };
                paint(pixels, |position| {
                    let distance = position.abs_diff(head);
                    hsv_to_rgb(hue, intensity.saturating_sub(distance.saturating_mul(fade)))
                });
            }
            Effect::Fire => {
                self.next_random();
                let flicker = self.random.to_le_bytes()[0] & 31;
                paint(pixels, |position| {
                    let heat = intensity
                        .saturating_sub(position.saturating_mul(12))
                        .saturating_add(flicker)
                        .min(intensity);
                    [heat, scale_u8(heat, 72), 0]
                });
            }
            Effect::Rainbow => paint(pixels, |position| {
                hsv_to_rgb(phase.wrapping_add(position.wrapping_mul(25)), intensity)
            }),
            Effect::Expand | Effect::Implode => {
                let radius = rem_by_6(phase >> 4);
                let solid = hsv_to_rgb(hue, intensity);
                paint(pixels, |position| {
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
                });
            }
            Effect::Sparkle => {
                self.next_random();
                let random = self.random.to_le_bytes()[0];
                let solid = hsv_to_rgb(hue, intensity);
                paint(pixels, |position| {
                    if random.wrapping_add(position.wrapping_mul(29)) & 7 == 0 {
                        solid
                    } else {
                        [0; 3]
                    }
                });
            }
            Effect::Police => paint(pixels, |position| {
                if (position + (phase >> 4)) & 1 == 0 {
                    [intensity, 0, 0]
                } else {
                    [0, 0, intensity]
                }
            }),
            Effect::Wave => paint(pixels, |position| {
                let local = phase.wrapping_add(position.wrapping_mul(21));
                hsv_to_rgb(hue, scale_u8(tri_wave(local), intensity))
            }),
        }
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
        for (i, pixel) in pixels.iter_mut().enumerate() {
            let active = match pads {
                crate::FootpadState::None => false,
                crate::FootpadState::Left => i < 5,
                crate::FootpadState::Right => i >= 5,
                crate::FootpadState::Both => true,
            };
            *pixel = if active { color } else { [0; 3] };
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
        let count = ceil_div_by_10(bounded);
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
        preset: crate::prefs::HeadlightPreset,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        use crate::prefs::HeadlightPreset;
        let count = match preset {
            HeadlightPreset::Full => 2,
            HeadlightPreset::Bright => 4,
            HeadlightPreset::Medium => 7,
            HeadlightPreset::Dim => 10,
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
        let count = ceil_div_by_10(value.get());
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
        solid_bar(pixels, [pulse, 0, 0]);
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
        let count = ceil_div_by_10(progress.get());
        let color = hsv_to_rgb(hue, intensity);
        match effect {
            Effect::Off => solid_bar(pixels, [0; 3]),
            Effect::Implode => {
                let start = BAR_PIXELS.saturating_sub(usize::from(count));
                for (i, pixel) in pixels.iter_mut().enumerate() {
                    *pixel = if i >= start { color } else { [0; 3] };
                }
            }
            _ => fill_bar(pixels, count, color),
        }
    }
}
