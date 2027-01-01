//! Lighting state, 4-factor headlight ramping, single-pass scene painter,
//! fade-to-black transitions, and startup/charging/flywheel/handtest policies.

mod bar;
mod headlights;
mod overlays;

use lcm_core::{
    Display, DisplaySample, Headlight, HeadlightDir, Motion, Percent, Source, Telemetry,
    anim::{
        Animator, BAR_PIXELS, Effect, ceil_div_by_10, decay_pixels, fill_range, hsv_to_rgb,
        pulse_half, rem_by_10, scale_u8, tri_wave,
    },
    battery::{BatteryAlert, BatterySoc},
    fader::{BrightnessTracker, HeadlightFader, HeadlightMode},
    prefs::{AnimSlot, Preferences},
};

use super::Platform;
use super::{charge::ChargeState, telemetry::is_disabled_refloat};
use crate::{menu::SettingSlot, power::IdleMode};

/// Headlight slew step per 20 ms tick (`2% / 20 ms` ≈ `100 %/s`).
const HEADLIGHT_RAMP_STEP: u8 = 2;
/// Boot animation duration (`4,000 ms`, Surfdado/ALCM parity).
const BOOT_ANIM_MS: u16 = 4_000;
/// ALCM green/red toggle flash duration (`500 ms`).
const TOGGLE_FLASH_MS: u16 = 500;
/// Surfdado `< 10%` idle red flash interval (`10,000 ms`) & pulse width (`50 ms`).
const LOW_BATT_FLASH_INTERVAL_MS: u16 = 10_000;
const LOW_BATT_FLASH_WIDTH_MS: u16 = 50;
const LOCK_BREATHE_INTENSITY: u8 = 96;
/// Minimum red intensity for `CriticalBattery` pulse so 0% never goes black.
const CRITICAL_MIN_INTENSITY: u8 = 64;
const SLOT_INTENSITY: u8 = 200;

/// Single-byte overlay priority returned by [`Lighting::classify_overlay`] so
/// the 7 overlay checks run once per frame.
#[repr(u8)]
#[derive(Clone, Copy)]
enum OverlayKind {
    ExtShutdown = 1,
    ShutdownFlash = 2,
    Menu = 3,
    ToggleFlash = 4,
    Handtest = 5,
    CommFault = 6,
    Fault = 7,
}

const _: () = assert!(core::mem::size_of::<Option<OverlayKind>>() == 1);

/// Per-frame decisions passed together in one Thumb argument register.
#[derive(Clone, Copy)]
struct BarStyle {
    intensity: u8,
    overlay: Option<OverlayKind>,
}

/// Bitmask flags carried inside [`LightingInput::flags`].
pub(super) const LIGHT_IMU_LIFTED: u8 = lcm_core::imu::ImuFlags::LIFTED;
pub(super) const LIGHT_IMU_ROLLED: u8 = lcm_core::imu::ImuFlags::SIDE_ROLL;
pub(super) const LIGHT_ROLL_NEG: u8 = lcm_core::imu::ImuFlags::ROLL_NEGATIVE;
pub(super) const LIGHT_SAFE: u8 = 1 << 3;
pub(super) const LIGHT_EXT_SHUTDOWN: u8 = 1 << 4;
pub(super) const LIGHT_COMM_FAULT: u8 = 1 << 5;
pub(super) const LIGHT_MENU_MARKER: u8 = 1 << 6;
pub(super) const LIGHT_ADVANCE_ANIM: u8 = 1 << 7;

/// Per-frame inputs needed to update headlights and status-bar pixels.
pub(super) struct LightingInput<'a> {
    pub(super) telemetry: Option<&'a DisplaySample>,
    pub(super) prefs: &'a Preferences,
    pub(super) mode: IdleMode,
    pub(super) active_slot: Option<SettingSlot>,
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

/// A uniform prefix of the bar. Other scenes draw directly into the pixels.
struct Span {
    end: u8,
    color: [u8; 3],
}

impl Span {
    const fn solid(color: [u8; 3]) -> Option<Self> {
        Self::bar(10, color)
    }

    const fn bar(end: u8, color: [u8; 3]) -> Option<Self> {
        Some(Self { end, color })
    }

    fn paint(self, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        fill_range(pixels, 0, self.end, self.color);
    }
}

