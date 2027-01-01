//! Status bar base scenes and animation.

use lcm_core::{
    Display, DisplaySample, Motion,
    anim::{Effect, ceil_div_by_10, decay_pixels, hsv_to_rgb, pulse_half, scale_u8, tri_wave},
    battery::BatteryAlert,
    prefs::AnimSlot,
};

use super::{
    BarStyle, LIGHT_ADVANCE_ANIM, LIGHT_ROLL_NEG, LIGHT_SAFE, LOW_BATT_FLASH_INTERVAL_MS, Lighting,
    LightingInput, Span,
};
use crate::{
    app::{charge::ChargeState, telemetry::is_disabled_refloat},
    power::IdleMode,
};

/// Boot animation duration (`4,000 ms`, Surfdado/ALCM parity).
const BOOT_ANIM_MS: u16 = 4_000;
const LOCK_BREATHE_INTENSITY: u8 = 96;
/// Minimum red intensity for `CriticalBattery` pulse so 0% never goes black.
const CRITICAL_MIN_INTENSITY: u8 = 64;

impl Lighting {
    #[inline(always)]
    pub(super) fn render_base_or_advance(
        &mut self,
        t: &DisplaySample,
        input: &LightingInput<'_>,
        style: BarStyle,
        advance_after: bool,
        #[cfg(feature = "mercury")] reminder: super::mercury::Reminder,
    ) -> Option<Span> {
        let status_intensity = style.intensity;
        let overlay_active = style.overlay.is_some();
        let riding = match t.motion {
            Motion::Riding { .. } => true,
            Motion::Parked { .. } => false,
        };
        if riding
            || t.is_flywheel()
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
                let effect = if let Some(preview) = self.preview_effect {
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
                    let mut selected = input.prefs.animation(slot);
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
                    if self.preview_hue.is_some() {
                        if (HUE_EFFECTS_MASK >> selected.id()) & 1 == 0 {
                            selected = Effect::Solid;
                        }
                    } else {
                        #[cfg(any(feature = "pixel-stream", feature = "mercury"))]
                        if !overlay_active && selected != Effect::Off {
                            #[cfg(feature = "pixel-stream")]
                            if matches!(slot, AnimSlot::Idle | AnimSlot::Ride | AnimSlot::Doze)
                                && self.stream.active()
                            {
                                self.stream.paint(status_intensity, &mut self.pixels);
                                return None;
                            }
                            #[cfg(feature = "mercury")]
                            if riding && slot == AnimSlot::Ride {
                                return self.mercury.paint(
                                    reminder,
                                    status_intensity,
                                    self.battery.percent(),
                                    &mut self.pixels,
                                );
                            }
                        }
                    }
                    selected
                };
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
}
