//! Lighting state, 4-factor headlight ramping, scene selection, live menu previews,
//! fade-to-black transitions, and startup/charging/flywheel/handtest policies.

#[cfg(test)]
use lcm_core::LcmBrightness;
use lcm_core::{
    Display, FootpadState, Headlight, HeadlightDir, Motion, Percent, Source, Telemetry,
    anim::{
        Animator, BAR_PIXELS, Effect, decay_pixels, fill_bar, hsv_to_rgb, rem_by_10,
        render_color_split, render_toggle_flash, solid_bar,
    },
    battery::{BatteryAlert, BatterySoc},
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
const LOCK_BREATHE_INTENSITY: u8 = 96;
/// Matches `lcm_core::display::DUTY_BAR_MIN` (70%).
const HIGH_DUTY_DISPLAY_PCT: u8 = 70;
/// Minimum red intensity for `CriticalBattery` pulse so 0% never goes black.
const CRITICAL_MIN_INTENSITY: u8 = 64;

/// Bitmask flags carried inside [`LightingInput::flags`].
///
/// Bits `0..=2` intentionally match [`lcm_core::imu::ImuFlags`] so `App::tick_1ms`
/// forwards all three IMU flags in a single `ldrb` + `ands #7`.
pub(super) const LIGHT_IMU_LIFTED: u8 = lcm_core::imu::ImuFlags::LIFTED;
pub(super) const LIGHT_IMU_ROLLED: u8 = lcm_core::imu::ImuFlags::SIDE_ROLL;
pub(super) const LIGHT_ROLL_NEG: u8 = lcm_core::imu::ImuFlags::ROLL_NEGATIVE;
pub(super) const LIGHT_SAFE: u8 = 1 << 3;
pub(super) const LIGHT_EXT_SHUTDOWN: u8 = 1 << 4;
pub(super) const LIGHT_COMM_FAULT: u8 = 1 << 5;

/// Per-frame inputs needed to update headlights and status-bar pixels.
pub(super) struct LightingInput<'a> {
    pub(super) telemetry: Option<&'a Telemetry>,
    pub(super) prefs: &'a Preferences,
    pub(super) mode: IdleMode,
    pub(super) menu_status: MenuStatus,
    pub(super) charge_state: ChargeState,
    pub(super) flags: u8,
    pub(super) phase: u8,
    pub(super) dt_ms: u16,
}

