//! Lighting state, headlight ramping, scene selection, and one-shot startup policy.

use core::num::NonZeroU8;

use lcm_core::{
    Board, Display, FootpadState, Headlight, LcmBrightness, Motion, Percent, RefloatState, Source,
    Telemetry,
    anim::{Animator, BAR_PIXELS, Effect, solid_bar},
    battery::{BatteryAlert, BatteryEstimator, CustomCurve},
    fader::{BrightnessTracker, HeadlightFader},
    prefs::{AnimSlot, Preferences},
};

use super::Platform;
use super::trackers::is_disabled_refloat;
use crate::{menu::MenuStatus, power::IdleMode};

const HEADLIGHT_RAMP_STEP: NonZeroU8 = NonZeroU8::new(8).unwrap();
const PRESET_PREVIEW_TICKS: u8 = 12;
const PRESET_PREVIEW_SCALE: u8 = 21;
const LOCK_BREATHE_INTENSITY: u8 = 96;
const HIGH_DUTY_DISPLAY_PCT: u8 = 75;

/// Per-tick inputs needed to update headlights and status-bar pixels.
pub(super) struct LightingInput<'a> {
    pub(super) telemetry: Option<Telemetry>,
    pub(super) prefs: &'a Preferences,
    pub(super) mode: IdleMode,
    pub(super) menu_status: MenuStatus,
    pub(super) safe: bool,
    pub(super) imu_lifted: bool,
    pub(super) imu_rolled_on_side: bool,
    pub(super) tick: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseScene {
    Charging { percent: Percent },
    CriticalBattery { percent: Percent },
    PresetPreview { intensity: u8 },
    Lock,
    StatusBar,
    Off,
    Effect { effect: Effect, intensity: u8 },
}

