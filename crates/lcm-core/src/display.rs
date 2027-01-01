//! Pure display targets. Hardware PWM, LED timing and beeper cadence are separate.
use core::num::{NonZeroU8, NonZeroU16};

use crate::{FootpadState, Motion, Percent, Source, Telemetry, prefs::DutyAlertThreshold};

use crate::anim::{BAR_PIXELS, div_by_10, scale_u8};

/// Minimum absolute ERPM required before updating forward/reverse headlight direction.
const DIRECTION_ERPM_DEADBAND: u32 = 100;
/// Parked pitch range (degrees) where the headlight is hidden to indicate lifting.
const LIFT_HIDE_PITCH_RANGE: core::ops::Range<u8> = 76..105;
/// Duty percentage at which the status bar switches from battery to duty gauge.
const DUTY_BAR_MIN: u8 = 70;
/// Battery percentage at or below which the status bar renders red (always visible).
const BATTERY_RED_MAX_PCT: u8 = 20;
/// Battery percentage threshold where the amber zone begins.
const BATTERY_AMBER_MIN_PCT: u8 = BATTERY_RED_MAX_PCT + 1;
/// Battery percentage at or below which the status bar renders amber (always visible).
const BATTERY_AMBER_MAX_PCT: u8 = 40;
/// Absolute ERPM above which riding footpad indicators begin fading out.
const FOOTPAD_FADE_START_ERPM: u32 = 250;
/// Absolute ERPM at or above which riding footpad indicators finish fading out.
const FOOTPAD_FADE_END_ERPM: u32 = 475;
/// Reciprocals `round(255 / fade)` for `fade = 1 + (|erpm| - 250) / 25` over `1..=9`.
const FOOTPAD_FADE_RECIP: [u8; 9] = [255, 128, 85, 64, 51, 43, 36, 32, 28];
/// Minimum absolute ERPM (exclusive) for ALCM slow-riding battery display.
const SLOW_RIDE_MIN_ERPM: u32 = 20;
/// Maximum absolute ERPM (exclusive) for ALCM slow-riding battery display.
const SLOW_RIDE_MAX_ERPM: u32 = 2000;

/// Fixed-point Q0.16 representation of `1/10` (`round(65536 / 10)`).
const TENTH_Q16: u16 = 6_554;

/// Decoded headlight direction without brightness scaling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HeadlightDir {
    /// Headlights hidden (e.g. parked lift range).
    #[default]
    Off,
    /// Forward headlight direction.
    Forward,
    /// Reverse headlight direction.
    Reverse,
}

/// Decoded headlight direction and non-zero brightness (`1..=100`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadlightDrive {
    /// Headlights and taillights off.
    Off,
    /// Forward direction at `1..=100` percent brightness.
    Forward(NonZeroU8),
    /// Reverse direction at `1..=100` percent brightness.
    Reverse(NonZeroU8),
}

/// Compact 1-byte signed headlight target bounded to `-100..=100`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Headlight(i8);

const _: () = assert!(core::mem::size_of::<Headlight>() == 1);

impl Headlight {
    /// Headlights off (`0%`).
    pub const OFF: Self = Self(0);

    /// Forward headlight target (`0..=100%`).
    #[inline(always)]
    #[must_use]
    pub const fn forward(level: Percent) -> Self {
        Self(level.get().cast_signed())
    }

    /// Reverse headlight target (`0..=100%`).
    #[inline(always)]
    #[must_use]
    pub const fn reverse(level: Percent) -> Self {
        Self(-level.get().cast_signed())
    }

    /// Signed headlight target clamped to `-100..=100`.
    #[inline(always)]
    #[must_use]
    pub const fn from_signed_clamped(value: i8) -> Self {
        if value > 100 {
            Self(100)
        } else if value < -100 {
            Self(-100)
        } else {
            Self(value)
        }
    }

