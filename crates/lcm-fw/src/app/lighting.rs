//! Lighting state, 4-factor headlight ramping, single-pass scene painter,
//! fade-to-black transitions, and startup/charging/flywheel/handtest policies.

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

    /// Advance headlight 4-factor fader (call at 20 ms cadence or per step).
    #[inline(never)]
    pub(super) fn update_headlights<P: Platform>(
        &mut self,
        platform: &mut P,
        input: &LightingInput<'_>,
    ) {
        let output =
            if let (Some(t), Some(display_dir)) = (input.telemetry, self.display.direction()) {
                let preview_hl = input.active_slot == Some(SettingSlot::Brightness);
                let enabled = input.prefs.enable_headlights();
                let safe = input.flag(LIGHT_SAFE);
                let mode = input.mode;
                let percent = self
                    .brightness
                    .effective_headlight(input.prefs.headlight_brightness, safe);

                let headlight = if preview_hl {
                    Headlight::forward(percent)
                } else if !enabled
                    || (safe && input.flag(LIGHT_IMU_LIFTED))
                    || (t.is_flywheel() && t.pads.is_clear())
                {
                    Headlight::OFF
                } else {
                    match display_dir {
                        HeadlightDir::Off => Headlight::OFF,
                        HeadlightDir::Forward => Headlight::forward(percent),
                        HeadlightDir::Reverse => Headlight::reverse(percent),
                    }
                };

                #[cfg(test)]
                {
                    self.fader_target = headlight;
                }
                let hl_mode = if input.flag(LIGHT_EXT_SHUTDOWN) || mode == IdleMode::ShuttingDown {
                    HeadlightMode::ShuttingDown
                } else if preview_hl {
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
                self.fader.tick_mode(headlight, hl_mode)
            } else {
                self.fader = HeadlightFader::new(Headlight::OFF);
                #[cfg(test)]
                {
                    self.fader_target = Headlight::OFF;
                }
                Headlight::OFF
            };
        platform.set_headlights(output);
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

    #[inline(always)]
    fn render_base_or_advance(
        &mut self,
        t: &DisplaySample,
        input: &LightingInput<'_>,
        style: BarStyle,
        advance_after: bool,
    ) -> Option<Span> {
        let status_intensity = style.intensity;
        let overlay_active = style.overlay.is_some();
        if match t.motion {
            Motion::Riding { .. } => true,
            Motion::Parked { .. } => false,
        } || t.is_flywheel()
            || t.fault.is_some()
            || is_disabled_refloat(t)
            || input.active_slot.is_some()
            || input.mode >= IdleMode::Dozing
        {
            self.clear_previews();
        }
        let has_preview = self.preview_effect.is_some() || self.preview_hue.is_some();
        if !input.flag(LIGHT_SAFE)
            || input.active_slot.is_some()
            || input.charge_state != ChargeState::None
        {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
        }
        let boot_active = self.boot_ms_elapsed < BOOT_ANIM_MS && input.flag(LIGHT_SAFE);
        if overlay_active {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
        }

        if input.charge_state != ChargeState::None && !has_preview {
            if overlay_active {
                return None;
            }
            let intensity = status_intensity.max(128);
            return if input.charge_state == ChargeState::Full {
                Span::solid([
                    scale_u8(50, intensity),
                    scale_u8(150, intensity),
                    scale_u8(50, intensity),
                ])
            } else {
                let pulse = pulse_half(intensity, input.phase);
                let (count, rgb) = match self.battery.percent() {
                    Some(pct) => {
                        let bounded = pct.get();
                        let rgb = if bounded < 20 {
                            [pulse, 0, 0]
                        } else if bounded < 50 {
                            [pulse, pulse >> 1, 0]
                        } else {
                            [0, pulse, 0]
                        };
                        (ceil_div_by_10(bounded), rgb)
                    }
                    // Unknown SoC (e.g. out-of-range VESC battery_level) must not fake <20% red.
                    None => (1, [pulse, pulse, pulse]),
                };
                Span::bar(count, rgb)
            };
        }
        if t.is_flywheel() {
            if !overlay_active {
                #[cfg(not(target_os = "none"))]
                if advance_after {
                    self.animator
                        .render_flywheel(status_intensity.max(64), &mut self.pixels);
                    return None;
                }
                let _ = advance_after;
                self.animator.render_flywheel_paced(
                    status_intensity.max(64),
                    input.flag(LIGHT_ADVANCE_ANIM),
                    &mut self.pixels,
                );
            }
            return None;
        }

        let duty_alarm = input
            .prefs
            .enable_duty_alerts()
            .then_some(input.prefs.duty_alert_pct);
        let high_duty = Display::high_duty_override(t.motion, duty_alarm);
        let mut draw_off = false;
        let mut pad_scale = None;
        let hue = self.preview_hue.unwrap_or(input.prefs.personal_color_hue);
        if high_duty.is_none() {
            if self.battery.alert() == BatteryAlert::Critical {
                self.boot_ms_elapsed = BOOT_ANIM_MS;
                if overlay_active {
                    return None;
                }
                let intensity = status_intensity.max(CRITICAL_MIN_INTENSITY);
                let pulse = scale_u8(intensity, 26 + scale_u8(229, tri_wave(input.phase)));
                return Span::solid([pulse, 0, 0]);
            }
            if self.low_batt_timer_ms >= LOW_BATT_FLASH_INTERVAL_MS {
                return if overlay_active {
                    None
                } else {
                    Span::solid([255, 20, 20])
                };
            }
            let effect_params = if is_disabled_refloat(t) {
                self.boot_ms_elapsed = BOOT_ANIM_MS;
                Some((Effect::Breathe, 0, LOCK_BREATHE_INTENSITY, false))
            } else if !t.pads.is_clear()
                && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
            {
                self.boot_ms_elapsed = BOOT_ANIM_MS;
                pad_scale = Some(scale);
                None
            } else if !has_preview && !input.prefs.enable_status_leds() {
                self.boot_ms_elapsed = BOOT_ANIM_MS;
                draw_off = true;
                None
            } else {
                let mut effect = if let Some(preview) = self.preview_effect {
                    self.boot_ms_elapsed = BOOT_ANIM_MS;
                    preview
                } else {
                    if boot_active {
                        self.boot_ms_elapsed = self.boot_ms_elapsed.saturating_add(input.dt_ms);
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
                    input.prefs.animation(slot)
                };
                // Effects that read `personal_color_hue` (bits 1,3,6,7,8,9,10,12,13,14,19,20).
                const HUE_EFFECTS_MASK: u32 = (1 << 1)
                    | (1 << 3)
                    | (1 << 6)
                    | (1 << 7)
                    | (1 << 8)
                    | (1 << 9)
                    | (1 << 10)
                    | (1 << 12)
                    | (1 << 13)
                    | (1 << 14)
                    | (1 << 19)
                    | (1 << 20);
                if self.preview_hue.is_some()
                    && self.preview_effect.is_none()
                    && ((HUE_EFFECTS_MASK >> effect.id()) & 1 == 0)
                {
                    effect = Effect::Solid;
                }
                match effect {
                    Effect::Battery => None,
                    Effect::Off => {
                        draw_off = true;
                        None
                    }
                    effect => Some((effect, hue, status_intensity, input.flag(LIGHT_ROLL_NEG))),
                }
            };
            if let Some((effect, hue, intensity, flip)) = effect_params {
                #[cfg(not(target_os = "none"))]
                if advance_after {
                    self.animator.render_or_advance_oriented(
                        effect,
                        hue,
                        intensity,
                        flip,
                        !overlay_active,
                        &mut self.pixels,
                    );
                    return None;
                }
                let _ = advance_after;
                let anim_flags = if flip { lcm_core::anim::ANIM_FLIP } else { 0 }
                    | if input.flag(LIGHT_ADVANCE_ANIM) {
                        lcm_core::anim::ANIM_ADVANCE_BEFORE
                    } else {
                        0
                    };
                self.animator.render_or_advance_paced(
                    effect,
                    hue,
                    intensity,
                    anim_flags,
                    !overlay_active,
                    &mut self.pixels,
                );
                return None;
            }
        }

        if overlay_active {
            return None;
        }
        if draw_off {
            decay_pixels(&mut self.pixels);
            return None;
        }
        if let (Some(duty), Some(threshold)) = (high_duty, duty_alarm) {
            Display::paint_duty_bar(duty, threshold, status_intensity, &mut self.pixels);
            return None;
        }
        if let Some(scale) = pad_scale {
            let pad_rgb = (hue != 0).then(|| hsv_to_rgb(hue, status_intensity));
            if Display::paint_footpad_bar(t, scale, status_intensity, pad_rgb, &mut self.pixels) {
                return None;
            }
        }
        if let Some(soc) = self.battery.percent() {
            Display::paint_battery_bar(soc, t, status_intensity, true, &mut self.pixels);
            None
        } else {
            Span::bar(0, [0; 3])
        }
    }

    fn render_overlay(
        &mut self,
        kind: OverlayKind,
        input: &LightingInput<'_>,
        status_intensity: u8,
        advance_after: bool,
    ) -> Option<Span> {
        let t = input.telemetry;
        match kind {
            OverlayKind::ExtShutdown => Span::bar(10 - rem_by_10(input.phase >> 3), [255, 0, 0]),
            OverlayKind::ShutdownFlash => Span::solid([255, 0, 0]),
            OverlayKind::Menu => {
                let slot = input.active_slot?;
                if input.flag(LIGHT_MENU_MARKER) {
                    let end = slot.number();
                    fill_range(
                        &mut self.pixels,
                        end - 1,
                        end,
                        [0, SLOT_INTENSITY, SLOT_INTENSITY],
                    );
                    return None;
                }
                match slot {
                    SettingSlot::Brightness => {
                        let count = ceil_div_by_10(input.prefs.headlight_preset.percent().get());
                        Span::bar(count, [SLOT_INTENSITY; 3])
                    }
                    SettingSlot::BarLook => {
                        let effect = input.prefs.animation(AnimSlot::Idle);
                        if effect == Effect::Battery
                            && let (Some(soc), Some(t)) = (self.battery.percent(), t)
                        {
                            Display::paint_battery_bar(
                                soc,
                                t,
                                SLOT_INTENSITY,
                                true,
                                &mut self.pixels,
                            );
                        } else {
                            #[cfg(not(target_os = "none"))]
                            if advance_after {
                                self.animator.render_effect(
                                    effect,
                                    input.prefs.personal_color_hue,
                                    SLOT_INTENSITY,
                                    &mut self.pixels,
                                );
                                return None;
                            }
                            let _ = advance_after;
                            self.animator.render_effect_paced(
                                effect,
                                input.prefs.personal_color_hue,
                                SLOT_INTENSITY,
                                input.flag(LIGHT_ADVANCE_ANIM),
                                &mut self.pixels,
                            );
                        }
                        None
                    }
                    SettingSlot::DutyAlarm => {
                        Span::bar(7 + input.prefs.duty_alert_pct.stop_index(), [255, 0, 0])
                    }
                    SettingSlot::IdleTimeout => {
                        toggle_span(input.prefs.idle_timeout_enabled(), SLOT_INTENSITY)
                    }
                }
            }
            OverlayKind::ToggleFlash => {
                let intensity = vesc_math::scale_ratio_floor::<255, 500, 500>(u32::from(
                    self.toggle_flash_ms.min(TOGGLE_FLASH_MS),
                ))
                .to_le_bytes()[0];
                toggle_span(self.toggle_flash_enabled, intensity)
            }
            OverlayKind::Handtest => {
                let t = t?;
                self.animator.render_handtest_idle(
                    t.pads,
                    input.phase,
                    status_intensity.max(128),
                    &mut self.pixels,
                );
                None
            }
            OverlayKind::CommFault => {
                // Gentle slow breathing magenta (~0.16 Hz, never drops to black or strobes).
                let level = 16 + scale_u8(64, tri_wave(input.phase));
                Span::solid([level, 0, level])
            }
            OverlayKind::Fault => {
                let code = t?.fault?;
                let blink = (input.phase >> 5) & 1 == 0;
                Span::bar(code.get().min(10), [if blink { 255 } else { 63 }, 0, 0])
            }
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

const fn toggle_span(enabled: bool, intensity: u8) -> Option<Span> {
    Span::solid(if enabled {
        [0, intensity, 0]
    } else {
        [intensity, 0, 0]
    })
}

#[inline(always)]
#[cfg(test)]
pub(super) fn scale_pct_to_u8(percent: u8) -> u8 {
    match Percent::try_new(percent) {
        Some(percent) => lcm_core::anim::scale_pct_to_u8(percent),
        None => lcm_core::anim::scale_pct_to_u8(Percent::MAX),
    }
}
