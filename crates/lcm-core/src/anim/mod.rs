//! Integer-only animation patterns for the ten-pixel light bar.

mod color;
mod originals;
#[cfg(test)]
mod tests;

use color::rem_by_6;
pub use color::{
    BAR_PIXELS, ceil_div_by_10, fill_bar, fill_range, hsv_to_rgb, rem_by_10, scale_pct_to_u8,
    scale_u8, tri_wave,
};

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
        /// Ferrous Wheel signature: hot center pulses cooling outward.
        Temper = 21,
        /// Ferrous Wheel: two-wave constructive/destructive interference.
        Interference = 22,
        /// Ferrous Wheel: opposing magnetic trails with white-hot overlap.
        EddyCurrent = 23,
        /// Ferrous Wheel: moving white-hot arc throwing cooling sparks.
        Weld = 24,
    }
}

impl Effect {
    /// Number of stable effect identifiers (21 legacy IDs + 4 originals).
    pub const COUNT: u8 = 25;

    /// Legacy wire IDs retired from pad/menu cycling while remaining valid in
    /// saved preferences (`KnightRider`, `Rainbow`, `Implode`, `Police`,
    /// `RainbowScan`, `RainbowMirror`, `Scroll120`, `ComplementaryWave`).
    const HIDDEN_LEGACY_MASK: u32 =
        (1 << 3) | (1 << 5) | (1 << 8) | (1 << 11) | (1 << 14) | (1 << 15) | (1 << 18) | (1 << 19);

    /// Step forward or backward to the next visible effect, wrapping at both ends.
    #[must_use]
    pub const fn step(self, forward: bool) -> Self {
        let mut next_id = self.id();
        loop {
            next_id = if forward {
                if next_id + 1 >= Self::COUNT {
                    0
                } else {
                    next_id + 1
                }
            } else if next_id == 0 {
                Self::COUNT - 1
            } else {
                next_id - 1
            };
            if Self::HIDDEN_LEGACY_MASK & (1u32 << next_id) == 0 {
                break;
            }
        }
        match Self::from_wire_id(next_id) {
            Some(effect) => effect,
            None => Self::Off,
        }
    }

    /// Return the next effect, wrapping from the last to the first.
    #[must_use]
    pub const fn next(self) -> Self {
        self.step(true)
    }

    /// Return the previous effect, wrapping from the first to the last.
    #[cfg(test)]
    #[must_use]
    pub const fn prev(self) -> Self {
        self.step(false)
    }
}

/// Animation state. Keep this small enough for the Cortex-M0 display task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Animator {
    phase: u8,
    random: u16,
    subphase: u16,
}

impl Default for Animator {
    fn default() -> Self {
        Self::new()
    }
}

const BAR_LEN: u8 = BAR_PIXELS.to_le_bytes()[0];

/// Set the whole status bar to a single color.
pub fn solid_bar(pixels: &mut [[u8; 3]; BAR_PIXELS], color: [u8; 3]) {
    fill_bar(pixels, BAR_LEN, color);
}

#[inline(always)]
const fn center_dist(position: u8) -> u8 {
    let x = i32::from_le_bytes([position, 0, 0, 0]) - 5;
    (x ^ (x >> 31)).to_le_bytes()[0]
}

#[inline(always)]
const fn bar_pos(position: u8, flip_bar: bool) -> u8 {
    if flip_bar {
        BAR_LEN - 1 - position
    } else {
        position
    }
}

// Shared half-range pulse curve for charging and handtest-idle overlays.
/// Pulse `intensity` over `50%..=100%` using a triangle wave.
#[inline(never)]
#[must_use]
pub fn pulse_half(intensity: u8, phase: u8) -> u8 {
    scale_u8(intensity, 128 + (tri_wave(phase) >> 1))
}