    /// Slewing stays between the endpoints and attenuation can only reduce magnitude.
    #[inline(always)]
    pub(crate) const fn from_fader(value: i8) -> Self {
        debug_assert!(value.unsigned_abs() <= Percent::MAX.get());
        Self(value)
    }

    /// Return the signed percentage (`-100..=100`).
    #[inline(always)]
    #[must_use]
    pub const fn signed_percent(self) -> i8 {
        self.0
    }

    /// Decode into direction and non-zero brightness (`1..=100`).
    #[inline(always)]
    #[must_use]
    pub const fn drive(self) -> HeadlightDrive {
        match NonZeroU8::new(self.0.unsigned_abs()) {
            None => HeadlightDrive::Off,
            Some(pct) if self.0 > 0 => HeadlightDrive::Forward(pct),
            Some(pct) => HeadlightDrive::Reverse(pct),
        }
    }
}

/// Scale one color channel by a Q0.16 factor (`0..=65535`) without linking
/// `__aeabi_uidiv` on Cortex-M0 and clamping nonzero channels to at least `1`.
#[inline(always)]
fn scale_q16_nonzero(intensity: u8, scale_q16: NonZeroU16) -> u8 {
    if intensity == 0 {
        return 0;
    }
    // `(u8 * u16) >> 16 <= (255 * 65_535) >> 16 == 254`, always fits in `u8`.
    ((u32::from(intensity) * u32::from(scale_q16.get())) >> 16).to_le_bytes()[0].max(1)
}

/// Exact `value / 3` for `u8` without triggering `__aeabi_uidiv` on Cortex-M0.
#[inline(always)]
fn div_by_3(value: u8) -> u8 {
    ((u32::from(value) * 171) >> 9).to_le_bytes()[0]
}

/// Semantic status-bar colors encoded as RGB channel masks (`bit 0 = R`,
/// `bit 1 = G`, `bit 2 = B`, `bit 3 = G/3` for Amber) to avoid a Thumb-1
/// jump table in [`paint_gauge`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarColor {
    Red = 0b0001,
    Green = 0b0010,
    Blue = 0b0100,
    Teal = 0b0110,
    Amber = 0b1001,
    White = 0b0111,
}

impl BarColor {
    #[inline(always)]
    const fn mask(self) -> u8 {
        match self {
            Self::Red => 0b0001,
            Self::Green => 0b0010,
            Self::Blue => 0b0100,
            Self::Teal => 0b0110,
            Self::Amber => 0b1001,
            Self::White => 0b0111,
        }
    }

    #[inline(always)]
    fn to_rgb(self, intensity: u8) -> [u8; 3] {
        let m = self.mask();
        let r = if m & 1 != 0 { intensity } else { 0 };
        let g = if m & 2 != 0 {
            intensity
        } else if m & 8 != 0 {
            div_by_3(intensity)
        } else {
            0
        };
        let b = if m & 4 != 0 { intensity } else { 0 };
        [r, g, b]
    }
}

/// Mutually exclusive status-bar rendering target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarPattern {
    /// Leave all pixels dark (normal riding with healthy battery and duty < 70%).
    Off,
    /// Fill `0..count` at full intensity and optionally dim pixel `count` by
    /// `lead_q16 / 65536` when the optional fraction is present.
    Gauge {
        count: u8,
        lead_q16: Option<NonZeroU16>,
        color: BarColor,
    },
}

/// Paint a gauge directly from `color` + `intensity`, avoiding a duplicate
/// `BarColor::to_rgb` jump table on Cortex-M0.
#[inline(never)]
fn paint_gauge(
    pixels: &mut [[u8; 3]; BAR_PIXELS],
    count: u8,
    lead_q16: Option<NonZeroU16>,
    color: BarColor,
    intensity: u8,
) {
    let rgb = color.to_rgb(intensity);
    crate::anim::fill_bar(pixels, count, rgb);
    if let Some((lead_q16, lead)) =
        lead_q16.and_then(|q| pixels.get_mut(usize::from(count)).map(|p| (q, p)))
    {
        for (dst, ch) in lead.iter_mut().zip(rgb) {
            *dst = scale_q16_nonzero(ch, lead_q16);
        }
    }
}

