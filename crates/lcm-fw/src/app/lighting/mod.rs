//! Lighting state, 4-factor headlight ramping, single-pass scene painter,
//! fade-to-black transitions, and startup/charging/flywheel/handtest policies.

mod bar;
mod headlights;
#[cfg(feature = "mercury")]
mod mercury;
mod overlays;
#[cfg(feature = "pixel-stream")]
mod stream;

use lcm_core::{
    Display, DisplaySample, Headlight, Percent, Telemetry,
    anim::{Animator, BAR_PIXELS, Effect, fill_range},
    battery::BatterySoc,
    fader::{BrightnessTracker, HeadlightFader},
    imu::ImuFlags,
    prefs::Preferences,
};

use super::{Platform, charge::ChargeState, imu::ImuOrientation};
use crate::{menu::SettingSlot, power::IdleMode};

/// Headlight slew step per 20 ms tick (`2% / 20 ms` ≈ `100 %/s`).
const HEADLIGHT_RAMP_STEP: u8 = 2;
/// ALCM green/red toggle flash duration (`500 ms`).
const TOGGLE_FLASH_MS: u16 = 500;
/// Surfdado `< 10%` idle red flash interval (`10,000 ms`) & pulse width (`50 ms`).
const LOW_BATT_FLASH_INTERVAL_MS: u16 = 10_000;
const LOW_BATT_FLASH_WIDTH_MS: u16 = 50;
/// Battery percentage below which the status bar flashes red while idle.
const LOW_BATT_FLASH_THRESHOLD_PERCENT: u8 = 10;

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

// Transitional masks for bar.rs.
pub(super) const LIGHT_ROLL_NEG: u8 = ImuFlags::ROLL_NEGATIVE;
pub(super) const LIGHT_SAFE: u8 = LightingFlags::PARKED_DISPLAY;
pub(super) const LIGHT_ADVANCE_ANIM: u8 = LightingFlags::ADVANCE_ANIM;

/// Compact orientation and render decisions for one lighting frame.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LightingFlags(u8);

const _: () = assert!(core::mem::size_of::<LightingFlags>() == 1);

impl LightingFlags {
    const PARKED_DISPLAY: u8 = 1 << 3;
    const EXTERNAL_SHUTDOWN: u8 = 1 << 4;
    const COMM_FAULT: u8 = 1 << 5;
    const MENU_MARKER: u8 = 1 << 6;
    const ADVANCE_ANIM: u8 = 1 << 7;

    #[inline(always)]
    pub(super) const fn from_orientation(orientation: ImuOrientation) -> Self {
        Self(orientation.bits() & ImuOrientation::MASK)
    }

    #[inline(always)]
    const fn with(self, bit: u8, enabled: bool) -> Self {
        Self((self.0 & !bit) | if enabled { bit } else { 0 })
    }

    #[inline(always)]
    const fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }

    #[inline(always)]
    pub(super) const fn with_parked_display(self, enabled: bool) -> Self {
        self.with(Self::PARKED_DISPLAY, enabled)
    }

    #[inline(always)]
    pub(super) const fn with_external_shutdown(self, enabled: bool) -> Self {
        self.with(Self::EXTERNAL_SHUTDOWN, enabled)
    }

    #[inline(always)]
    pub(super) const fn with_comm_fault(self, enabled: bool) -> Self {
        self.with(Self::COMM_FAULT, enabled)
    }

    #[inline(always)]
    pub(super) const fn with_menu_marker(self, enabled: bool) -> Self {
        self.with(Self::MENU_MARKER, enabled)
    }

    #[inline(always)]
    pub(super) const fn with_advance_anim(self, enabled: bool) -> Self {
        self.with(Self::ADVANCE_ANIM, enabled)
    }

    #[inline(always)]
    pub(super) const fn is_lifted(self) -> bool {
        self.has(ImuFlags::LIFTED)
    }

    #[inline(always)]
    pub(super) const fn is_side_roll(self) -> bool {
        self.has(ImuFlags::SIDE_ROLL)
    }

    #[inline(always)]
    pub(super) const fn is_roll_negative(self) -> bool {
        self.has(ImuFlags::ROLL_NEGATIVE)
    }

    #[inline(always)]
    pub(super) const fn parked_display(self) -> bool {
        self.has(Self::PARKED_DISPLAY)
    }

    #[inline(always)]
    pub(super) const fn external_shutdown(self) -> bool {
        self.has(Self::EXTERNAL_SHUTDOWN)
    }

    #[inline(always)]
    pub(super) const fn comm_fault(self) -> bool {
        self.has(Self::COMM_FAULT)
    }

    #[inline(always)]
    pub(super) const fn menu_marker(self) -> bool {
        self.has(Self::MENU_MARKER)
    }

    #[inline(always)]
    pub(super) const fn advance_anim(self) -> bool {
        self.has(Self::ADVANCE_ANIM)
    }
}

