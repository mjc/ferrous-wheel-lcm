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

    /// Wrap the bounded output of `slew_toward_i8` for internal fader updates.
    #[inline(always)]
    pub(crate) const fn from_bounded_slew(value: i8) -> Self {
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

/// Brightness of the partial pixel after the last whole one.
#[derive(Clone, Copy)]
struct PartialPixel(NonZeroU16);

impl PartialPixel {
    fn split(percent: Percent) -> (u8, Option<Self>) {
        // One tenth in Q0.16. For 1..=9 tenths every u8 channel rounds down
        // exactly as it would with integer division by ten.
        const TENTH: u16 = 6_554;
        let (whole, tenths) = vesc_math::div_rem_const_u8::<10>(percent.get());
        let fraction = NonZeroU16::new(u16::from(tenths) * TENTH).map(Self);
        (whole, fraction)
    }

    fn scale(self, intensity: u8) -> u8 {
        let scaled = (u32::from(intensity) * u32::from(self.0.get())) >> 16;
        // Keep lit channels visible, even at 1% charge.
        u8::try_from(scaled)
            .unwrap_or(u8::MAX)
            .max(intensity.min(1))
    }
}

/// Exact `value / 3` for `u8` without triggering `__aeabi_uidiv` on Cortex-M0.
#[inline(always)]
fn div_by_3(value: u8) -> u8 {
    vesc_math::div_const_u8::<3>(value)
}

type Rgb = [u8; 3];
type Pixels = [Rgb; BAR_PIXELS];
const BLACK: Rgb = [0; 3];

/// Which battery levels may take over the status bar.
#[derive(Clone, Copy)]
pub enum BatteryVisibility {
    /// Include healthy packs when parked, riding slowly or showing a reminder.
    Always,
    /// Show only the red and amber ranges.
    LowOnly,
}

impl BatteryVisibility {
    fn for_motion(motion: Motion, erpm: i32, slow_ride_battery: bool) -> Self {
        match motion {
            Motion::Parked { .. } => Self::Always,
            Motion::Riding { .. }
                if slow_ride_battery
                    && erpm.unsigned_abs() > SLOW_RIDE_MIN_ERPM
                    && erpm.unsigned_abs() < SLOW_RIDE_MAX_ERPM =>
            {
                Self::Always
            }
            Motion::Riding { .. } => Self::LowOnly,
        }
    }
}

struct Gauge {
    full: u8,
    fraction: Option<PartialPixel>,
    color: Rgb,
}

impl Gauge {
    fn whole(full: u8, color: Rgb) -> Self {
        Self {
            full,
            fraction: None,
            color,
        }
    }

    fn fractional(percent: Percent, color: Rgb) -> Self {
        let (full, fraction) = PartialPixel::split(percent);
        Self {
            full,
            fraction,
            color,
        }
    }

    fn duty(duty: Percent, alarm: DutyAlertThreshold, intensity: u8) -> Self {
        let color = if duty.get() >= alarm.get() {
            [intensity, 0, 0]
        } else {
            [0, intensity, 0]
        };
        Self::whole(div_by_10(duty.get()), color)
    }

    fn battery(percent: Percent, visibility: BatteryVisibility, intensity: u8) -> Option<Self> {
        let red = [intensity, 0, 0];
        let amber = [intensity, div_by_3(intensity), 0];
        match (percent.get(), visibility) {
            // A depleted pack must still light one red pixel.
            (0, _) => Some(Self::whole(1, red)),
            (..=BATTERY_RED_MAX_PCT, _) => Some(Self::fractional(percent, red)),
            (..=BATTERY_AMBER_MAX_PCT, _) => Some(Self::fractional(percent, amber)),
            (_, BatteryVisibility::Always) => Some(Self::fractional(percent, [intensity; 3])),
            (_, BatteryVisibility::LowOnly) => None,
        }
    }

    #[inline(always)]
    fn paint(self, pixels: &mut Pixels) {
        crate::anim::fill_bar(pixels, self.full, self.color);
        let lead = pixels.get_mut(usize::from(self.full));
        if let Some((pixel, partial)) = lead.zip(self.fraction) {
            for (channel, value) in pixel.iter_mut().zip(self.color) {
                *channel = partial.scale(value);
            }
        }
    }
}

/// A visible footpad indicator, ready to paint over the battery gauge.
pub struct FootpadBar {
    pads: FootpadState,
    color: Rgb,
}

impl FootpadBar {
    fn default_color<B>(source: &Source<B>, intensity: u8) -> Rgb {
        match source {
            Source::Refloat { .. } => [0, intensity, intensity],
            Source::Vesc => [0, 0, intensity],
        }
    }

    /// Paint the active halves of the bar and clear the remaining pixels.
    pub fn paint(self, pixels: &mut Pixels) {
        let (start, end) = match self.pads {
            FootpadState::None => (0, 0),
            FootpadState::Left => (0, 5),
            FootpadState::Right => (5, 10),
            FootpadState::Both => (0, 10),
        };
        crate::anim::fill_range(pixels, start, end, self.color);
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
                Some(_),
                Motion::Riding {
                    duty: duty @ DUTY_BAR_MIN..=100,
                    ..
                },
            ) => Percent::try_new(duty),
            _ => None,
        }
    }

    /// Compute Floatwheel's footpad fade scale (`None` once faded out at `|erpm| >= 475`).
    ///
    /// Parked footpads always render at full scale (`255`); riding footpads hold
    /// full scale through `250` ERPM and then fade via `1 + (|erpm| - 250) / 25`.
    #[inline(always)]
    #[must_use]
    pub fn footpad_fade_scale(motion: Motion, erpm: i32) -> Option<u8> {
        match (motion, erpm.unsigned_abs()) {
            (Motion::Parked { .. }, _) | (_, ..=FOOTPAD_FADE_START_ERPM) => Some(u8::MAX),
            (_, FOOTPAD_FADE_END_ERPM..) => None,
            (_, speed) => {
                let delta = u8::try_from(speed - FOOTPAD_FADE_START_ERPM).ok()?;
                let step = vesc_math::div_const_u8::<25>(delta);
                FOOTPAD_FADE_RECIP.get(usize::from(step)).copied()
            }
        }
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
        pixels: &mut Pixels,
    ) {
        Gauge::duty(duty, duty_alarm, bar_intensity).paint(pixels);
    }

    /// Select the footpad indicator. A fully faded color leaves the battery visible.
    #[must_use]
    pub fn footpad_bar<I, V, B>(
        t: &Telemetry<I, V, B>,
        fade: u8,
        intensity: u8,
        custom: Option<Rgb>,
    ) -> Option<FootpadBar> {
        let base = custom.unwrap_or_else(|| FootpadBar::default_color(&t.source, intensity));
        let color = base.map(|ch| scale_u8(ch, fade));
        (color != BLACK && !t.pads.is_clear()).then_some(FootpadBar {
            pads: t.pads,
            color,
        })
    }

    /// Paint the battery gauge (or clear while riding with healthy SoC).
    pub fn paint_battery_bar<I, V, B>(
        percent: Percent,
        t: &Telemetry<I, V, B>,
        bar_intensity: u8,
        slow_ride_battery: bool,
        pixels: &mut Pixels,
    ) {
        let visibility = BatteryVisibility::for_motion(t.motion, t.erpm, slow_ride_battery);
        Self::paint_charge(percent, visibility, bar_intensity, pixels);
    }

    /// Draw a charge gauge with explicit healthy-pack visibility for ride reminders.
    pub fn paint_charge(
        percent: Percent,
        visibility: BatteryVisibility,
        bar_intensity: u8,
        pixels: &mut Pixels,
    ) {
        match Gauge::battery(percent, visibility, bar_intensity) {
            Some(gauge) => gauge.paint(pixels),
            None => crate::anim::fill_bar(pixels, 0, BLACK),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Decivolts, LcmBrightness, RefloatState};

    fn status_bar_with_options(
        percent: Percent,
        t: &Telemetry,
        bar_intensity: u8,
        duty_alarm_pct: u8,
        pad_color_rgb: Option<[u8; 3]>,
        slow_ride_battery: bool,
        pixels: &mut Pixels,
    ) {
        if let Some(threshold) = DutyAlertThreshold::try_new(duty_alarm_pct)
            && let Some(duty) = Display::high_duty_override(t.motion, Some(threshold))
        {
            Display::paint_duty_bar(duty, threshold, bar_intensity, pixels);
            return;
        }
        if !t.pads.is_clear()
            && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
            && let Some(footpads) = Display::footpad_bar(t, scale, bar_intensity, pad_color_rgb)
        {
            footpads.paint(pixels);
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
                let (_, fraction) = PartialPixel::split(percent(rem));
                let partial = fraction.expect("partial pixel");
                let expected = (u32::from(intensity) * u32::from(rem) / 10) as u8;
                assert_eq!(
                    partial.scale(intensity),
                    expected.max(1),
                    "intensity={intensity}, rem={rem}"
                );
            }
        }
        let (_, half) = PartialPixel::split(percent(5));
        assert_eq!(half.expect("partial pixel").scale(0), 0);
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

            let expected_color = match pct {
                0..=20 => [255, 0, 0],
                21..=40 => [255, 85, 0],
                _ => [255; 3],
            };
            let mut expected = [[0u8; 3]; BAR_PIXELS];
            if pct == 0 {
                expected[0] = expected_color;
            } else {
                let full = usize::from(pct / 10);
                let rem = pct % 10;
                expected[..full].fill(expected_color);
                if rem > 0 {
                    expected[full] =
                        expected_color.map(|ch| (u16::from(ch) * u16::from(rem) / 10) as u8);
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
                    let expected_lead = (intensity / 2).max(1);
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
