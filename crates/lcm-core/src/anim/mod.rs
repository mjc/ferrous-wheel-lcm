//! Integer-only animation patterns for the ten-pixel light bar.

mod color;
mod originals;
#[cfg(test)]
mod tests;

use core::num::NonZeroU8;

pub(crate) use color::div_by_10;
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
        /// Ferrous Wheel: slow drifting aurora waves.
        Aurora = 22,
        /// Ferrous Wheel: turquoise and violet beads merging at center.
        Flux = 23,
        /// Ferrous Wheel: two-wave constructive/destructive interference.
        Interference = 24,
        /// Ferrous Wheel: opposing magnetic trails with white-hot overlap.
        EddyCurrent = 25,
        /// Ferrous Wheel: moving white-hot arc throwing cooling sparks.
        Weld = 26,
    }
}

impl Effect {
    /// Number of stable effect identifiers (21 legacy IDs + 6 originals).
    pub const COUNT: u8 = 27;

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
    #[must_use]
    pub const fn prev(self) -> Self {
        self.step(false)
    }
}

/// Animation state. Keep this small enough for the Cortex-M0 display task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Animator {
    phase: u8,
    random: u16,
    subphase: u16,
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
    for (position, pixel) in (0..BAR_LEN).zip(pixels.iter_mut()) {
        *pixel = [0; 3];
        let ch = if position < 3 {
            0
        } else if position < 7 {
            1
        } else {
            2
        };
        pixel[ch] = intensity;
    }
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

/// Scale every channel of every pixel in place for fade transitions.
pub fn fade_pixels(pixels: &mut [[u8; 3]; BAR_PIXELS], scale: u8) {
    for pixel in pixels.iter_mut() {
        for channel in pixel.iter_mut() {
            *channel = scale_u8(*channel, scale);
        }
    }
}

/// Evaluate one pixel's `(hue, value)` for the deduplicated legacy effects
/// with all parameters passed in `r0..=r3` (`packed = [phase, random, intensity, flip_bar]`)
/// outside the 10-pixel loop so LLVM's LICM does not hoist all arms onto a large
/// Thumb-1 stack frame.
#[inline(never)]
fn effect_pixel(effect: Effect, position: u8, hue: u8, packed: u32) -> (u8, u8) {
    const HUE_RED: u8 = 0;
    const HUE_FIRE: u8 = 12;
    const HUE_GREEN: u8 = 86;
    const HUE_BLUE: u8 = 172;
    // Remap all 21 legacy wire IDs (0..=20) to 9 dense math groups so retired
    // IDs alias cleanly to their retained visual behavior with zero jump bloat.
    const GROUP: [u8; 21] = [
        0, // 0: Off
        0, // 1: Solid
        1, // 2: Battery
        3, // 3: KnightRider -> PersonalScan
        3, // 4: Fire
        4, // 5: Rainbow -> RainbowBar
        0, // 6: Breathe
        5, // 7: Expand
        5, // 8: Implode -> Expand
        6, // 9: Sparkle
        3, // 10: Comet
        7, // 11: Police -> TheFuzz
        8, // 12: Wave
        2, // 13: Classic
        3, // 14: RainbowScan -> PersonalScan
        4, // 15: RainbowMirror -> RainbowBar
        4, // 16: RainbowBar
        7, // 17: TheFuzz
        4, // 18: Scroll120 -> RainbowBar
        8, // 19: ComplementaryWave -> Wave
        3, // 20: PersonalScan
    ];

    let [phase, random, intensity, flip_byte] = packed.to_le_bytes();
    let flip_bar = flip_byte != 0;
    let group = GROUP.get(usize::from(effect.id())).copied().unwrap_or(0);

    match group {
        0 => {
            if effect == Effect::Off {
                (HUE_RED, 0)
            } else if effect == Effect::Breathe {
                (hue, scale_u8(tri_wave(phase), intensity))
            } else {
                (hue, intensity)
            }
        }
        1 => (
            HUE_GREEN,
            if position < ceil_div_by_10(intensity) {
                intensity
            } else {
                0
            },
        ),
        2 => {
            let step = phase >> 4;
            let sub = phase & 0x0f;
            let val = if position < step {
                intensity
            } else if position == step {
                scale_u8(intensity, (sub << 4) | sub)
            } else {
                0
            };
            (hue, val)
        }
        3 => {
            if effect == Effect::Fire {
                (
                    HUE_FIRE,
                    intensity
                        .saturating_sub(position.wrapping_mul(12))
                        .saturating_add(random & 31)
                        .min(intensity),
                )
            } else {
                let is_comet = effect == Effect::Comet;
                let step = phase >> 3;
                let (head, fade, pos) = if is_comet {
                    (rem_by_10(step), 48, bar_pos(position, flip_bar))
                } else {
                    let raw = if step >= 18 { step - 18 } else { step };
                    (if raw >= 10 { 18 - raw } else { raw }, 44, position)
                };
                let drop = i32::from(intensity) - i32::from(pos.abs_diff(head)) * fade;
                (hue, if drop > 0 { drop.to_le_bytes()[0] } else { 0 })
            }
        }
        4 => (
            phase.wrapping_add(bar_pos(position, flip_bar).wrapping_mul(25)),
            intensity,
        ),
        5 => {
            let radius = rem_by_6(phase >> 4);
            let lit = center_dist(position) <= radius;
            (hue, if lit { intensity } else { 0 })
        }
        6 => (
            hue,
            if random.wrapping_add(position.wrapping_mul(29)) & 7 == 0 {
                intensity
            } else {
                0
            },
        ),
        7 => {
            let slot = (phase >> 2) & 0x0f;
            let right = slot >= 8;
            (
                if right { HUE_BLUE } else { HUE_RED },
                if (slot & 1) == 0 && (position >= 5) == right {
                    intensity
                } else {
                    0
                },
            )
        }
        _ => {
            let local = phase.wrapping_add(position.wrapping_mul(21));
            (hue, scale_u8(tri_wave(local), intensity))
        }
    }
}

