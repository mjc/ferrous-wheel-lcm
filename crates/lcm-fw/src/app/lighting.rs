//! Lighting state, 4-factor headlight ramping, scene selection, live menu previews,
//! fade-to-black transitions, and startup/charging/flywheel/handtest policies.

use core::num::NonZeroU8;

#[cfg(test)]
use lcm_core::LcmBrightness;
use lcm_core::{
    Board, Display, FootpadState, Headlight, HeadlightDir, Motion, Percent, Source, Telemetry,
    anim::{
        Animator, BAR_PIXELS, Effect, fade_pixels, hsv_to_rgb, rem_by_10, render_color_split,
        render_toggle_flash, solid_bar,
    },
    battery::{BatteryAlert, BatteryEstimator},
    fader::{BrightnessTracker, HeadlightFader, HeadlightMode},
    prefs::{AnimSlot, Preferences},
};

use super::Platform;
use super::trackers::{ChargeState, is_disabled_refloat};
use crate::{
    menu::{MenuCategory, MenuPreview, MenuStatus},
    power::IdleMode,
};

/// Headlight slew step per 20 ms tick (`2% / 20 ms` ≈ `100 %/s`).
const HEADLIGHT_RAMP_STEP: u8 = 2;
/// Preset bar preview duration (`900 ms`).
const PRESET_PREVIEW_MS: u16 = 900;
/// Idle flashlight peek duration after preset change (`3,100 ms`, Surfdado parity).
const FLASHLIGHT_PEEK_MS: u16 = 3_100;
/// Boot animation duration (`4,000 ms`, Surfdado/ALCM parity).
const BOOT_ANIM_MS: u16 = 4_000;
/// ALCM green/red toggle flash duration (`500 ms`).
const TOGGLE_FLASH_MS: u16 = 500;
/// Surfdado `< 10%` idle red flash interval (`10,000 ms`) & pulse width (`50 ms`).
const LOW_BATT_FLASH_INTERVAL_MS: u16 = 10_000;
const LOW_BATT_FLASH_WIDTH_MS: u16 = 50;
/// ALCM 750 ms fade-to-black decrement per 25 ms frame (`255 / 30 ≈ 9`).
const FADE_TO_BLACK_STEP: u8 = 9;
const LOCK_BREATHE_INTENSITY: u8 = 96;
/// Matches `lcm_core::display::DUTY_BAR_MIN` (70%).
const HIGH_DUTY_DISPLAY_PCT: u8 = 70;
/// Minimum red intensity for `CriticalBattery` pulse so 0% never goes black.
const CRITICAL_MIN_INTENSITY: u8 = 64;