impl BaseScene {
    fn advance(self, animator: &mut Animator) {
        match self {
            Self::Lock => animator.advance(Effect::Breathe),
            Self::Effect { effect, .. } => animator.advance(effect),
            Self::Charging { .. }
            | Self::CriticalBattery { .. }
            | Self::PresetPreview { .. }
            | Self::StatusBar
            | Self::Off => {}
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayScene {
    ShutdownFlash,
    Menu { category: u8, value: Percent },
    Handtest { pads: FootpadState },
    Fault { code: NonZeroU8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObservedSample {
    display_headlight: Headlight,
    battery_percent: Percent,
    battery_alert: BatteryAlert,
}

/// Owns display history, pixel animator, headlight fader, brightness arbitration,
/// battery estimation, optional custom curve, preset preview timer, and one-shot
/// startup animation state.
pub(super) struct Lighting {
    display: Display,
    animator: Animator,
    fader: HeadlightFader,
    brightness: BrightnessTracker,
    battery: BatteryEstimator,
    curve: Option<CustomCurve>,
    observed: Option<ObservedSample>,
    preview: u8,
    boot_pending: bool,
}

impl Lighting {
    pub(super) fn new(curve: Option<CustomCurve>) -> Self {
        Self {
            display: Display::default(),
            animator: Animator::new(),
            fader: HeadlightFader::new(Headlight::OFF, HEADLIGHT_RAMP_STEP),
            brightness: BrightnessTracker::new(),
            battery: BatteryEstimator::default(),
            curve,
            observed: None,
            preview: 0,
            boot_pending: true,
        }
    }

    pub(super) fn set_local_brightness(&mut self, brightness: LcmBrightness) {
        self.brightness.set_local(brightness);
    }

    pub(super) fn preview_preset(&mut self, percent: Percent) {
        self.brightness
            .set_local(LcmBrightness::new(percent, percent, percent));
        self.preview = PRESET_PREVIEW_TICKS;
    }

    /// Update remote brightness arbitration, light direction history, and the
    /// battery estimator once for a newly received telemetry sample.
    pub(super) fn observe_sample(&mut self, board: Board, t: Telemetry) {
        self.brightness.observe_remote(t.brightness());
        let display_headlight = self.display.headlight(&t);
        let estimate =
            self.battery
                .update(board, t.decivolts, t.input_current, self.curve.as_ref());
        self.observed = Some(ObservedSample {
            display_headlight,
            battery_percent: estimate.percent,
            battery_alert: estimate.alert,
        });
    }

    pub(super) fn render<P: Platform>(&mut self, platform: &mut P, input: LightingInput<'_>) {
        let (Some(t), Some(observed)) = (input.telemetry, self.observed) else {
            self.fader = HeadlightFader::new(Headlight::OFF, HEADLIGHT_RAMP_STEP);
            self.observed = None;
            platform.set_headlights(Headlight::OFF);
            platform.show_pixels(&[[0; 3]; BAR_PIXELS]);
            return;
        };

        let effective = self.brightness.brightness();
        let headlight = target_headlight(
            observed.display_headlight,
            effective,
            input.prefs,
            input.safe,
            input.imu_lifted,
        );
        self.fader.set_target(headlight);
        let dozing = input.mode == IdleMode::Dozing || (input.safe && input.imu_rolled_on_side);
        platform.set_headlights(self.fader.tick(dozing));

        let base = self.select_base_scene(t, &input, observed, effective);
        let pixels = &mut [[0; 3]; BAR_PIXELS];
        match select_overlay_scene(t, input.mode, input.menu_status, input.tick) {
            Some(scene) => {
                base.advance(&mut self.animator);
                self.render_overlay(scene, input.prefs.personal_color_hue, input.tick, pixels);
            }
            None => self.render_base(base, &input, t, observed.battery_percent, pixels),
        }
        platform.show_pixels(pixels);
    }

    #[inline(always)]
    fn select_base_scene(
        &mut self,
        t: Telemetry,
        input: &LightingInput<'_>,
        observed: ObservedSample,
        effective: Option<LcmBrightness>,
    ) -> BaseScene {
        let allow_boot = core::mem::take(&mut self.boot_pending);
        let LightingInput {
            prefs, mode, safe, ..
        } = *input;
        let refloat_charging = match t.source {
            Source::Refloat {
                state: RefloatState::Charging,
                ..
            } => true,
            Source::Refloat { .. } | Source::Vesc => false,
        };
        if refloat_charging {
            return BaseScene::Charging {
                percent: observed.battery_percent,
            };
        }
        if observed.battery_alert == BatteryAlert::Critical {
            return BaseScene::CriticalBattery {
                percent: observed.battery_percent,
            };
        }
        if self.preview != 0 {
            let intensity = self.preview.saturating_mul(PRESET_PREVIEW_SCALE);
            self.preview -= 1;
            return BaseScene::PresetPreview { intensity };
        }
        if is_disabled_refloat(t) {
            return BaseScene::Lock;
        }
        let high_duty = match t.motion {
            Motion::Riding { duty, .. } => duty >= HIGH_DUTY_DISPLAY_PCT,
            Motion::Parked { .. } => false,
        };
        if t.pads != FootpadState::None || high_duty {
            return BaseScene::StatusBar;
        }
        if !prefs.enable_status_leds {
            return BaseScene::Off;
        }
        let slot = match mode {
            IdleMode::Dozing => AnimSlot::Doze,
            IdleMode::ShuttingDown | IdleMode::Off => AnimSlot::Shutdown,
            IdleMode::Active | IdleMode::Parked if safe && allow_boot => AnimSlot::Boot,
            IdleMode::Active | IdleMode::Parked if safe => AnimSlot::Idle,
            IdleMode::Active | IdleMode::Parked => AnimSlot::Ride,
        };
        match prefs.animation(slot) {
            Effect::Battery => BaseScene::StatusBar,
            effect => {
                let status_brightness =
                    effective.map_or(prefs.status_brightness, LcmBrightness::status);
                BaseScene::Effect {
                    effect,
                    intensity: vesc_math::scale_ratio_floor::<255, 100, 100>(u32::from(
                        status_brightness.get(),
                    ))
                    .to_le_bytes()[0],
                }
            }
        }
    }

    #[inline(always)]
    fn render_base(
        &mut self,
        scene: BaseScene,
        input: &LightingInput<'_>,
        t: Telemetry,
        battery_percent: Percent,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        let LightingInput { prefs, tick, .. } = *input;
        match scene {
            BaseScene::Charging { percent } => {
                self.animator.render_charging(percent, tick, 255, pixels);
            }
            BaseScene::CriticalBattery { percent } => {
                self.animator.render_critical_battery_pulse(
                    tick,
                    vesc_math::scale_ratio_floor::<255, 100, 100>(u32::from(percent.get()))
                        .to_le_bytes()[0],
                    pixels,
                );
            }
            BaseScene::PresetPreview { intensity } => {
                self.animator
                    .render_preset_preview(prefs.headlight_preset, intensity, pixels);
            }
            BaseScene::Lock => {
                self.animator
                    .render_lock_breathe(LOCK_BREATHE_INTENSITY, pixels);
            }
            BaseScene::StatusBar => Display::status_bar_for_percent(battery_percent, &t, pixels),
            BaseScene::Off => solid_bar(pixels, [0; 3]),
            BaseScene::Effect { effect, intensity } => {
                self.animator
                    .render_effect(effect, prefs.personal_color_hue, intensity, pixels);
            }
        }
    }

    #[inline(always)]
    fn render_overlay(
        &mut self,
        scene: OverlayScene,
        hue: u8,
        tick: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        match scene {
            OverlayScene::ShutdownFlash => solid_bar(pixels, [255, 0, 0]),
            OverlayScene::Menu { category, value } => {
                self.animator
                    .render_menu_bar(category, value, hue, 255, pixels);
            }
            OverlayScene::Handtest { pads } => {
                self.animator.render_handtest(pads, 255, pixels);
            }
            OverlayScene::Fault { code } => {
                self.animator.render_fault_bar(code, tick, 255, pixels);
            }
        }
    }

    #[cfg(test)]
    pub(super) const fn brightness(&self) -> Option<LcmBrightness> {
        self.brightness.brightness()
    }

    #[cfg(test)]
    pub(super) const fn baseline(&self) -> Option<LcmBrightness> {
        self.brightness.baseline()
    }

    #[cfg(test)]
    pub(super) const fn fader_target(&self) -> Headlight {
        self.fader.target()
    }

    #[cfg(test)]
    pub(super) const fn preview(&self) -> u8 {
        self.preview
    }

    #[cfg(test)]
    pub(super) fn set_preview(&mut self, ticks: u8) {
        self.preview = ticks;
    }
}

#[inline(always)]
fn target_headlight(
    display_headlight: Headlight,
    effective: Option<LcmBrightness>,
    prefs: &Preferences,
    safe: bool,
    imu_lifted: bool,
) -> Headlight {
    let direction = display_headlight.signed_percent();
    let percent = effective.map_or(prefs.headlight_brightness, |b| {
        if safe { b.idle() } else { b.riding() }
    });
    if !prefs.enable_headlights || (safe && imu_lifted) || direction == 0 {
        Headlight::OFF
    } else if direction < 0 {
        Headlight::reverse(percent)
    } else {
        Headlight::forward(percent)
    }
}

#[inline(always)]
fn select_overlay_scene(
    t: Telemetry,
    mode: IdleMode,
    menu_status: MenuStatus,
    tick: u8,
) -> Option<OverlayScene> {
    if mode == IdleMode::ShuttingDown && tick & 4 == 0 {
        return Some(OverlayScene::ShutdownFlash);
    }
    if let MenuStatus::Open { category, value } = menu_status {
        return Some(OverlayScene::Menu {
            category: category.index(),
            value,
        });
    }
    if t.pads != FootpadState::None
        && let Source::Refloat { handtest: true, .. } = t.source
    {
        return Some(OverlayScene::Handtest { pads: t.pads });
    }
    t.fault.map(|code| OverlayScene::Fault { code })
}

#[cfg(test)]
pub(super) const fn scale_percent(percent: u8) -> u8 {
    let clamped = if percent > 100 { 100 } else { percent };
    vesc_math::scale_ratio_floor::<255, 100, 100>(u32::from_le_bytes([clamped, 0, 0, 0]))
        .to_le_bytes()[0]
}