impl Animator {
    const RNG_SEED: u16 = 0xace1;

    /// Create a new animation state (all-zero representation, XOR-seeded with `0xace1`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: 0,
            random: 0,
            subphase: 0,
        }
    }

    /// Return the current animation phase.
    #[must_use]
    pub const fn phase(&self) -> u8 {
        self.phase
    }

    #[inline(always)]
    fn next_random(&mut self) {
        let mut x = self.random ^ Self::RNG_SEED;
        x ^= x << 7;
        x ^= x >> 9;
        x ^= x << 8;
        self.random = x ^ Self::RNG_SEED;
    }

    /// Advance the animation without drawing a bar hidden by a higher priority scene.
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
        // Temper 3.6s, Aurora 16s, Flux 4.8s, Interference 7.2s, EddyCurrent 4.8s, Weld 4.6s.
        const ORIGINAL_SPEED: [u16; 6] = [455, 102, 341, 228, 341, 356];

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
        let packed = u32::from_le_bytes([
            effect_phase,
            (self.random ^ Self::RNG_SEED).to_le_bytes()[0],
            intensity,
            u8::from(flip_bar),
        ]);
        let is_original = effect.id() >= Effect::Temper.id();
        for (position, pixel) in (0..BAR_LEN).zip(pixels.iter_mut()) {
            *pixel = if is_original {
                originals::original_pixel(effect, position, packed)
            } else {
                let (pixel_hue, pixel_val) = effect_pixel(effect, position, hue, packed);
                hsv_to_rgb(pixel_hue, pixel_val)
            };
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
        let (start, end) = match pads {
            crate::FootpadState::None => (0, 0),
            crate::FootpadState::Left => (0, 5),
            crate::FootpadState::Right => (5, BAR_LEN),
            crate::FootpadState::Both => (0, BAR_LEN),
        };
        fill_range(pixels, start, end, [0, intensity, 0]);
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
        let pulse = pulse_half(intensity, phase);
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