/// Per-frame inputs needed to update headlights and status-bar pixels.
pub(super) struct LightingInput<'a> {
    pub(super) telemetry: Option<Telemetry>,
    pub(super) prefs: &'a Preferences,
    pub(super) mode: IdleMode,
    pub(super) menu_status: MenuStatus,
    pub(super) charge_state: ChargeState,
    pub(super) external_shutdown: bool,
    pub(super) comm_timeout_fault: bool,
    pub(super) safe: bool,
    pub(super) imu_lifted: bool,
    pub(super) imu_rolled_on_side: bool,
    pub(super) roll_negative: bool,
    pub(super) phase: u8,
    pub(super) dt_ms: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseScene {
    FullyCharged,
    Charging { percent: Percent },
    Flywheel,
    StatusBar,
    CriticalBattery,
    LowBattFlash,
    PresetPreview { intensity: u8 },
    Lock,
    Off,
    Effect { effect: Effect, intensity: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayScene {
    ShutdownFlash,
    ExternalShutdown,
    Menu { preview: MenuPreview },
    ToggleFlash { enabled: bool, intensity: u8 },
    Handtest { pads: FootpadState },
    CommFault,
    Fault { code: NonZeroU8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ObservedSample {
    display_dir: HeadlightDir,
    battery_percent: Percent,
    battery_alert: BatteryAlert,
}

/// Owns display history, pixel animator, 4-factor headlight fader, per-channel
/// brightness arbitration, battery estimation, timers, and fade-to-black buffer.
pub(super) struct Lighting {
    display: Display,
    animator: Animator,
    fader: HeadlightFader<HEADLIGHT_RAMP_STEP>,
    brightness: BrightnessTracker,
    battery: BatteryEstimator,
    observed: Option<ObservedSample>,
    boot_ms_left: u16,
    preview_ms_left: u16,
    flashlight_peek_ms: u16,
    toggle_flash_enabled: bool,
    toggle_flash_ms: u16,
    low_batt_timer_ms: u16,
    fade_scale: u8,
    last_pixels: [[u8; 3]; BAR_PIXELS],
}

impl Lighting {
    pub(super) fn new() -> Self {
        Self {
            display: Display::default(),
            animator: Animator::new(),
            fader: HeadlightFader::new(Headlight::OFF),
            brightness: BrightnessTracker::new(),
            battery: BatteryEstimator::default(),
            observed: None,
            boot_ms_left: BOOT_ANIM_MS,
            preview_ms_left: 0,
            flashlight_peek_ms: 0,
            toggle_flash_enabled: false,
            toggle_flash_ms: 0,
            low_batt_timer_ms: 0,
            fade_scale: 0,
            last_pixels: [[0; 3]; BAR_PIXELS],
        }
    }

    pub(super) fn set_local_headlight(&mut self, percent: Percent) {
        self.brightness.set_local_headlight(percent);
    }

    pub(super) fn set_local_status(&mut self, percent: Percent) {
        self.brightness.set_local_status(percent);
    }

    pub(super) fn preview_preset(&mut self, percent: Percent) {
        self.brightness.set_local_headlight(percent);
        self.preview_ms_left = PRESET_PREVIEW_MS;
        self.flashlight_peek_ms = FLASHLIGHT_PEEK_MS;
    }

    pub(super) fn trigger_toggle_flash(&mut self, enabled: bool) {
        self.toggle_flash_enabled = enabled;
        self.toggle_flash_ms = TOGGLE_FLASH_MS;
    }

    /// Update remote per-channel brightness baselines, light direction history,
    /// and the battery estimator (with VESC `battery_level` fallback) once per poll.
    #[inline(never)]
    pub(super) fn observe_sample(
        &mut self,
        board: Board,
        t: Telemetry,
        vesc_battery_pct: Option<Percent>,
    ) {
        self.brightness.observe_remote(t.brightness());
        let display_dir = self.display.headlight_dir(&t);
        let estimate = self.battery.update_with_fallback(
            board,
            t.decivolts,
            t.input_current,
            vesc_battery_pct,
        );
        self.observed = Some(ObservedSample {
            display_dir,
            battery_percent: estimate.percent,
            battery_alert: estimate.alert,
        });
    }

    /// Advance headlight 4-factor fader (call at 20 ms cadence or per step).
    #[inline(never)]
    pub(super) fn update_headlights<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        let menu_open = !matches_closed(input.menu_status);
        let (Some(t), Some(observed)) = (input.telemetry, self.observed) else {
            self.fader = HeadlightFader::new(Headlight::OFF);
            self.observed = None;
            platform.set_headlights(Headlight::OFF);
            return;
        };

        let saved_hl = input.prefs.headlight_brightness.min(Percent::MAX);
        // When user has not edited headlight_brightness below preset, honor preset if lower.
        let base_hl = if saved_hl == Percent::MAX {
            input.prefs.headlight_preset.percent()
        } else {
            saved_hl
        };
        let percent = self.brightness.effective_headlight(base_hl, input.safe);

        let headlight = if menu_open {
            // ALCM: config mode forces headlights ON at current level.
            Headlight::forward(percent)
        } else if t.is_flywheel() && t.pads.is_clear() {
            // Surfdado: flywheel mode suppresses headlights unless pads are pressed.
            Headlight::OFF
        } else if !input.prefs.enable_headlights || (input.safe && input.imu_lifted) {
            Headlight::OFF
        } else {
            match observed.display_dir {
                HeadlightDir::Off => Headlight::OFF,
                HeadlightDir::Forward => Headlight::forward(percent),
                HeadlightDir::Reverse => Headlight::reverse(percent),
            }
        };

        self.fader.set_target(headlight);
        let hl_mode = if input.external_shutdown || input.mode == IdleMode::ShuttingDown {
            HeadlightMode::ShuttingDown
        } else if menu_open || self.flashlight_peek_ms > 0 {
            HeadlightMode::Active
        } else if !input.prefs.enable_headlights {
            HeadlightMode::Off
        } else if input.mode == IdleMode::Dozing || (input.safe && input.imu_rolled_on_side) {
            HeadlightMode::Dozing
        } else if input.mode == IdleMode::Parked && input.safe {
            HeadlightMode::IdleDim
        } else {
            HeadlightMode::Active
        };
        platform.set_headlights(self.fader.tick_mode(hl_mode));
    }

    /// Render status bar pixels (call at 25 ms / 40 Hz when UART is idle).
    #[inline(never)]
    pub(super) fn render_pixels<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        // Advance lighting millisecond timers.
        self.preview_ms_left = self.preview_ms_left.saturating_sub(input.dt_ms);
        self.flashlight_peek_ms = self.flashlight_peek_ms.saturating_sub(input.dt_ms);
        self.toggle_flash_ms = self.toggle_flash_ms.saturating_sub(input.dt_ms);

        let pixels = &mut [[0; 3]; BAR_PIXELS];
        let (Some(t), Some(observed)) = (input.telemetry, self.observed) else {
            if input.external_shutdown {
                self.render_overlay(OverlayScene::ExternalShutdown, input, 255, pixels);
            } else if input.comm_timeout_fault {
                // ALCM internal comm timeout fault: magenta flash.
                let on = (input.phase >> 3) & 1 == 0;
                if on {
                    solid_bar(pixels, [255, 0, 255]);
                }
            }
            self.last_pixels = *pixels;
            platform.show_pixels(pixels);
            return;
        };

        let status_pct = self
            .brightness
            .effective_status(input.prefs.status_brightness);
        let status_intensity = scale_pct_to_u8(status_pct.get());

        // Track 10 s low-battery (< 10%) flash timer while parked.
        if input.safe && observed.battery_percent.get() < 10 {
            let next = self.low_batt_timer_ms.saturating_add(input.dt_ms);
            self.low_batt_timer_ms = if next >= LOW_BATT_FLASH_INTERVAL_MS + LOW_BATT_FLASH_WIDTH_MS
            {
                0
            } else {
                next
            };
        } else {
            self.low_batt_timer_ms = 0;
        }

        let base = self.select_base_scene(t, input, observed, status_intensity);
        let mut save_last = true;
        if let Some(overlay) = self.select_overlay_scene(t, input) {
            self.boot_ms_left = 0;
            match base {
                BaseScene::Lock => self.animator.advance(Effect::Breathe),
                BaseScene::Effect { effect, .. } => self.animator.advance(effect),
                BaseScene::FullyCharged
                | BaseScene::Charging { .. }
                | BaseScene::Flywheel
                | BaseScene::StatusBar
                | BaseScene::CriticalBattery
                | BaseScene::LowBattFlash
                | BaseScene::PresetPreview { .. }
                | BaseScene::Off => {}
            }
            self.render_overlay(overlay, input, status_intensity, pixels);
        } else {
            save_last = self.render_base(
                base,
                input,
                t,
                observed.battery_percent,
                status_intensity,
                pixels,
            );
        }
        if save_last {
            self.last_pixels = *pixels;
            self.fade_scale = 255;
        }
        platform.show_pixels(pixels);
    }

    /// Convenience combined update for host tests (`App::step`).
    #[cfg(not(target_os = "none"))]
    pub(super) fn render<P: Platform>(&mut self, platform: &mut P, input: LightingInput<'_>) {
        self.update_headlights(platform, &input);
        self.render_pixels(platform, &input);
    }

    #[inline(never)]
    fn select_base_scene(
        &mut self,
        t: Telemetry,
        input: &LightingInput<'_>,
        observed: ObservedSample,
        status_intensity: u8,
    ) -> BaseScene {
        let menu_open = !matches_closed(input.menu_status);
        if !input.safe || menu_open || input.charge_state != ChargeState::None {
            self.boot_ms_left = 0;
        }

        match input.charge_state {
            ChargeState::Full => return BaseScene::FullyCharged,
            ChargeState::Charging => {
                return BaseScene::Charging {
                    percent: observed.battery_percent,
                };
            }
            ChargeState::None => {}
        }

        if t.is_flywheel() {
            return BaseScene::Flywheel;
        }

        let high_duty = input.prefs.enable_duty_alerts
            && match t.motion {
                Motion::Riding { duty, .. } => duty >= HIGH_DUTY_DISPLAY_PCT,
                Motion::Parked { .. } => false,
            };
        // High riding duty (>= 70%) beats CriticalBattery so rider never loses duty warning.
        if high_duty {
            return BaseScene::StatusBar;
        }
        if observed.battery_alert == BatteryAlert::Critical {
            self.boot_ms_left = 0;
            return BaseScene::CriticalBattery;
        }
        if self.low_batt_timer_ms >= LOW_BATT_FLASH_INTERVAL_MS {
            return BaseScene::LowBattFlash;
        }
        if self.preview_ms_left != 0 {
            let scaled = vesc_math::scale_ratio_floor::<255, 900, 900>(u32::from(
                self.preview_ms_left.min(PRESET_PREVIEW_MS),
            ))
            .to_le_bytes()[0];
            return BaseScene::PresetPreview { intensity: scaled };
        }
        if is_disabled_refloat(t) {
            self.boot_ms_left = 0;
            return BaseScene::Lock;
        }
        if t.pads != FootpadState::None {
            self.boot_ms_left = 0;
            return BaseScene::StatusBar;
        }
        if !input.prefs.enable_status_leds {
            self.boot_ms_left = 0;
            return BaseScene::Off;
        }

        let boot_active = self.boot_ms_left != 0 && input.safe;
        if boot_active {
            self.boot_ms_left = self.boot_ms_left.saturating_sub(input.dt_ms);
        }
        let slot = match input.mode {
            IdleMode::Dozing => AnimSlot::Doze,
            IdleMode::ShuttingDown | IdleMode::Off => AnimSlot::Shutdown,
            IdleMode::Active | IdleMode::Parked if boot_active => AnimSlot::Boot,
            IdleMode::Active | IdleMode::Parked if input.safe => AnimSlot::Idle,
            IdleMode::Active | IdleMode::Parked => AnimSlot::Ride,
        };
        match input.prefs.animation(slot) {
            Effect::Battery => BaseScene::StatusBar,
            Effect::Off => BaseScene::Off,
            effect => BaseScene::Effect {
                effect,
                intensity: status_intensity,
            },
        }
    }

    #[inline(never)]
    fn render_base(
        &mut self,
        scene: BaseScene,
        input: &LightingInput<'_>,
        t: Telemetry,
        battery_percent: Percent,
        status_intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) -> bool {
        match scene {
            BaseScene::FullyCharged => {
                self.animator
                    .render_fully_charged(status_intensity.max(128), pixels);
            }
            BaseScene::Charging { percent } => {
                self.animator.render_charging(
                    percent,
                    input.phase,
                    status_intensity.max(128),
                    pixels,
                );
            }
            BaseScene::Flywheel => {
                self.animator
                    .render_flywheel(status_intensity.max(64), pixels);
            }
            BaseScene::CriticalBattery => {
                // Never black at 0%: pulse red at >= CRITICAL_MIN_INTENSITY.
                self.animator.render_critical_battery_pulse(
                    input.phase,
                    status_intensity.max(CRITICAL_MIN_INTENSITY),
                    pixels,
                );
            }
            BaseScene::LowBattFlash => {
                solid_bar(pixels, [255, 20, 20]);
            }
            BaseScene::PresetPreview { intensity } => {
                self.animator.render_preset_preview(
                    input.prefs.headlight_preset,
                    intensity,
                    pixels,
                );
            }
            BaseScene::Lock => {
                self.animator
                    .render_lock_breathe(LOCK_BREATHE_INTENSITY, pixels);
            }
            BaseScene::StatusBar => {
                let pad_rgb = (input.prefs.personal_color_hue != 0)
                    .then(|| hsv_to_rgb(input.prefs.personal_color_hue, status_intensity));
                Display::status_bar_with_options(
                    battery_percent,
                    &t,
                    status_intensity,
                    input.prefs.enable_duty_alerts,
                    pad_rgb,
                    true,
                    pixels,
                );
            }
            BaseScene::Off => {
                // ALCM 750 ms fade-to-black transition instead of hard cut.
                if self.fade_scale > 0 {
                    self.fade_scale = self.fade_scale.saturating_sub(FADE_TO_BLACK_STEP);
                    *pixels = self.last_pixels;
                    fade_pixels(pixels, self.fade_scale);
                }
                return false;
            }
            BaseScene::Effect { effect, intensity } => {
                self.animator.render_effect_oriented(
                    effect,
                    input.prefs.personal_color_hue,
                    intensity,
                    input.roll_negative,
                    pixels,
                );
            }
        }
        true
    }

    #[inline(never)]
    fn render_overlay(
        &mut self,
        scene: OverlayScene,
        input: &LightingInput<'_>,
        status_intensity: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        match scene {
            OverlayScene::ShutdownFlash => solid_bar(pixels, [255, 0, 0]),
            OverlayScene::ExternalShutdown => {
                // Collapsing red sweep while ADV2 waits for BMS cut.
                let step = usize::from(rem_by_10(input.phase >> 3));
                let count = 10usize.saturating_sub(step);
                for (idx, px) in pixels.iter_mut().enumerate() {
                    if idx < count {
                        *px = [255, 0, 0];
                    }
                }
            }
            OverlayScene::Menu { preview } => {
                self.render_menu_preview(preview, input.prefs.personal_color_hue, pixels);
            }
            OverlayScene::ToggleFlash { enabled, intensity } => {
                render_toggle_flash(enabled, intensity, pixels);
            }
            OverlayScene::Handtest { pads } => {
                self.animator.render_handtest_idle(
                    pads,
                    input.phase,
                    status_intensity.max(128),
                    pixels,
                );
            }
            OverlayScene::CommFault => {
                if (input.phase >> 3) & 1 == 0 {
                    solid_bar(pixels, [255, 0, 255]);
                }
            }
            OverlayScene::Fault { code } => {
                self.animator
                    .render_fault_bar(code, input.phase, 255, pixels);
            }
        }
    }

    #[inline(never)]
    fn render_menu_preview(
        &mut self,
        preview: MenuPreview,
        hue: u8,
        pixels: &mut [[u8; 3]; BAR_PIXELS],
    ) {
        const FLASH_RGB: [[u8; 3]; 13] = [
            [200, 200, 200], // HeadlightPreset
            [200, 200, 200], // HeadlightBrightness
            [255, 255, 255], // StatusBrightness
            [0, 200, 80],    // BootAnim
            [0, 160, 200],   // IdleAnim
            [60, 80, 200],   // RideAnim
            [160, 0, 200],   // DozeAnim
            [200, 0, 120],   // ShutdownAnim
            [0, 0, 0],       // PersonalColor (uses render_color_split)
            [255, 80, 0],    // DutyAlerts
            [0, 140, 255],   // IdleTimeout
            [200, 200, 0],   // EnableBeep
            [0, 200, 160],   // EnableStatusLeds
        ];
        match preview {
            MenuPreview::CategoryFlash {
                category: MenuCategory::PersonalColor,
            } => render_color_split(200, pixels),
            MenuPreview::CategoryFlash { category } => {
                if let Some(&rgb) = FLASH_RGB.get(usize::from(category.index())) {
                    solid_bar(pixels, rgb);
                }
            }
            MenuPreview::HeadlightLevel(pct) => {
                // Proportional bar: Full (100%) = 10 LEDs, Dim (15%) = 2 LEDs (fixes inversion!).
                self.animator.render_menu_bar(0, pct, hue, 200, pixels);
            }
            MenuPreview::StatusBrightness(pct) => {
                solid_bar(pixels, [scale_pct_to_u8(pct.get()); 3]);
            }
            MenuPreview::Animation(effect) => {
                self.animator.render_effect(effect, hue, 200, pixels);
            }
            MenuPreview::PersonalColor(color_hue) => {
                solid_bar(pixels, hsv_to_rgb(color_hue, 200));
            }
            MenuPreview::Toggle(enabled) => {
                render_toggle_flash(enabled, 200, pixels);
            }
        }
    }

    fn select_overlay_scene(
        &self,
        t: Telemetry,
        input: &LightingInput<'_>,
    ) -> Option<OverlayScene> {
        if input.external_shutdown {
            return Some(OverlayScene::ExternalShutdown);
        }
        if input.mode == IdleMode::ShuttingDown && input.phase & 4 == 0 {
            return Some(OverlayScene::ShutdownFlash);
        }
        if let MenuStatus::Open { preview, .. } = input.menu_status {
            return Some(OverlayScene::Menu { preview });
        }
        if self.toggle_flash_ms != 0 {
            let intensity = vesc_math::scale_ratio_floor::<255, 500, 500>(u32::from(
                self.toggle_flash_ms.min(TOGGLE_FLASH_MS),
            ))
            .to_le_bytes()[0];
            return Some(OverlayScene::ToggleFlash {
                enabled: self.toggle_flash_enabled,
                intensity,
            });
        }
        // Surfdado handtest: always show pulsing amber idle indicator whenever handtest is active.
        if let Source::Refloat { handtest: true, .. } = t.source {
            return Some(OverlayScene::Handtest { pads: t.pads });
        }
        if input.comm_timeout_fault {
            return Some(OverlayScene::CommFault);
        }
        t.fault.map(|code| OverlayScene::Fault { code })
    }

    #[cfg(test)]
    pub(super) const fn brightness(&self) -> Option<LcmBrightness> {
        self.brightness.brightness()
    }

    #[cfg(test)]
    pub(super) const fn effective_headlight(&self, saved: Percent, safe: bool) -> Percent {
        self.brightness.effective_headlight(saved, safe)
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
    pub(super) const fn preview_ms(&self) -> u16 {
        self.preview_ms_left
    }

    #[cfg(test)]
    pub(super) fn set_preview_ms(&mut self, ms: u16) {
        self.preview_ms_left = ms;
    }
}

const fn matches_closed(status: MenuStatus) -> bool {
    match status {
        MenuStatus::Closed => true,
        MenuStatus::Open { .. } => false,
    }
}

#[inline(always)]
pub(super) const fn scale_pct_to_u8(percent: u8) -> u8 {
    let clamped = if percent > 100 { 100 } else { percent };
    vesc_math::scale_ratio_floor::<255, 100, 100>(u32::from_le_bytes([clamped, 0, 0, 0]))
        .to_le_bytes()[0]
}

#[cfg(test)]
pub(super) const fn scale_percent(percent: u8) -> u8 {
    scale_pct_to_u8(percent)
}
