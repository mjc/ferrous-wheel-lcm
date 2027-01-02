//! Integer-only animation patterns for the ten-pixel light bar.

mod color;
mod originals;
#[cfg(test)]
mod tests;

use color::rem_by_6;
pub use color::{
    BAR_PIXELS, fill_bar, fill_range, hsv_to_rgb, pixels_for_percent, rem_by_10, scale_pct_to_u8,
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

    /// Effect-ID mask for animations affected by a hue preview.
    pub const HUE_PREVIEW_MASK: u32 = {
        let mut mask = 0;
        let mut id = 0;
        while id < Self::COUNT {
            if let Some(effect) = Self::from_wire_id(id)
                && effect.accepts_hue_preview()
            {
                mask |= 1u32 << id;
            }
            id += 1;
        }
        mask
    };

    /// Legacy wire IDs retired from pad/menu cycling while remaining valid in
    /// saved preferences (`KnightRider`, `Rainbow`, `Implode`, `Police`,
    /// `RainbowScan`, `RainbowMirror`, `Scroll120`, `ComplementaryWave`).
    const HIDDEN_LEGACY_MASK: u32 =
        (1 << 3) | (1 << 5) | (1 << 8) | (1 << 11) | (1 << 14) | (1 << 15) | (1 << 18) | (1 << 19);

    /// Return whether this legacy effect is retained for saved settings but hidden from cycling.
    #[must_use]
    pub const fn is_hidden_legacy(self) -> bool {
        match self {
            Self::KnightRider
            | Self::Rainbow
            | Self::Implode
            | Self::Police
            | Self::RainbowScan
            | Self::RainbowMirror
            | Self::Scroll120
            | Self::ComplementaryWave => true,
            Self::Off
            | Self::Solid
            | Self::Battery
            | Self::Fire
            | Self::Breathe
            | Self::Expand
            | Self::Sparkle
            | Self::Comet
            | Self::Wave
            | Self::Classic
            | Self::RainbowBar
            | Self::TheFuzz
            | Self::PersonalScan
            | Self::Temper
            | Self::Interference
            | Self::EddyCurrent
            | Self::Weld => false,
        }
    }

    /// Return whether this effect uses the rider's personal hue.
    #[must_use]
    pub const fn uses_personal_hue(self) -> bool {
        match self {
            Self::PersonalScan => true,
            Self::Off
            | Self::Solid
            | Self::Battery
            | Self::KnightRider
            | Self::Fire
            | Self::Rainbow
            | Self::Breathe
            | Self::Expand
            | Self::Implode
            | Self::Sparkle
            | Self::Comet
            | Self::Police
            | Self::Wave
            | Self::Classic
            | Self::RainbowScan
            | Self::RainbowMirror
            | Self::RainbowBar
            | Self::TheFuzz
            | Self::Scroll120
            | Self::ComplementaryWave
            | Self::Temper
            | Self::Interference
            | Self::EddyCurrent
            | Self::Weld => false,
        }
    }

    /// Return whether a hue preview affects this effect's rendered colors.
    #[must_use]
    pub const fn accepts_hue_preview(self) -> bool {
        match self {
            Self::Solid
            | Self::KnightRider
            | Self::Breathe
            | Self::Expand
            | Self::Implode
            | Self::Sparkle
            | Self::Comet
            | Self::Wave
            | Self::Classic
            | Self::RainbowScan
            | Self::ComplementaryWave
            | Self::PersonalScan => true,
            Self::Off
            | Self::Battery
            | Self::Fire
            | Self::Rainbow
            | Self::Police
            | Self::RainbowMirror
            | Self::RainbowBar
            | Self::TheFuzz
            | Self::Scroll120
            | Self::Temper
            | Self::Interference
            | Self::EddyCurrent
            | Self::Weld => false,
        }
    }

    /// Return the phase increment for an original time-based effect.
    #[must_use]
    pub const fn original_speed(self) -> Option<u8> {
        // Per-effect 16-bit phase increments for nominal 125 Hz ticks
        // (`round(65536 / (125 * period_s))`):
        // Temper 2.4s, Interference 3.6s, EddyCurrent 2.8s, Weld 3.0s.
        const ORIGINAL_SPEED: [u8; 4] = [218, 146, 187, 175];
        let idx = self.id().wrapping_sub(Self::Temper.id());
        #[expect(
            clippy::as_conversions,
            reason = "const fn lacks usize::from; idx is bounds-checked < 4"
        )]
        if idx < 4 {
            Some(ORIGINAL_SPEED[idx as usize])
        } else {
            None
        }
    }

    /// Step forward or backward to the next visible effect, wrapping at both ends.
    #[must_use]
    pub const fn step(self, forward: bool) -> Self {
        let mut next_id = self.id();
        loop {
            next_id = if forward {
                if next_id == Self::COUNT - 1 {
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

/// Distance from the nearer of the two central pixels.
#[inline(always)]
const fn center_dist(position: u8) -> u8 {
    const HALF: u8 = BAR_LEN / 2;
    if position < HALF {
        HALF - 1 - position
    } else {
        position - HALF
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
        *channel = v.saturating_sub((v >> 3).max(1));
    }
}

/// Inputs shared by every pixel of one animation tick.
struct Frame {
    effect: Effect,
    phase: u8,
    random: u8,
    hue: u8,
    intensity: u8,
    flip: bool,
}

/// When an animation tick advances relative to the phase used for drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StepOrder {
    /// Use the current phase and leave animation state unchanged.
    Hold,
    /// Advance one tick and use the new phase.
    AdvanceBefore,
    /// Use the current phase and advance one tick.
    AdvanceAfter,
}

impl StepOrder {
    /// Advance before drawing when a tick is due, or hold between ticks.
    #[inline]
    #[must_use]
    pub const fn before_if(advance: bool) -> Self {
        if advance {
            Self::AdvanceBefore
        } else {
            Self::Hold
        }
    }
}

/// Bar direction for effects that support reversal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    /// Use the effect's normal direction.
    Normal,
    /// Reverse the effect's direction.
    Flipped,
}

impl Direction {
    /// Select the reversed direction when `flip` is true.
    #[inline]
    #[must_use]
    pub const fn from_flip(flip: bool) -> Self {
        if flip { Self::Flipped } else { Self::Normal }
    }
}

/// Animation pacing and bar direction packed into one byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct RenderOptions(u8);

impl RenderOptions {
    const ADVANCE_AFTER: u8 = 1 << 2;

    /// Combine a step order and bar direction.
    #[inline]
    #[must_use]
    pub const fn new(step: StepOrder, direction: Direction) -> Self {
        let step = match step {
            StepOrder::Hold => 0,
            StepOrder::AdvanceBefore => ANIM_ADVANCE_BEFORE,
            StepOrder::AdvanceAfter => Self::ADVANCE_AFTER,
        };
        let direction = match direction {
            Direction::Normal => 0,
            Direction::Flipped => ANIM_FLIP,
        };
        Self(step | direction)
    }
}

impl Frame {
    #[inline(never)]
    fn legacy_pixel(&self, pos: u8) -> Option<[u8; 3]> {
        let phase = self.phase;
        let intensity = self.intensity;
        let mut hue = self.hue;
        let value = match self.effect {
            // Each position has a 16-phase ramp. Expand its four bits to a full byte.
            Effect::Classic => scale_u8(intensity, phase.saturating_sub(pos << 4).min(15) * 17),
            Effect::Fire => {
                let pos = bar_pos(pos, self.flip);
                // Two waves move heat along the bar, from red tips to an amber base.
                let wave1 = tri_wave(phase.wrapping_sub(pos.wrapping_mul(31)));
                let wave2 = tri_wave(phase.wrapping_mul(2).wrapping_add(pos.wrapping_mul(67)));
                let flicker = u8::midpoint(wave1, wave2);
                let base_heat = 235 - pos * 24;
                let boost =
                    ((u16::from(flicker) * (50 + u16::from(pos) * 14)) >> 8).to_le_bytes()[0];
                let heat = base_heat.saturating_add(boost);
                hue = heat >> 3;
                scale_u8(heat, intensity)
            }
            Effect::KnightRider | Effect::RainbowScan | Effect::PersonalScan | Effect::Comet => {
                let step = phase >> 3;
                let (head, fade) = if self.effect == Effect::Comet {
                    (bar_pos(rem_by_10(step), self.flip), 48)
                } else {
                    let step = if step >= 18 { step - 18 } else { step };
                    (9 - step.abs_diff(9), 44)
                };
                intensity.saturating_sub(pos.abs_diff(head).saturating_mul(fade))
            }
            Effect::Rainbow | Effect::RainbowMirror | Effect::RainbowBar | Effect::Scroll120 => {
                hue = phase.wrapping_add(bar_pos(pos, self.flip).wrapping_mul(25));
                intensity
            }
            Effect::Expand | Effect::Implode => {
                if center_dist(pos) <= rem_by_6(phase >> 4) {
                    intensity
                } else {
                    0
                }
            }
            Effect::Sparkle => {
                if self.random.wrapping_add(pos.wrapping_mul(29)) & 7 == 0 {
                    scale_u8(intensity, (15 - (phase & 15)) * 17)
                } else {
                    0
                }
            }
            Effect::Police | Effect::TheFuzz => {
                let right = phase & 64 != 0;
                hue = if right { 172 } else { 0 };
                if phase & 8 == 0 && (pos >= 5) == right {
                    intensity
                } else {
                    0
                }
            }
            Effect::Wave | Effect::ComplementaryWave => scale_u8(
                tri_wave(phase.wrapping_add(pos.wrapping_mul(21))),
                intensity,
            ),
            Effect::Temper | Effect::Interference | Effect::EddyCurrent | Effect::Weld => {
                return None;
            }
            Effect::Solid => intensity,
            Effect::Battery => {
                hue = 86;
                intensity
            }
            Effect::Off => 0,
            Effect::Breathe => scale_u8(tri_wave(phase), intensity),
        };
        Some(if value == 0 {
            [0; 3]
        } else {
            hsv_to_rgb(hue, value)
        })
    }
}

pub(crate) use color::div_by_10;

/// Reverse the bar direction.
pub const ANIM_FLIP: u8 = 1 << 0;
/// Advance animation state before rendering.
pub const ANIM_ADVANCE_BEFORE: u8 = 1 << 1;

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
        self.render_effect_with_step(
            effect,
            0,
            0,
            RenderOptions::new(StepOrder::AdvanceAfter, Direction::Normal),
            None,
        );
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

    /// Render one animation frame, advancing state beforehand only when `advance` is `true`.
    ///
    /// Used by 250 Hz refresh loops so pixels can redraw at 4 ms intervals while
    /// animations advance at their nominal 125 Hz cadence without jumping early.
    pub fn render_effect_paced(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        advance: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.render_effect_with_step(
            effect,
            hue,
            intensity,
            RenderOptions::new(StepOrder::before_if(advance), Direction::Normal),
            Some(pixels),
        );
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
        self.render_effect_with_step(
            effect,
            hue,
            intensity,
            RenderOptions::new(StepOrder::AdvanceAfter, Direction::from_flip(flip_bar)),
            Some(pixels),
        );
    }

    /// Render one frame when `draw` is `true`, or advance phase/RNG only when `false`.
    #[cfg(not(target_os = "none"))]
    pub fn render_or_advance_oriented(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        flip_bar: bool,
        draw: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.render_effect_with_step(
            effect,
            hue,
            intensity,
            RenderOptions::new(StepOrder::AdvanceAfter, Direction::from_flip(flip_bar)),
            draw.then_some(pixels),
        );
    }

    /// Render one frame when `draw` is `true`, using packed pacing flags.
    pub fn render_or_advance_paced(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        flags: u8,
        draw: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.render_effect_with_step(
            effect,
            hue,
            intensity,
            RenderOptions(flags & (ANIM_FLIP | ANIM_ADVANCE_BEFORE)),
            draw.then_some(pixels),
        );
    }

    /// Draw an effect with the given pacing and bar direction.
    ///
    /// Pass `None` when an overlay hides the bar. The tick still updates phase
    /// and random state as dictated by the effect and step order.
    #[inline(never)]
    pub fn render_effect_with_step(
        &mut self,
        effect: Effect,
        hue: u8,
        intensity: u8,
        options: RenderOptions,
        pixels: Option<&mut [[u8; 3]; BAR_PIXELS]>,
    ) {
        let speed = effect.original_speed();
        let is_sparkle = effect == Effect::Sparkle;

        if options.0 & ANIM_ADVANCE_BEFORE != 0 {
            self.phase = self.phase.wrapping_add(1);
            if let Some(speed) = speed {
                self.subphase = self.subphase.wrapping_add(u16::from(speed));
            }
            // Retrigger Sparkle every 16 ticks (~128 ms / 7.8 Hz) so twinkles fade cleanly.
            if is_sparkle && self.phase & 15 == 0 {
                self.next_random();
            }
        }
        let effect_phase = if speed.is_some() {
            self.subphase.to_le_bytes()[1]
        } else {
            self.phase
        };
        if options.0 & RenderOptions::ADVANCE_AFTER != 0 {
            self.phase = self.phase.wrapping_add(1);
            if let Some(speed) = speed {
                self.subphase = self.subphase.wrapping_add(u16::from(speed));
            }
            if is_sparkle {
                self.next_random();
            }
        }
        let Some(pixels) = pixels else {
            return;
        };
        let frame = Frame {
            effect,
            phase: effect_phase,
            random: self.random.to_le_bytes()[0],
            hue,
            intensity,
            flip: options.0 & ANIM_FLIP != 0,
        };
        if let Some(original) = originals::from_effect(effect) {
            originals::render(original, effect_phase, intensity, pixels);
        } else {
            for (pos, pixel) in (0..BAR_LEN).zip(pixels.iter_mut()) {
                if let Some(rgb) = frame.legacy_pixel(pos) {
                    *pixel = rgb;
                }
            }
        }
    }

    /// Render the Surfdado `RunningFlywheel` single moving RGB pixel pattern.
    #[cfg(not(target_os = "none"))]
    pub fn render_flywheel(&mut self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        self.render_flywheel_with_step(intensity, StepOrder::AdvanceAfter, pixels);
    }

    /// Render the Surfdado `RunningFlywheel` pattern, advancing phase beforehand
    /// only when `advance` is `true` for 250 Hz refresh loops.
    pub fn render_flywheel_paced(
        &mut self,
        intensity: u8,
        advance: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        self.render_flywheel_with_step(intensity, StepOrder::before_if(advance), pixels);
    }

    /// Draw the Surfdado `RunningFlywheel` pattern using the selected step order.
    #[inline]
    pub fn render_flywheel_with_step(
        &mut self,
        intensity: u8,
        step: StepOrder,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let next_phase = self.phase.wrapping_add(1);
        let phase = if step == StepOrder::AdvanceBefore {
            next_phase
        } else {
            self.phase
        };
        if step != StepOrder::Hold {
            self.phase = next_phase;
        }
        Self::paint_flywheel(phase, intensity, pixels);
    }

    fn paint_flywheel(phase: u8, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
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

#[cfg(test)]
mod effect_tests {
    use super::Effect;

    #[test]
    fn hue_preview_mask_matches_rendered_hue_response() {
        for id in 0..Effect::COUNT {
            let effect = Effect::from_wire_id(id).expect("all effect IDs are defined");
            let mut first_animator = super::Animator::new();
            let mut second_animator = super::Animator::new();
            let mut first_pixels = [[0; 3]; super::BAR_PIXELS];
            let mut second_pixels = [[0; 3]; super::BAR_PIXELS];
            let hue_changes_output = (0..64).any(|_| {
                first_animator.render_effect(effect, 17, 200, &mut first_pixels);
                second_animator.render_effect(effect, 173, 200, &mut second_pixels);
                first_pixels != second_pixels
            });
            assert_eq!(
                hue_changes_output,
                effect.accepts_hue_preview(),
                "hue preview classification differs from rendered output for {effect:?}"
            );
            assert_eq!(
                Effect::HUE_PREVIEW_MASK & (1u32 << id) != 0,
                hue_changes_output,
                "hue preview mask differs from rendered output for {effect:?}"
            );
        }
    }
}