/// Decay every channel in place toward zero by ~1/8 per frame (~750 ms at 40 Hz).
pub fn decay_pixels(pixels: &mut [[u8; 3]; BAR_PIXELS]) {
    for channel in pixels.as_flattened_mut() {
        let v = *channel;
        if v != 0 {
            *channel = v - (v >> 3).max(1);
        }
    }
}

/// Legacy wire aliases resolve once, before the ten-pixel loop.
#[derive(Clone, Copy)]
enum Pattern {
    Classic,
    Fire,
    Scan,
    Rainbow,
    Expand,
    Sparkle,
    Police,
    Wave,
}

/// Keep the four inputs in Thumb argument registers. The first two bytes
/// contain the pattern-specific phase and random sample or precomputed level.
#[inline(never)]
fn effect_pixel(pattern: Pattern, position: u8, hue: u8, packed: u32) -> (u8, u8) {
    let [phase, extra, intensity, flip] = packed.to_le_bytes();
    match pattern {
        Pattern::Classic => (
            hue,
            if position < phase {
                intensity
            } else if position == phase {
                extra
            } else {
                0
            },
        ),
        Pattern::Fire => (
            12,
            intensity
                .saturating_sub(position * 12)
                .saturating_add(extra & 31)
                .min(intensity),
        ),
        Pattern::Scan => (
            hue,
            intensity.saturating_sub(position.abs_diff(phase).saturating_mul(extra)),
        ),
        Pattern::Rainbow => (
            phase.wrapping_add(bar_pos(position, flip != 0).wrapping_mul(25)),
            intensity,
        ),
        Pattern::Expand => (
            hue,
            if center_dist(position) <= phase {
                intensity
            } else {
                0
            },
        ),
        Pattern::Sparkle => (
            hue,
            if extra.wrapping_add(position.wrapping_mul(29)) & 7 == 0 {
                intensity
            } else {
                0
            },
        ),
        Pattern::Police => (
            hue,
            if (position >= 5) == (phase >= 8) {
                extra
            } else {
                0
            },
        ),
        Pattern::Wave => (
            hue,
            scale_u8(
                tri_wave(phase.wrapping_add(position.wrapping_mul(21))),
                intensity,
            ),
        ),
    }
}

pub(crate) use color::div_by_10;

impl Animator {
    const RNG_SEED: u16 = 0xace1;