impl LightingInput<'_> {
    #[inline(always)]
    const fn flag(&self, bit: u8) -> bool {
        self.flags & bit != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayKind {
    None,
    ExternalShutdown,
    ShutdownFlash,
    Menu,
    ToggleFlash,
    Handtest,
    CommFault,
    Fault,
}

const TIMER_PREVIEW: usize = 0;
const TIMER_FLASHLIGHT_PEEK: usize = 1;
const TIMER_TOGGLE_FLASH: usize = 2;

/// Owns display history, pixel animator, 4-factor headlight fader, per-channel
/// brightness arbitration, board-agnostic VESC SoC, timers, and pixel buffer.
pub(super) struct Lighting {
    fader: HeadlightFader<HEADLIGHT_RAMP_STEP>,
    display: Display,
    animator: Animator,
    brightness: BrightnessTracker,
    battery: BatterySoc,
    display_dir: Option<HeadlightDir>,
    boot_ms_left: u16,
    timers_ms: [u16; 3],
    low_batt_timer_ms: u16,
    toggle_flash_enabled: bool,
    pixels: [[u8; 3]; BAR_PIXELS],
}

impl Lighting {
    pub(super) fn new() -> Self {
        Self {
            fader: HeadlightFader::new(Headlight::OFF),
            display: Display::default(),
            animator: Animator::new(),
            brightness: BrightnessTracker::new(),
            battery: BatterySoc::UNKNOWN,
            display_dir: None,
            boot_ms_left: BOOT_ANIM_MS,
            timers_ms: [0; 3],
            low_batt_timer_ms: 0,
            toggle_flash_enabled: false,
            pixels: Default::default(),
        }
    }

    pub(super) const fn battery_soc(&self) -> BatterySoc {
        self.battery
    }

    pub(super) fn observe_battery(&mut self, percent: Percent) {
        self.battery.observe(percent);
    }

    pub(super) fn set_local_headlight(&mut self, percent: Percent) {
        self.brightness.set_local_headlight(percent);
    }

    pub(super) fn set_local_status(&mut self, percent: Percent) {
        self.brightness.set_local_status(percent);
    }

    pub(super) fn preview_preset(&mut self, percent: Percent) {
        self.brightness.set_local_headlight(percent);
        self.timers_ms[TIMER_PREVIEW] = PRESET_PREVIEW_MS;
        self.timers_ms[TIMER_FLASHLIGHT_PEEK] = FLASHLIGHT_PEEK_MS;
    }

    pub(super) fn trigger_toggle_flash(&mut self, enabled: bool) {
        self.toggle_flash_enabled = enabled;
        self.timers_ms[TIMER_TOGGLE_FLASH] = TOGGLE_FLASH_MS;
    }

    pub(super) fn clear_and_show<P: Platform>(&mut self, platform: &mut P) {
        solid_bar(&mut self.pixels, [0; 3]);
        platform.show_pixels(&self.pixels);
    }

    /// Update remote per-channel brightness baselines, light direction history,
    /// and any VESC `battery_level` carried by fallback telemetry.
    #[inline(never)]
    pub(super) fn observe_sample(&mut self, t: &Telemetry, vesc_battery_pct: Option<Percent>) {
        self.brightness.observe_remote(t.brightness());
        self.display_dir = Some(self.display.headlight_dir(t));
        if let Some(pct) = vesc_battery_pct {
            self.battery.observe(pct);
        }
    }

    /// Advance headlight 4-factor fader (call at 20 ms cadence or per step).
    #[inline(never)]
    pub(super) fn update_headlights<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        let output = if let (Some(t), Some(display_dir)) = (input.telemetry, self.display_dir) {
            let menu_open = !matches_closed(input.menu_status);
            let enabled = input.prefs.enable_headlights();
            let safe = input.flag(LIGHT_SAFE);
            let mode = input.mode;
            let percent = self
                .brightness
                .effective_headlight(input.prefs.headlight_brightness, safe);

            let headlight = if menu_open {
                // ALCM: config mode forces headlights ON at current level.
                Headlight::forward(percent)
            } else if !enabled
                || (safe && input.flag(LIGHT_IMU_LIFTED))
                || (t.is_flywheel() && t.pads.is_clear())
            {
                // Surfdado: flywheel mode suppresses headlights unless pads are pressed.
                Headlight::OFF
            } else {
                match display_dir {
                    HeadlightDir::Off => Headlight::OFF,
                    HeadlightDir::Forward => Headlight::forward(percent),
                    HeadlightDir::Reverse => Headlight::reverse(percent),
                }
            };

            self.fader.set_target(headlight);
            let hl_mode = if input.flag(LIGHT_EXT_SHUTDOWN) || mode == IdleMode::ShuttingDown {
                HeadlightMode::ShuttingDown
            } else if menu_open || self.timers_ms[TIMER_FLASHLIGHT_PEEK] > 0 {
                HeadlightMode::Active
            } else if !enabled {
                HeadlightMode::Off
            } else if mode == IdleMode::Dozing || (safe && input.flag(LIGHT_IMU_ROLLED)) {
                HeadlightMode::Dozing
            } else if safe && mode == IdleMode::Parked {
                HeadlightMode::IdleDim
            } else {
                HeadlightMode::Active
            };
            self.fader.tick_mode(hl_mode)
        } else {
            self.fader = HeadlightFader::new(Headlight::OFF);
            self.display_dir = None;
            Headlight::OFF
        };
        platform.set_headlights(output);
    }

    /// Render status bar pixels (call at 25 ms / 40 Hz when UART is idle).
    #[inline(never)]
    pub(super) fn render_pixels<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        // Advance lighting millisecond timers in one shared loop.
        for timer in &mut self.timers_ms {
            *timer = timer.saturating_sub(input.dt_ms);
        }

        if let (Some(t), Some(_)) = (input.telemetry, self.display_dir) {
            let status_pct = self
                .brightness
                .effective_status(input.prefs.status_brightness);
            let status_intensity = scale_pct_to_u8(status_pct.get());

            // Track 10 s low-battery (< 10%) flash timer while parked once SoC is known.
            let is_low_batt = self.battery.percent().is_some_and(|p| p.get() < 10);
            if input.flag(LIGHT_SAFE) && is_low_batt {
                let next = self.low_batt_timer_ms.wrapping_add(input.dt_ms);
                self.low_batt_timer_ms =
                    if next >= LOW_BATT_FLASH_INTERVAL_MS + LOW_BATT_FLASH_WIDTH_MS {
                        0
                    } else {
                        next
                    };
            } else {
                self.low_batt_timer_ms = 0;
            }

            let overlay = self.select_overlay(t, input);
            self.render_base_or_advance(t, input, status_intensity, overlay != OverlayKind::None);
            self.render_overlay(overlay, t, input, status_intensity);
        } else if input.flag(LIGHT_EXT_SHUTDOWN) {
            render_external_shutdown(input.phase, &mut self.pixels);
        } else {
            render_comm_or_off(input.flag(LIGHT_COMM_FAULT), input.phase, &mut self.pixels);
        }
        platform.show_pixels(&self.pixels);
    }

    /// Convenience combined update for host tests (`App::step`).
    #[cfg(not(target_os = "none"))]
    pub(super) fn render<P: Platform>(&mut self, platform: &mut P, input: LightingInput<'_>) {
        self.update_headlights(platform, &input);
        self.render_pixels(platform, &input);
    }

    /// Render the highest-priority base scene, or when an overlay hides the bar,
    /// advance the underlying effect animator without drawing.
    #[inline(never)]
    fn render_base_or_advance(
        &mut self,
        t: &Telemetry,
        input: &LightingInput<'_>,
        status_intensity: u8,
        overlay_active: bool,
    ) {
        if !input.flag(LIGHT_SAFE)
            || !matches_closed(input.menu_status)
            || input.charge_state != ChargeState::None
        {
            self.boot_ms_left = 0;
        }
        // Snapshot boot state before clearing so an overlay during boot still
        // advances the Boot animation slot.
        let boot_active = self.boot_ms_left != 0 && input.flag(LIGHT_SAFE);
        if overlay_active {
            self.boot_ms_left = 0;
        }

        if input.charge_state != ChargeState::None {
            if !overlay_active {
                let intensity = status_intensity.max(128);
                if input.charge_state == ChargeState::Full {
                    self.animator
                        .render_fully_charged(intensity, &mut self.pixels);
                } else {
                    let pct = self
                        .battery
                        .percent()
                        .unwrap_or(const { Percent::try_new(10).unwrap() });
                    self.animator
                        .render_charging(pct, input.phase, intensity, &mut self.pixels);
                }
            }
            return;
        }
        if t.is_flywheel() {
            if !overlay_active {
                self.animator
                    .render_flywheel(status_intensity.max(64), &mut self.pixels);
            }
            return;
        }

        // High riding duty (>= 70%) beats CriticalBattery so rider never loses duty warning.
        let high_duty = input.prefs.enable_duty_alerts()
            && match t.motion {
                Motion::Riding { duty, .. } => duty >= HIGH_DUTY_DISPLAY_PCT,
                Motion::Parked { .. } => false,
            };
        let mut draw_off = false;
        if !high_duty {
            if self.battery.alert() == BatteryAlert::Critical {
                self.boot_ms_left = 0;
                if !overlay_active {
                    // Never black at 0%: pulse red at >= CRITICAL_MIN_INTENSITY.
                    self.animator.render_critical_battery_pulse(
                        input.phase,
                        status_intensity.max(CRITICAL_MIN_INTENSITY),
                        &mut self.pixels,
                    );
                }
                return;
            }
            if self.low_batt_timer_ms >= LOW_BATT_FLASH_INTERVAL_MS {
                if !overlay_active {
                    solid_bar(&mut self.pixels, [255, 20, 20]);
                }
                return;
            }
            if self.timers_ms[TIMER_PREVIEW] != 0 {
                if !overlay_active {
                    let scaled = vesc_math::scale_ratio_floor::<255, 900, 900>(u32::from(
                        self.timers_ms[TIMER_PREVIEW].min(PRESET_PREVIEW_MS),
                    ))
                    .to_le_bytes()[0];
                    self.animator.render_preset_preview(
                        input.prefs.headlight_preset,
                        scaled,
                        &mut self.pixels,
                    );
                }
                return;
            }
            let effect_params = if is_disabled_refloat(t) {
                self.boot_ms_left = 0;
                Some((Effect::Breathe, 0, LOCK_BREATHE_INTENSITY, false))
            } else if t.pads != FootpadState::None {
                self.boot_ms_left = 0;
                None
            } else if !input.prefs.enable_status_leds() {
                self.boot_ms_left = 0;
                draw_off = true;
                None
            } else {
                if boot_active {
                    self.boot_ms_left = self.boot_ms_left.saturating_sub(input.dt_ms);
                }
                let slot = if input.mode == IdleMode::Dozing {
                    AnimSlot::Doze
                } else if input.mode >= IdleMode::ShuttingDown {
                    AnimSlot::Shutdown
                } else if boot_active {
                    AnimSlot::Boot
                } else if input.flag(LIGHT_SAFE) {
                    AnimSlot::Idle
                } else {
                    AnimSlot::Ride
                };
                match input.prefs.animation(slot) {
                    Effect::Battery => None,
                    Effect::Off => {
                        draw_off = true;
                        None
                    }
                    effect => Some((
                        effect,
                        input.prefs.personal_color_hue,
                        status_intensity,
                        input.flag(LIGHT_ROLL_NEG),
                    )),
                }
            };
            if let Some((effect, hue, intensity, flip)) = effect_params {
                if overlay_active {
                    self.animator.advance(effect);
                } else {
                    self.animator.render_effect_oriented(
                        effect,
                        hue,
                        intensity,
                        flip,
                        &mut self.pixels,
                    );
                }
                return;
            }
        }

        if overlay_active {
            return;
        }
        if draw_off {
            // In-place ~750 ms perceptual fade-to-black without a second pixel buffer.
            decay_pixels(&mut self.pixels);
        } else {
            let soc = self.battery.percent();
            if soc.is_some() || high_duty || !t.pads.is_clear() {
                // Single status_bar_with_options + hsv_to_rgb call site: footpads and
                // high-duty warnings render immediately on tick 1 before cmd 51 arrives.
                let pad_rgb = (input.prefs.personal_color_hue != 0)
                    .then(|| hsv_to_rgb(input.prefs.personal_color_hue, status_intensity));
                Display::status_bar_with_options(
                    soc.unwrap_or(Percent::MAX),
                    t,
                    status_intensity,
                    input.prefs.enable_duty_alerts(),
                    pad_rgb,
                    soc.is_some(),
                    &mut self.pixels,
                );
            } else {
                solid_bar(&mut self.pixels, [0; 3]);
            }
        }
    }

    fn select_overlay(&self, t: &Telemetry, input: &LightingInput<'_>) -> OverlayKind {
        if input.flag(LIGHT_EXT_SHUTDOWN) {
            OverlayKind::ExternalShutdown
        } else if input.mode == IdleMode::ShuttingDown && input.phase & 4 == 0 {
            OverlayKind::ShutdownFlash
        } else if !matches_closed(input.menu_status) {
            OverlayKind::Menu
        } else if self.timers_ms[TIMER_TOGGLE_FLASH] != 0 {
            OverlayKind::ToggleFlash
        } else if let Source::Refloat { handtest: true, .. } = t.source {
            // Surfdado handtest: always show pulsing amber idle indicator whenever handtest is active.
            OverlayKind::Handtest
        } else if input.flag(LIGHT_COMM_FAULT) {
            OverlayKind::CommFault
        } else if t.fault.is_some() {
            OverlayKind::Fault
        } else {
            OverlayKind::None
        }
    }

    #[inline(never)]
    fn render_overlay(
        &mut self,
        kind: OverlayKind,
        t: &Telemetry,
        input: &LightingInput<'_>,
        status_intensity: u8,
    ) {
        match kind {
            OverlayKind::None => {}
            OverlayKind::ExternalShutdown => {
                render_external_shutdown(input.phase, &mut self.pixels);
            }
            OverlayKind::ShutdownFlash => solid_bar(&mut self.pixels, [255, 0, 0]),
            OverlayKind::Menu => {
                if let MenuStatus::Open { preview, .. } = input.menu_status {
                    render_menu_preview(
                        &mut self.animator,
                        preview,
                        input.prefs.personal_color_hue,
                        &mut self.pixels,
                    );
                }
            }
            OverlayKind::ToggleFlash => {
                let intensity = vesc_math::scale_ratio_floor::<255, 500, 500>(u32::from(
                    self.timers_ms[TIMER_TOGGLE_FLASH].min(TOGGLE_FLASH_MS),
                ))
                .to_le_bytes()[0];
                render_toggle_flash(self.toggle_flash_enabled, intensity, &mut self.pixels);
            }
            OverlayKind::Handtest => {
                self.animator.render_handtest_idle(
                    t.pads,
                    input.phase,
                    status_intensity.max(128),
                    &mut self.pixels,
                );
            }
            OverlayKind::CommFault => {
                render_comm_or_off(true, input.phase, &mut self.pixels);
            }
            OverlayKind::Fault => {
                if let Some(code) = t.fault {
                    self.animator
                        .render_fault_bar(code, input.phase, 255, &mut self.pixels);
                }
            }
        }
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
        self.timers_ms[TIMER_PREVIEW]
    }

    #[cfg(test)]
    pub(super) fn set_preview_ms(&mut self, ms: u16) {
        self.timers_ms[TIMER_PREVIEW] = ms;
    }
}

