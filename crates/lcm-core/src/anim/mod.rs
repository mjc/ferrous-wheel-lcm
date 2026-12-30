//! Integer-only animation patterns for the ten-pixel light bar.

mod color;
#[cfg(test)]
mod tests;

use core::num::NonZeroU8;

pub(crate) use color::div_by_10;
pub use color::{BAR_PIXELS, hsv_to_rgb, rem_by_10, scale_u8, tri_wave};
use color::{ceil_div_by_10, fill_bar, rem_by_6, rem_by_18};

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
        /// Classic progressive left-to-right fill.
        Classic = 13,
        /// Bouncing scanner whose hue cycles with phase.
        RainbowScan = 14,
        /// Center-mirrored rainbow gradient.
        RainbowMirror = 15,
        /// Full-bar scrolling rainbow gradient.
        RainbowBar = 16,
        /// Alternating red/blue burst flashes.
        TheFuzz = 17,
        /// Scrolling 120-degree hue gradient.
        Scroll120 = 18,
        /// Mirrored complementary breathing wave.
        ComplementaryWave = 19,
        /// Bouncing scanner in the personal hue.
        PersonalScan = 20,
    }
}

impl Effect {
    /// Number of stable effect identifiers.
    pub const COUNT: u8 = 21;

    /// Return the next effect, wrapping from the last to the first.
    #[must_use]
    pub const fn next(self) -> Self {
        let next_id = if self.id() + 1 >= Self::COUNT {
            0
        } else {
            self.id() + 1
        };
        match Self::from_wire_id(next_id) {
            Some(effect) => effect,
            None => Self::Off,
        }
    }