    /// Create a new animation state with the `0xace1` random seed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: 0,
            random: Self::RNG_SEED,
            subphase: 0,
        }
    }

    /// Return the current animation phase.
    #[cfg(test)]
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
    #[cfg(test)]
    pub fn advance(&mut self, effect: Effect) {
        self.step_effect_oriented(effect, 0, 0, false, None);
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
        self.step_effect_oriented(effect, hue, intensity, flip_bar, Some(pixels));
    }

    /// Render one frame when `draw` is `true`, or advance phase/RNG only when `false`.
    pub fn render_or_advance_oriented(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        flip_bar: bool,
        draw: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.step_effect_oriented(effect, hue, intensity, flip_bar, draw.then_some(pixels));
    }

    #[inline(never)]
    fn step_effect_oriented(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        flip_bar: bool,
        pixels: Option<&mut [[u8; 3]; BAR_PIXELS]>,
    ) {
        // Per-effect 16-bit phase increments for nominal 40 Hz ticks
        // (`round(65536 / (40 * period_s))`):
        // Temper 3.6s, Interference 7.2s, EddyCurrent 4.8s, Weld 4.6s.
        const ORIGINAL_SPEED: [u16; 4] = [455, 228, 341, 356];

        let phase = self.phase;
        self.phase = phase.wrapping_add(1);
        let original_idx = effect.id().wrapping_sub(Effect::Temper.id());
        let effect_phase = if let Some(&speed) = ORIGINAL_SPEED.get(usize::from(original_idx)) {
            let now = self.subphase;
            self.subphase = now.wrapping_add(speed);
            now.to_le_bytes()[1]
        } else {
            phase
        };
        if effect == Effect::Fire || effect == Effect::Sparkle {
            self.next_random();
        }
        let Some(pixels) = pixels else {
            return;
        };
        let mut extra = self.random.to_le_bytes()[0];
        let mut hue = hue;
        let mut phase = effect_phase;
        let pattern = match effect {
            Effect::Off => return solid_bar(pixels, [0; 3]),
            Effect::Solid => return solid_bar(pixels, hsv_to_rgb(hue, intensity)),
            Effect::Battery => return solid_bar(pixels, hsv_to_rgb(86, intensity)),
            Effect::Breathe => {
                return solid_bar(
                    pixels,
                    hsv_to_rgb(hue, scale_u8(tri_wave(phase), intensity)),
                );
            }
            Effect::Classic => {
                extra = scale_u8(intensity, (phase & 15) * 17);
                phase >>= 4;
                Pattern::Classic
            }
            Effect::Fire => Pattern::Fire,
            Effect::Comet => {
                phase = bar_pos(rem_by_10(phase >> 3), flip_bar);
                extra = 48;
                Pattern::Scan
            }
            Effect::KnightRider | Effect::RainbowScan | Effect::PersonalScan => {
                extra = 44;
                phase >>= 3;
                if phase >= 18 {
                    phase -= 18;
                }
                if phase >= 10 {
                    phase = 18 - phase;
                }
                Pattern::Scan
            }
            Effect::Rainbow | Effect::RainbowMirror | Effect::RainbowBar | Effect::Scroll120 => {
                Pattern::Rainbow
            }
            Effect::Expand | Effect::Implode => {
                phase = rem_by_6(phase >> 4);
                Pattern::Expand
            }
            Effect::Sparkle => Pattern::Sparkle,
            Effect::Police | Effect::TheFuzz => {
                phase = (phase >> 2) & 15;
                hue = if phase >= 8 { 172 } else { 0 };
                extra = if phase & 1 == 0 { intensity } else { 0 };
                Pattern::Police
            }
            Effect::Wave | Effect::ComplementaryWave => Pattern::Wave,
            Effect::Weld => return originals::render_weld(phase, intensity, pixels),
            Effect::Temper | Effect::Interference | Effect::EddyCurrent => {
                let packed = u32::from_le_bytes([phase, 0, intensity, 0]);
                for (pos, pixel) in (0..BAR_LEN).zip(pixels.iter_mut()) {
                    *pixel = originals::original_pixel(effect, pos, packed);
                }
                return;
            }
        };
        let packed = u32::from_le_bytes([phase, extra, intensity, u8::from(flip_bar)]);
        for (position, pixel) in (0..BAR_LEN).zip(pixels.iter_mut()) {
            let (h, v) = effect_pixel(pattern, position, hue, packed);
            *pixel = hsv_to_rgb(h, v);
        }
    }

    /// Render the Surfdado `RunningFlywheel` single moving RGB pixel pattern.
    pub fn render_flywheel(&mut self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        let phase = self.phase;
        self.phase = self.phase.wrapping_add(1);
        let active = rem_by_10(phase);
        let cycle = rem_by_6(div_by_10(phase));
        let channel = if cycle >= 3 { cycle - 3 } else { cycle };
        solid_bar(pixels, [0; 3]);
        if let Some(ch) = pixels
            .get_mut(usize::from(active))
            .and_then(|slot| slot.get_mut(usize::from(channel)))
        {
            *ch = intensity;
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
        let pulse = pulse_half(intensity, phase);
        fill_range(pixels, 3, 7, [pulse, pulse >> 1, 0]);
        let blue = [0, 0, intensity];
        let pad_bits = pads.id();
        if pad_bits & 1 != 0 {
            pixels[0] = blue;
        }
        if pad_bits & 2 != 0 {
            pixels[BAR_PIXELS - 1] = blue;
        }
    }
}