const fn matches_closed(status: MenuStatus) -> bool {
    match status {
        MenuStatus::Closed => true,
        MenuStatus::Open { .. } => false,
    }
}

fn render_external_shutdown(phase: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
    // Collapsing red sweep while ADV2 waits for BMS cut.
    fill_bar(pixels, 10 - rem_by_10(phase >> 3), [255, 0, 0]);
}

fn render_comm_or_off(comm_fault: bool, phase: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
    // ALCM internal comm timeout fault: magenta flash.
    solid_bar(
        pixels,
        if comm_fault && (phase >> 3) & 1 == 0 {
            [255, 0, 255]
        } else {
            [0; 3]
        },
    );
}

#[inline(never)]
fn render_menu_preview(
    animator: &mut Animator,
    preview: MenuPreview,
    hue: u8,
    pixels: &mut [[u8; 3]; BAR_PIXELS],
) {
    const MENU_INTENSITY: u8 = 200;
    const FLASH_RGB: [[u8; 3]; 12] = [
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
    let rgb = match preview {
        MenuPreview::CategoryFlash {
            category: MenuCategory::PersonalColor,
        } => {
            render_color_split(MENU_INTENSITY, pixels);
            return;
        }
        MenuPreview::CategoryFlash { category } => {
            let Some(&rgb) = FLASH_RGB.get(usize::from(category.index())) else {
                return;
            };
            rgb
        }
        MenuPreview::HeadlightLevel(pct) => {
            animator.render_menu_bar(0, pct, hue, MENU_INTENSITY, pixels);
            return;
        }
        MenuPreview::StatusBrightness(pct) => [scale_pct_to_u8(pct.get()); 3],
        MenuPreview::Animation(effect) => {
            animator.render_effect(effect, hue, MENU_INTENSITY, pixels);
            return;
        }
        MenuPreview::PersonalColor(color_hue) => {
            solid_bar(pixels, hsv_to_rgb(color_hue, MENU_INTENSITY));
            return;
        }
        MenuPreview::Toggle(enabled) => {
            render_toggle_flash(enabled, MENU_INTENSITY, pixels);
            return;
        }
    };
    solid_bar(pixels, rgb);
}

#[inline(always)]
pub(super) fn scale_pct_to_u8(percent: u8) -> u8 {
    lcm_core::anim::scale_pct_to_u8(percent)
}

#[cfg(test)]
pub(super) const fn scale_percent(percent: u8) -> u8 {
    lcm_core::anim::scale_pct_to_u8(percent)
}