#[inline(always)]
fn paint_footpads(pixels: &mut [[u8; 3]; BAR_PIXELS], pads: FootpadState, rgb: [u8; 3]) {
    let (start, end) = match pads {
        FootpadState::None => (0, 0),
        FootpadState::Left => (0, 5),
        FootpadState::Right => (5, 10),
        FootpadState::Both => (0, 10),
    };
    crate::anim::fill_range(pixels, start, end, rgb);
}

/// Compute Floatwheel's footpad fade scale (`None` once faded out at `|erpm| >= 475`).
///
/// Parked footpads always render at full scale (`255`); riding footpads hold
/// full scale through `250` ERPM and then fade via `1 + (|erpm| - 250) / 25`.
#[inline(always)]
fn footpad_fade_scale(motion: Motion, erpm: i32) -> Option<u8> {
    let Motion::Riding { .. } = motion else {
        return Some(255);
    };
    let abs_erpm = erpm.unsigned_abs();
    if abs_erpm <= FOOTPAD_FADE_START_ERPM {
        return Some(255);
    }
    // Exact `(abs_erpm - 250) / 25` (`0..=8`) without `__aeabi_uidiv` or 32-bit literal on Cortex-M0.
    if abs_erpm >= FOOTPAD_FADE_END_ERPM {
        return None;
    }
    let diff = (abs_erpm - FOOTPAD_FADE_START_ERPM).to_le_bytes()[0];
    let step = ((u16::from(diff) * 41) >> 10).to_le_bytes()[0];
    FOOTPAD_FADE_RECIP.get(usize::from(step)).copied()
}

/// Select the fractional leading-LED battery bar from an already-computed pack
/// percentage (`0..=100`).
///
/// `0%` renders 1 solid red pixel so a depleted pack stays visible both parked
/// and while riding. `1..=20%` is red, `21..=40%` is amber, and `> 40%` is
/// white when parked or off while riding.
#[inline(always)]
fn classify_battery_bar(percent: Percent, parked: bool) -> BarPattern {
    let percent = percent.get();
    if percent > BATTERY_AMBER_MAX_PCT && !parked {
        return BarPattern::Off;
    }
    let color = match percent {
        0 => {
            return BarPattern::Gauge {
                count: 1,
                lead_q16: None,
                color: BarColor::Red,
            };
        }
        1..=BATTERY_RED_MAX_PCT => BarColor::Red,
        BATTERY_AMBER_MIN_PCT..=BATTERY_AMBER_MAX_PCT => BarColor::Amber,
        _ => BarColor::White,
    };
    let (full, rem) = vesc_math::div_rem_const_u8::<10>(percent);
    BarPattern::Gauge {
        count: full,
        lead_q16: NonZeroU16::new(u16::from(rem) * TENTH_Q16),
        color,
    }
}

#[inline(always)]
const fn is_parked(motion: Motion) -> bool {
    match motion {
        Motion::Parked { .. } => true,
        Motion::Riding { .. } => false,
    }
}

#[inline(always)]
const fn is_slow_riding(motion: Motion, erpm: i32) -> bool {
    match motion {
        Motion::Riding { .. } => {
            let abs_erpm = erpm.unsigned_abs();
            abs_erpm > SLOW_RIDE_MIN_ERPM && abs_erpm < SLOW_RIDE_MAX_ERPM
        }
        Motion::Parked { .. } => false,
    }
}

/// History for light direction.
#[derive(Default)]
pub struct Display {
    direction: Option<HeadlightDir>,
}