/// Per-frame inputs needed to update headlights and status-bar pixels.
pub(super) struct LightingInput<'a> {
    pub(super) telemetry: Option<&'a DisplaySample>,
    pub(super) prefs: &'a Preferences,
    pub(super) mode: IdleMode,
    pub(super) active_slot: Option<SettingSlot>,
    pub(super) charge_state: ChargeState,
    pub(super) flags: LightingFlags,
    pub(super) phase: u8,
    pub(super) dt_ms: u16,
}

impl LightingInput<'_> {
    // Transitional accessor for bar.rs.
    #[inline(always)]
    const fn flag(&self, bit: u8) -> bool {
        match bit {
            LIGHT_ROLL_NEG => self.flags.is_roll_negative(),
            LIGHT_SAFE => self.flags.parked_display(),
            LIGHT_ADVANCE_ANIM => self.flags.advance_anim(),
            _ => self.flags.has(bit),
        }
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
    // Keep the timers and brightness fields in range of short Thumb loads.
    #[cfg(feature = "mercury")]
    pub(super) mercury: mercury::Mercury,
    animator: Animator,
    fader: HeadlightFader<HEADLIGHT_RAMP_STEP>,
    pixels: [[u8; 3]; BAR_PIXELS],
    #[cfg(feature = "pixel-stream")]
    pub(super) stream: stream::PixelStream,
}

impl Lighting {
    pub(super) fn new() -> Self {
        Self {
            fader: HeadlightFader::new(Headlight::OFF),
            display: Display::default(),
            animator: Animator::new(),
            brightness: BrightnessTracker::new(),
            battery: BatterySoc::UNKNOWN,
            #[cfg(feature = "mercury")]
            mercury: mercury::Mercury::default(),
            boot_ms_elapsed: 0,
            toggle_flash_ms: 0,
            low_batt_timer_ms: 0,
            battery_polls_left: 0,
            toggle_flash_enabled: false,
            preview_effect: None,
            preview_hue: None,
            pixels: Default::default(),
            #[cfg(feature = "pixel-stream")]
            stream: stream::PixelStream::default(),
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

    /// Advance headlight 4-factor fader (call at 20 ms cadence or per step).
    #[inline(never)]
    pub(super) fn update_headlights<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        platform.set_headlights(self.headlight_output(input));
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

    /// Render a single frame for isolated lighting tests and host previews.
    #[cfg(test)]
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

        #[cfg(feature = "mercury")]
        let reminder = self.mercury.begin_frame();
        let (span, style) = if let Some(t) = input.telemetry {
            // Ingest observes direction before publishing the display sample.
            debug_assert!(self.display.direction().is_some());
            let status_pct = self
                .brightness
                .effective_status(input.prefs.status_brightness);
            let status_intensity = lcm_core::anim::scale_pct_to_u8(status_pct);

            let is_low_batt = self
                .battery
                .percent()
                .is_some_and(|p| p.get() < LOW_BATT_FLASH_THRESHOLD_PERCENT);
            if input.flags.parked_display() && is_low_batt {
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
                self.render_base_or_advance(
                    t,
                    input,
                    style,
                    advance_after,
                    #[cfg(feature = "mercury")]
                    reminder,
                ),
                style,
            )
        } else {
            self.clear_previews();
            let kind = if input.flags.external_shutdown() {
                Some(OverlayKind::ExtShutdown)
            } else if input.flags.comm_fault() {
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

    #[cfg(test)]
    pub(super) const fn effective_headlight(&self, saved: Percent, safe: bool) -> Percent {
        self.brightness.effective_headlight(saved, safe)
    }

    #[cfg(test)]
    pub(super) const fn effective_status(&self, saved: Percent) -> Percent {
        self.brightness.effective_status(saved)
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