    /// Return the previous effect, wrapping from the first to the last.
    #[must_use]
    pub const fn prev(self) -> Self {
        let prev_id = if self.id() == 0 {
            Self::COUNT - 1
        } else {
            self.id() - 1
        };
        match Self::from_wire_id(prev_id) {
            Some(effect) => effect,
            None => Self::Off,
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

#[inline(always)]
const fn center_dist(position: u8) -> u8 {
    if position < 5 {
        4 - position
    } else {
        position - 5
    }
}

#[inline(always)]
const fn bar_pos(position: u8, flip_bar: bool) -> u8 {
    if flip_bar {
        BAR_LEN - 1 - position
    } else {
        position
    }
}

/// Render an ALCM toggle-feedback bar: green when enabled, red when disabled.
pub fn render_toggle_flash(enabled: bool, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
    solid_bar(
        pixels,
        if enabled {
            [0, intensity, 0]
        } else {
            [intensity, 0, 0]
        },
    );
}

/// Render the ALCM `3R-4G-3B` color split for personal-color category feedback.
pub fn render_color_split(intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
    paint(pixels, |position| {
        if position < 3 {
            [intensity, 0, 0]
        } else if position < 7 {
            [0, intensity, 0]
        } else {
            [0, 0, intensity]
        }
    });
}

/// Scale every channel of every pixel in place for fade transitions.
pub fn fade_pixels(pixels: &mut [[u8; 3]; BAR_PIXELS], scale: u8) {
    for pixel in pixels.iter_mut() {
        for channel in pixel.iter_mut() {
            *channel = scale_u8(*channel, scale);
        }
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
            | Effect::Classic
            | Effect::RainbowScan
            | Effect::RainbowMirror
            | Effect::RainbowBar
            | Effect::TheFuzz
            | Effect::Scroll120
            | Effect::ComplementaryWave
            | Effect::PersonalScan => {}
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
        self.render_effect_oriented(effect, hue, intensity, false, pixels);
    }

    /// Render one animation frame with optional bar-direction reversal and advance one tick.
    pub fn render_effect_oriented(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        flip_bar: bool,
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
            Effect::Classic => {
                let step = phase >> 4;
                let sub = phase & 0x0f;
                let lead = (sub << 4) | sub;
                let full = hsv_to_rgb(hue, intensity);
                let head = hsv_to_rgb(hue, scale_u8(intensity, lead));
                paint(pixels, |position| {
                    if position < step {
                        full
                    } else if position == step {
                        head
                    } else {
                        [0; 3]
                    }
                });
            }
            Effect::KnightRider | Effect::Comet | Effect::RainbowScan | Effect::PersonalScan => {
                let (head, fade) = if effect == Effect::Comet {
                    (rem_by_10(phase >> 3), 48)
                } else {
                    let raw = rem_by_18(phase >> 3);
                    (if raw >= 10 { 18 - raw } else { raw }, 44)
                };
                let scan_hue = if effect == Effect::RainbowScan {
                    phase
                } else {
                    hue
                };
                let red_only = effect == Effect::KnightRider;
                let flip = flip_bar && effect == Effect::Comet;
                paint(pixels, |position| {
                    let pos = bar_pos(position, flip);
                    let distance = pos.abs_diff(head);
                    let val = intensity.saturating_sub(distance.saturating_mul(fade));
                    if red_only {
                        [val, 0, 0]
                    } else {
                        hsv_to_rgb(scan_hue, val)
                    }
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
            Effect::Rainbow | Effect::RainbowMirror | Effect::RainbowBar | Effect::Scroll120 => {
                let mirror = effect == Effect::RainbowMirror;
                let flip =
                    flip_bar && (effect == Effect::RainbowBar || effect == Effect::Scroll120);
                let step = if mirror { 51 } else { 25 };
                let is_scroll = effect == Effect::Scroll120;
                paint(pixels, |position| {
                    let pos = if mirror {
                        center_dist(position)
                    } else {
                        bar_pos(position, flip)
                    };
                    let local = phase.wrapping_add(pos.wrapping_mul(step));
                    let pixel_hue = if is_scroll {
                        hue.wrapping_add(scale_u8(85, tri_wave(local)))
                    } else {
                        local
                    };
                    hsv_to_rgb(pixel_hue, intensity)
                });
            }
            Effect::Expand | Effect::Implode => {
                let radius = rem_by_6(phase >> 4);
                let solid = hsv_to_rgb(hue, intensity);
                paint(pixels, |position| {
                    let distance = center_dist(position);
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
            Effect::TheFuzz => {
                let slot = (phase >> 2) & 0x0f;
                let on = (slot & 1) == 0;
                let right = slot >= 8;
                paint(pixels, |position| {
                    if on && (position >= 5) == right {
                        if right {
                            [0, 0, intensity]
                        } else {
                            [intensity, 0, 0]
                        }
                    } else {
                        [0; 3]
                    }
                });
            }
            Effect::Wave | Effect::ComplementaryWave => {
                let comp = effect == Effect::ComplementaryWave;
                let step = if comp { 32 } else { 21 };
                paint(pixels, |position| {
                    let second = comp && position >= 5;
                    let dist = if comp {
                        center_dist(position)
                    } else {
                        position
                    };
                    let local = phase.wrapping_add(dist.wrapping_mul(step));
                    let wave_phase = if second {
                        local.wrapping_add(128)
                    } else {
                        local
                    };
                    let pixel_hue = if second { hue.wrapping_add(128) } else { hue };
                    hsv_to_rgb(pixel_hue, scale_u8(tri_wave(wave_phase), intensity))
                });
            }
        }
    }

    /// Render the Surfdado `RunningFlywheel` single moving RGB pixel pattern.
    pub fn render_flywheel(&mut self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        let phase = self.phase;
        self.phase = self.phase.wrapping_add(1);
        let active = rem_by_10(phase);
        let cycle = rem_by_6(div_by_10(phase));
        let channel = if cycle >= 3 { cycle - 3 } else { cycle };
        let color = match channel {
            0 => [intensity, 0, 0],
            1 => [0, intensity, 0],
            _ => [0, 0, intensity],
        };
        solid_bar(pixels, [0; 3]);
        if let Some(slot) = pixels.get_mut(usize::from(active)) {
            *slot = color;
        }
    }

    /// Render Surfdado handtest mode: four pulsing center amber LEDs (`3..7`)
    /// plus outer blue indicators on pixels `0` (left) and `9` (right).
    pub fn render_handtest_idle(
        &mut self,
        pads: crate::FootpadState,
        phase: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let pulse = scale_u8(intensity, 128 + (tri_wave(phase) >> 1));
        let amber = [pulse, pulse >> 1, 0];
        let blue = [0, 0, intensity];
        let left = match pads {
            crate::FootpadState::Left | crate::FootpadState::Both => true,
            crate::FootpadState::None | crate::FootpadState::Right => false,
        };
        let right = match pads {
            crate::FootpadState::Right | crate::FootpadState::Both => true,
            crate::FootpadState::None | crate::FootpadState::Left => false,
        };
        paint(pixels, |position| {
            if (3..7).contains(&position) {
                amber
            } else if (position == 0 && left) || (position == BAR_LEN - 1 && right) {
                blue
            } else {
                [0; 3]
            }
        });
    }

    /// Render Surfdado `Charge_Flag = 3` solid green-tinted white.
    pub fn render_fully_charged(&mut self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        solid_bar(
            pixels,
            [
                scale_u8(50, intensity),
                scale_u8(150, intensity),
                scale_u8(50, intensity),
            ],
        );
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

    /// Render a red critical-battery pulse spanning 10%..=100% of `intensity`.
    pub fn render_critical_battery_pulse(
        &mut self,
        phase: u8,
        intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let pulse = scale_u8(intensity, 26 + scale_u8(229, tri_wave(phase)));
        solid_bar(pixels, [pulse, 0, 0]);
    }
}