/// Owns display history, pixel animator, 4-factor headlight fader, per-channel
/// brightness arbitration, board-agnostic VESC SoC, timers, and pixel buffer.
#[repr(C)]
pub(super) struct Lighting {
    boot_ms_elapsed: u16,
    toggle_flash_ms: u16,
    low_batt_timer_ms: u16,
    battery_polls_left: u8,
    battery: BatterySoc,
    toggle_flash_enabled: bool,
    preview_effect: Option<Effect>,
    preview_hue: Option<u8>,
    brightness: BrightnessTracker,
    display: Display,
    animator: Animator,
    fader: HeadlightFader<HEADLIGHT_RAMP_STEP>,
    #[cfg(test)]
    fader_target: Headlight,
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
            boot_ms_elapsed: 0,
            toggle_flash_ms: 0,
            low_batt_timer_ms: 0,
            battery_polls_left: 0,
            toggle_flash_enabled: false,
            preview_effect: None,
            preview_hue: None,
            #[cfg(test)]
            fader_target: Headlight::OFF,
            pixels: Default::default(),
        }
    }

    pub(super) fn set_preview_effect(&mut self, effect: Option<Effect>) {
        self.preview_effect = effect;
    }

    pub(super) fn set_preview_hue(&mut self, hue: Option<u8>) {
        self.preview_hue = hue;
    }

    #[inline(never)]
    pub(super) fn clear_previews(&mut self) {
        self.preview_effect = None;
        self.preview_hue = None;
    }

    pub(super) const fn battery_soc(&self) -> BatterySoc {
        self.battery
    }

    pub(super) fn observe_battery(&mut self, percent: Percent) {
        self.battery.observe(percent);
        self.battery_polls_left = super::BATTERY_SOC_STALE_POLLS;
    }

    /// Age a battery sample once per completed UART poll and clear it on expiry.
    #[inline(always)]
    pub(super) fn age_battery_poll(&mut self) -> bool {
        let Some(left) = self.battery_polls_left.checked_sub(1) else {
            return false;
        };
        self.battery_polls_left = left;
        if left == 0 {
            self.battery = BatterySoc::UNKNOWN;
        }
        left == 0
    }

    pub(super) fn set_local_headlight(&mut self, percent: Percent) {
        self.brightness.set_local_headlight(percent);
    }

    pub(super) fn trigger_toggle_flash(&mut self, enabled: bool) {
        self.toggle_flash_enabled = enabled;
        self.toggle_flash_ms = TOGGLE_FLASH_MS;
    }

    pub(super) fn clear_and_show<P: Platform>(&mut self, platform: &mut P) {
        fill_range(&mut self.pixels, 0, 0, [0; 3]);
        platform.show_pixels(&self.pixels);
    }

    /// Update remote per-channel brightness baselines, light direction history,
    /// and any VESC `battery_level` carried by fallback telemetry.
    #[inline(never)]
    pub(super) fn observe_sample(&mut self, t: &Telemetry, vesc_battery_pct: Option<Percent>) {
        self.brightness.observe_remote(t.brightness());
        let _ = self.display.headlight_dir(t);
        if let Some(pct) = vesc_battery_pct {
            self.observe_battery(pct);
        }
    }

    /// Render status bar pixels (call at 4 ms / 250 Hz when UART is idle).
    #[inline(never)]
    pub(super) fn render_pixels<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        self.render_pixels_mode(platform, input, false);
    }

    /// Convenience combined update for host tests (`App::step`).
    #[cfg(not(target_os = "none"))]
    pub(super) fn render<P: Platform>(&mut self, platform: &mut P, input: LightingInput<'_>) {
        self.update_headlights(platform, &input);
        self.render_pixels_mode(platform, &input, true);
    }

    fn render_pixels_mode<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
        advance_after: bool,
    ) {
        self.toggle_flash_ms = self.toggle_flash_ms.saturating_sub(input.dt_ms);

        let (span, style) = if let Some(t) = input.telemetry {
            // Ingest observes direction before publishing the display sample.
            debug_assert!(self.display.direction().is_some());
            let status_pct = self
                .brightness
                .effective_status(input.prefs.status_brightness);
            let status_intensity = lcm_core::anim::scale_pct_to_u8(status_pct);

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

            let style = BarStyle {
                overlay: self.classify_overlay(t, input),
                intensity: status_intensity,
            };
            (
                self.render_base_or_advance(t, input, style, advance_after),
                style,
            )
        } else {
            self.clear_previews();
            let kind = if input.flag(LIGHT_EXT_SHUTDOWN) {
                Some(OverlayKind::ExtShutdown)
            } else if input.flag(LIGHT_COMM_FAULT) {
                Some(OverlayKind::CommFault)
            } else {
                None
            };
            let base = if kind.is_none() {
                Span::bar(0, [0; 3])
            } else {
                None
            };
            (
                base,
                BarStyle {
                    overlay: kind,
                    intensity: 0,
                },
            )
        };
        let span = if let Some(kind) = style.overlay {
            self.render_overlay(kind, input, style.intensity, advance_after)
        } else {
            span
        };
        if let Some(s) = span {
            s.paint(&mut self.pixels);
        }
        platform.show_pixels(&self.pixels);
    }

    #[inline(always)]
    fn classify_overlay(
        &self,
        t: &DisplaySample,
        input: &LightingInput<'_>,
    ) -> Option<OverlayKind> {
        let handtest = match t.source {
            Source::Refloat { handtest, .. } => handtest,
            Source::Vesc => false,
        };
        if input.flag(LIGHT_EXT_SHUTDOWN) {
            Some(OverlayKind::ExtShutdown)
        } else if input.mode == IdleMode::ShuttingDown && input.phase & 16 == 0 {
            Some(OverlayKind::ShutdownFlash)
        } else if input.active_slot.is_some() {
            Some(OverlayKind::Menu)
        } else if self.toggle_flash_ms != 0 {
            Some(OverlayKind::ToggleFlash)
        } else if handtest {
            Some(OverlayKind::Handtest)
        } else if input.flag(LIGHT_COMM_FAULT) {
            Some(OverlayKind::CommFault)
        } else if t.fault.is_some() {
            Some(OverlayKind::Fault)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub(super) const fn effective_headlight(&self, saved: Percent, safe: bool) -> Percent {
        self.brightness.effective_headlight(saved, safe)
    }

    #[cfg(test)]
    pub(super) const fn effective_status(&self, saved: Percent) -> Percent {
        self.brightness.effective_status(saved)
    }

    #[cfg(test)]
    pub(super) const fn fader_target(&self) -> Headlight {
        self.fader_target
    }
}

#[inline(always)]
#[cfg(test)]
pub(super) fn scale_pct_to_u8(percent: u8) -> u8 {
    match Percent::try_new(percent) {
        Some(percent) => lcm_core::anim::scale_pct_to_u8(percent),
        None => lcm_core::anim::scale_pct_to_u8(Percent::MAX),
    }
}