impl Display {
    /// Return the riding duty percentage when the duty gauge owns the status bar
    /// (`duty_alarm_pct != 0` and riding at `>= 70%`).
    #[inline(always)]
    #[must_use]
    pub const fn high_duty_override(
        motion: Motion,
        duty_alarm: Option<DutyAlertThreshold>,
    ) -> Option<Percent> {
        match (duty_alarm, motion) {
            (
                Some(_threshold),
                Motion::Riding {
                    duty: duty @ DUTY_BAR_MIN..=100,
                    ..
                },
            ) => match Percent::try_new(duty) {
                Some(duty) => Some(duty),
                None => None,
            },
            _ => None,
        }
    }

    /// Compute Floatwheel's footpad fade scale (`None` once faded out at `|erpm| >= 475`).
    #[inline(always)]
    #[must_use]
    pub fn footpad_fade_scale(motion: Motion, erpm: i32) -> Option<u8> {
        footpad_fade_scale(motion, erpm)
    }

    /// Track headlight direction only, without decoding or scaling brightness.
    pub fn headlight_dir(&mut self, t: &Telemetry) -> HeadlightDir {
        let direction = match t.motion {
            Motion::Riding { inverted, .. } => {
                let reverse = if t.erpm.unsigned_abs() > DIRECTION_ERPM_DEADBAND {
                    (t.erpm < 0) ^ inverted
                } else {
                    self.direction == Some(HeadlightDir::Reverse)
                };
                if reverse {
                    HeadlightDir::Reverse
                } else {
                    HeadlightDir::Forward
                }
            }
            Motion::Parked { pitch } if LIFT_HIDE_PITCH_RANGE.contains(&pitch) => HeadlightDir::Off,
            Motion::Parked { .. } => HeadlightDir::Forward,
        };
        self.direction = Some(direction);
        direction
    }

    /// Last observed direction. A parked sample resets the reverse latch even when lifted.
    #[must_use]
    pub const fn direction(&self) -> Option<HeadlightDir> {
        self.direction
    }

    /// Paint the riding high-duty gauge directly onto `pixels`.
    pub fn paint_duty_bar(
        duty: Percent,
        duty_alarm: DutyAlertThreshold,
        bar_intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let color = if duty.get() >= duty_alarm.get() {
            BarColor::Red
        } else {
            BarColor::Green
        };
        paint_gauge(pixels, div_by_10(duty.get()), None, color, bar_intensity);
    }

    /// Paint footpads with a precomputed `fade_scale`, returning `false` when
    /// scaling collapsed the color to `[0; 3]` so the caller can fall through to
    /// the battery bar.
    pub fn paint_footpad_bar<I, V, B>(
        t: &Telemetry<I, V, B>,
        fade_scale: u8,
        bar_intensity: u8,
        pad_color_rgb: Option<[u8; 3]>,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) -> bool {
        let mut rgb = match pad_color_rgb {
            Some(base) => base,
            None => {
                let color = match t.source {
                    Source::Refloat { .. } => BarColor::Teal,
                    Source::Vesc => BarColor::Blue,
                };
                color.to_rgb(bar_intensity)
            }
        };
        for ch in &mut rgb {
            *ch = scale_u8(*ch, fade_scale);
        }
        if rgb != [0; 3] {
            paint_footpads(pixels, t.pads, rgb);
            true
        } else {
            false
        }
    }

    /// Paint the battery gauge (or clear while riding with healthy SoC).
    pub fn paint_battery_bar<I, V, B>(
        percent: Percent,
        t: &Telemetry<I, V, B>,
        bar_intensity: u8,
        slow_ride_battery: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let show_healthy =
            is_parked(t.motion) || (slow_ride_battery && is_slow_riding(t.motion, t.erpm));
        Self::paint_charge(percent, show_healthy, bar_intensity, pixels);
    }

