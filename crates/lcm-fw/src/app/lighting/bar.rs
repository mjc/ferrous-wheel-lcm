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

// A covered animation still advances. Other base scenes can skip painting.
enum BaseScene {
    Fade,
    Pads(u8),
    Battery,
    Animation {
        effect: Effect,
        hue: u8,
        intensity: u8,
        flip: bool,
    },
}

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
        let locked = is_disabled_refloat(t);
        let flywheel = t.is_flywheel();
        if riding
            || flywheel
            || t.fault.is_some()
            || locked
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
                        (ceil_div_by_10(bounded).max(1), rgb)
                    }
                    // Unknown SoC (e.g. out-of-range VESC battery_level) must not fake <20% red.
                    None => (1, [pulse, pulse, pulse]),
                };
                Span::bar(count, rgb)
            };
        }
        if flywheel {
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

        if input.prefs.enable_duty_alerts()
            && let Some(duty) =
                Display::high_duty_override(t.motion, Some(input.prefs.duty_alert_pct))
        {
            if !overlay_active {
                Display::paint_duty_bar(
                    duty,
                    input.prefs.duty_alert_pct,
                    status_intensity,
                    &mut self.pixels,
                );
            }
            return None;
        }
        let hue = self.preview_hue.unwrap_or(input.prefs.personal_color_hue);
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
        let base = if locked {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            BaseScene::Animation {
                effect: Effect::Breathe,
                hue: 0,
                intensity: LOCK_BREATHE_INTENSITY,
                flip: false,
            }
        } else if !t.pads.is_clear()
            && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
        {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            BaseScene::Pads(scale)
        } else if !has_preview && !input.prefs.enable_status_leds() {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            BaseScene::Fade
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
                if self.preview_hue.is_some() {
                    if (Effect::HUE_PREVIEW_MASK >> selected.id()) & 1 == 0 {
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
                Effect::Battery => BaseScene::Battery,
                Effect::Off => BaseScene::Fade,
                effect => BaseScene::Animation {
                    effect,
                    hue,
                    intensity: status_intensity,
                    flip: input.flag(LIGHT_ROLL_NEG),
                },
            }
        };
        match base {
            BaseScene::Animation {
                effect,
                hue,
                intensity,
                flip,
            } => {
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

            _ if overlay_active => return None,
            BaseScene::Fade => {
                decay_pixels(&mut self.pixels);
                return None;
            }
            BaseScene::Pads(scale) => {
                let pad_rgb = (hue != 0).then(|| hsv_to_rgb(hue, status_intensity));
                if Display::paint_footpad_bar(t, scale, status_intensity, pad_rgb, &mut self.pixels)
                {
                    return None;
                }
            }
            BaseScene::Battery => {}
        }
        if let Some(soc) = self.battery.percent() {
            Display::paint_battery_bar(soc, t, status_intensity, true, &mut self.pixels);
            None
        } else {
            Span::bar(0, [0; 3])
        }
    }
}