    /// Draw a charge gauge with explicit healthy-pack visibility for ride reminders.
    pub fn paint_charge(
        percent: Percent,
        show_healthy: bool,
        bar_intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        match classify_battery_bar(percent, show_healthy) {
            BarPattern::Off => crate::anim::fill_bar(pixels, 0, [0; 3]),
            BarPattern::Gauge {
                count,
                lead_q16,
                color,
            } => paint_gauge(pixels, count, lead_q16, color, bar_intensity),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decivolts, LcmBrightness, RefloatState};

    fn nz(value: u16) -> NonZeroU16 {
        NonZeroU16::new(value).expect("positive test scale")
    }

    fn status_bar_with_options(
        percent: Percent,
        t: &Telemetry,
        bar_intensity: u8,
        duty_alarm_pct: u8,
        pad_color_rgb: Option<[u8; 3]>,
        slow_ride_battery: bool,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        if let Some(threshold) = DutyAlertThreshold::try_new(duty_alarm_pct)
            && let Some(duty) = Display::high_duty_override(t.motion, Some(threshold))
        {
            Display::paint_duty_bar(duty, threshold, bar_intensity, pixels);
            return;
        }
        if !t.pads.is_clear()
            && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
            && Display::paint_footpad_bar(t, scale, bar_intensity, pad_color_rgb, pixels)
        {
            return;
        }
        Display::paint_battery_bar(percent, t, bar_intensity, slow_ride_battery, pixels);
    }
    fn brightness(raw: [u8; 3]) -> LcmBrightness {
        LcmBrightness::parse(raw).expect("valid brightness")
    }

    fn percent(raw: u8) -> Percent {
        Percent::try_new(raw).expect("valid percentage")
    }

    fn refloat_source(brightness: Option<LcmBrightness>) -> Source {
        Source::Refloat {
            state: RefloatState::FaultStartup,
            handtest: false,
            brightness,
        }
    }

    fn sample(motion: Motion) -> Telemetry {
        Telemetry {
            source: refloat_source(Some(brightness([80, 20, 50]))),
            motion,
            pads: FootpadState::None,
            fault: None,
            erpm: 0,
            input_current: crate::CentiampCurrent::ZERO,
            decivolts: Decivolts::try_new(600).expect("valid voltage"),
        }
    }

    #[test]
    fn fractional_tenth_matches_division_and_keeps_1pct_visible() {
        for intensity in 1..=u8::MAX {
            for rem in 1..=9u8 {
                let expected = (u32::from(intensity) * u32::from(rem) / 10) as u8;
                assert_eq!(
                    scale_q16_nonzero(intensity, nz(u16::from(rem) * TENTH_Q16)),
                    expected.max(1),
                    "intensity={intensity}, rem={rem}"
                );
            }
        }
        assert_eq!(scale_q16_nonzero(0, nz(5 * TENTH_Q16)), 0);
    }

    #[test]
    fn fixed_point_helpers_match_exact_integer_division() {
        for v in 0..=u8::MAX {
            assert_eq!(div_by_10(v), v / 10);
            assert_eq!(div_by_3(v), v / 3);
            let pct = v.min(100);
            let bar = crate::anim::scale_pct_to_u8(Percent::try_new(pct).expect("bounded percent"));
            assert_eq!(bar, ((u16::from(pct) * 255) / 100) as u8);
            assert_eq!(scale_u8(v, 0), 0);
            assert_eq!(scale_u8(v, 255), v);
        }
        for delta in 0..250u32 {
            assert_eq!(((delta * 5_243) >> 17), delta / 25);
        }
    }

    #[test]
    fn fractional_battery_bar_and_three_color_ramp() {
        let bar_intensity = 255u8;

        for pct in [0u8, 1, 15, 20, 25, 40, 45, 99, 100] {
            let parked = sample(Motion::Parked { pitch: 0 });
            let mut parked_pixels = [[0u8; 3]; BAR_PIXELS];
            status_bar_with_options(
                percent(pct),
                &parked,
                bar_intensity,
                90,
                None,
                false,
                &mut parked_pixels,
            );

            let expected_color = if pct <= 20 {
                BarColor::Red
            } else if pct <= 40 {
                BarColor::Amber
            } else {
                BarColor::White
            };
            let mut expected = [[0u8; 3]; BAR_PIXELS];
            if pct == 0 {
                expected[0] = BarColor::Red.to_rgb(bar_intensity);
            } else {
                let full = usize::from(pct / 10);
                let rem = pct % 10;
                for slot in &mut expected[..full] {
                    *slot = expected_color.to_rgb(bar_intensity);
                }
                if rem > 0 {
                    expected[full] = expected_color.to_rgb(scale_q16_nonzero(
                        bar_intensity,
                        nz(u16::from(rem) * TENTH_Q16),
                    ));
                }
            }
            assert_eq!(
                parked_pixels, expected,
                "parked battery bar mismatch at {pct}%"
            );

            // Riding with duty < 70% keeps low/critical bars visible and hides > 40%.
            let riding = sample(Motion::Riding {
                duty: 30,
                inverted: false,
            });
            let mut riding_pixels = [[0u8; 3]; BAR_PIXELS];
            status_bar_with_options(
                percent(pct),
                &riding,
                bar_intensity,
                90,
                None,
                false,
                &mut riding_pixels,
            );
            if pct > 40 {
                assert_eq!(
                    riding_pixels, [[0u8; 3]; BAR_PIXELS],
                    "riding healthy battery should be off at {pct}%"
                );
            } else {
                assert_eq!(
                    riding_pixels, expected,
                    "riding low battery mismatch at {pct}%"
                );
            }
        }
    }

    #[test]
    fn footpads_use_teal_for_refloat_and_blue_for_vesc_for_each_zone() {
        let refloat_intensity = crate::anim::scale_pct_to_u8(Percent::MAX);
        let vesc_intensity =
            crate::anim::scale_pct_to_u8(Percent::try_new(20).expect("literal percent"));

        for (source, bar_intensity, rgb) in [
            (
                refloat_source(Some(brightness([80, 20, 100]))),
                refloat_intensity,
                [0, refloat_intensity, refloat_intensity],
            ),
            (Source::Vesc, vesc_intensity, [0, 0, vesc_intensity]),
        ] {
            for (pads, left, right) in [
                (FootpadState::Left, true, false),
                (FootpadState::Right, false, true),
                (FootpadState::Both, true, true),
            ] {
                let mut t = sample(Motion::Parked { pitch: 0 });
                t.source = source;
                t.pads = pads;
                t.erpm = 1000; // Parked footpads stay full intensity regardless of ERPM.
                let mut pixels = [[0u8; 3]; BAR_PIXELS];
                status_bar_with_options(
                    percent(80),
                    &t,
                    bar_intensity,
                    90,
                    None,
                    false,
                    &mut pixels,
                );
                assert_eq!(
                    pixels[..5],
                    [if left { rgb } else { [0; 3] }; 5],
                    "left pad mismatch for {source:?} pads={pads:?}"
                );
                assert_eq!(
                    pixels[5..],
                    [if right { rgb } else { [0; 3] }; 5],
                    "right pad mismatch for {source:?} pads={pads:?}"
                );
            }
        }
    }

    #[test]
    fn riding_footpads_fade_with_erpm_and_fall_through_to_battery_bar() {
        let intensity = 255u8;

        let cases = [
            (0, Some(255u8)),
            (250, Some(255)),
            (-250, Some(255)),
            (275, Some(128)),
            (-275, Some(128)),
            (300, Some(85)),
            (400, Some(36)),
            (500, None),
            (1000, None),
            (i32::MIN, None),
        ];

        for (erpm, expected_scale) in cases {
            let mut t = sample(Motion::Riding {
                duty: 20,
                inverted: false,
            });
            t.pads = FootpadState::Both;
            t.erpm = erpm;
            let mut pixels = [[0u8; 3]; BAR_PIXELS];
            status_bar_with_options(percent(15), &t, intensity, 90, None, false, &mut pixels);

            match expected_scale {
                Some(scale) => {
                    let level = scale_u8(intensity, scale);
                    assert_eq!(
                        pixels,
                        [[0, level, level]; BAR_PIXELS],
                        "footpad fade mismatch at erpm={erpm}"
                    );
                }
                None => {
                    let expected_lead = scale_q16_nonzero(intensity, nz(5 * TENTH_Q16));
                    assert_eq!(pixels[0], [intensity, 0, 0], "erpm={erpm}");
                    assert_eq!(pixels[1], [expected_lead, 0, 0], "erpm={erpm}");
                    assert_eq!(pixels[2..], [[0; 3]; 8], "erpm={erpm}");
                }
            }
        }

        // Low brightness scaling to zero before 500 ERPM falls through to battery bar too.
        let mut dim = sample(Motion::Riding {
            duty: 20,
            inverted: false,
        });
        dim.pads = FootpadState::Both;
        dim.erpm = 450; // step=8, scale=28
        let mut dim_pixels = [[0u8; 3]; BAR_PIXELS];
        status_bar_with_options(percent(15), &dim, 5, 90, None, false, &mut dim_pixels);
        assert_eq!(dim_pixels[0], [5, 0, 0]);
        assert_eq!(dim_pixels[1], [2, 0, 0]);
    }

    #[test]
    fn darkride_and_erpm_deadband_preserve_headlight_direction() {
        let mut display = Display::default();
        let mut t = sample(Motion::Riding {
            duty: 30,
            inverted: false,
        });
        t.erpm = -500;
        assert_eq!(display.headlight_dir(&t), HeadlightDir::Reverse);

        // Inside deadband (|erpm| <= 100), latched reverse direction holds.
        t.erpm = 100;
        assert_eq!(display.headlight_dir(&t), HeadlightDir::Reverse);

        // Darkride inverts negative ERPM back to forward polarity.
        t.motion = Motion::Riding {
            duty: 30,
            inverted: true,
        };
        t.erpm = -500;
        assert_eq!(display.headlight_dir(&t), HeadlightDir::Forward);
    }

    #[test]
    fn parked_lift_hides_headlight_and_resets_reverse_history() {
        let mut display = Display::default();
        let mut t = sample(Motion::Riding {
            duty: 30,
            inverted: false,
        });
        t.erpm = -500;
        assert_eq!(display.headlight_dir(&t), HeadlightDir::Reverse);

        t.motion = Motion::Parked { pitch: 90 };
        assert_eq!(display.headlight_dir(&t), HeadlightDir::Off);

        t.motion = Motion::Riding {
            duty: 30,
            inverted: false,
        };
        t.erpm = 100;
        assert_eq!(display.headlight_dir(&t), HeadlightDir::Forward);
    }

    #[test]
    fn headlight_decodes_direction_and_nonzero_brightness() {
        assert_eq!(Headlight::OFF.drive(), HeadlightDrive::Off);
        assert_eq!(
            Headlight::forward(percent(80)).drive(),
            HeadlightDrive::Forward(NonZeroU8::new(80).expect("non-zero brightness"))
        );
        assert_eq!(
            Headlight::reverse(percent(1)).drive(),
            HeadlightDrive::Reverse(NonZeroU8::MIN)
        );
    }

    #[test]
    fn status_bar_with_options_uses_explicit_intensity_and_suppresses_duty() {
        let mut t = sample(Motion::Riding {
            duty: 80,
            inverted: false,
        });
        let mut pixels = [[9u8; 3]; BAR_PIXELS];
        status_bar_with_options(percent(30), &t, 120, 90, None, false, &mut pixels);
        assert_eq!(pixels[..8], [[0, 120, 0]; 8]);
        assert_eq!(pixels[8..], [[0; 3]; 2]);

        // Threshold 80 turns the 80% duty bar red immediately.
        status_bar_with_options(percent(30), &t, 120, 80, None, false, &mut pixels);
        assert_eq!(pixels[..8], [[120, 0, 0]; 8]);
        assert_eq!(pixels[8..], [[0; 3]; 2]);

        // Disabling duty alerts (0) hides the riding duty gauge and falls through to battery bar.
        status_bar_with_options(percent(30), &t, 120, 0, None, false, &mut pixels);
        assert_eq!(pixels[..3], [[120, div_by_3(120), 0]; 3]);
        assert_eq!(pixels[3..], [[0; 3]; 7]);

        // Explicit bar_intensity overrides telemetry brightness even for battery bars.
        t.motion = Motion::Parked { pitch: 0 };
        status_bar_with_options(percent(50), &t, 200, 90, None, false, &mut pixels);
        assert_eq!(pixels[..5], [[200, 200, 200]; 5]);
        assert_eq!(pixels[5..], [[0; 3]; 5]);
    }

    #[test]
    fn status_bar_with_options_paints_personal_color_footpads_with_erpm_fade() {
        let pad_rgb = [180, 60, 220];
        let mut t = sample(Motion::Parked { pitch: 0 });
        t.pads = FootpadState::Left;
        let mut pixels = [[0u8; 3]; BAR_PIXELS];

        status_bar_with_options(percent(80), &t, 50, 90, Some(pad_rgb), false, &mut pixels);
        assert_eq!(pixels[..5], [pad_rgb; 5]);
        assert_eq!(pixels[5..], [[0; 3]; 5]);

        // Riding at 275 ERPM fades personal color by scale_u8(..., 128).
        t.motion = Motion::Riding {
            duty: 20,
            inverted: false,
        };
        t.erpm = 275;
        t.pads = FootpadState::Both;
        let faded = pad_rgb.map(|c| scale_u8(c, 128));
        status_bar_with_options(percent(80), &t, 50, 90, Some(pad_rgb), false, &mut pixels);
        assert_eq!(pixels, [faded; BAR_PIXELS]);

        // None falls back to teal for Refloat / blue for VESC.
        t.motion = Motion::Parked { pitch: 0 };
        t.erpm = 0;
        t.pads = FootpadState::Right;
        status_bar_with_options(percent(80), &t, 90, 90, None, false, &mut pixels);
        assert_eq!(pixels[..5], [[0; 3]; 5]);
        assert_eq!(pixels[5..], [[0, 90, 90]; 5]);
        t.source = Source::Vesc;
        status_bar_with_options(percent(80), &t, 90, 90, None, false, &mut pixels);
        assert_eq!(pixels[..5], [[0; 3]; 5]);
        assert_eq!(pixels[5..], [[0, 0, 90]; 5]);
    }

    #[test]
    fn status_bar_with_options_slow_ride_battery_window() {
        let mut t = sample(Motion::Riding {
            duty: 20,
            inverted: false,
        });
        let mut pixels = [[0u8; 3]; BAR_PIXELS];

        // Healthy >40% battery stays hidden when slow_ride_battery is false.
        t.erpm = 500;
        status_bar_with_options(percent(80), &t, 100, 90, None, false, &mut pixels);
        assert_eq!(pixels, [[0; 3]; BAR_PIXELS]);

        // Inside 20 < |erpm| < 2000, healthy battery bar is shown.
        t.erpm = 500;
        status_bar_with_options(percent(80), &t, 100, 90, None, true, &mut pixels);
        assert_eq!(pixels[..8], [[100, 100, 100]; 8]);
        assert_eq!(pixels[8..], [[0; 3]; 2]);

        // Outside the window (<= 20 or >= 2000), healthy battery bar stays hidden.
        for erpm in [0, 20, -20, 2000, -2000, 3500] {
            t.erpm = erpm;
            status_bar_with_options(percent(80), &t, 100, 90, None, true, &mut pixels);
            assert_eq!(pixels, [[0; 3]; BAR_PIXELS], "erpm={erpm}");
        }
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
