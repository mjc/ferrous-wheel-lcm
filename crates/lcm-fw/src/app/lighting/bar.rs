//! Status bar base scenes and animation.

use lcm_core::{
    Display, DisplaySample, Motion, Percent,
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
pub(super) const BOOT_ANIM_MS: u16 = 4_000;
const LOCK_BREATHE_INTENSITY: u8 = 96;
/// Minimum red intensity for `CriticalBattery` pulse so 0% never goes black.
const CRITICAL_MIN_INTENSITY: u8 = 64;

// Indicators replace the local effect, even when a higher-priority overlay covers them.
enum Indicator {
    Charging,
    Flywheel,
    Duty(Percent),
    Critical,
    LowBattery,
}

// Only animations keep advancing behind an overlay.
enum BaseScene {
    Fade,
    Pads {
        scale: u8,
        hue: u8,
    },
    Battery,
    Animation {
        effect: Effect,
        hue: u8,
        intensity: u8,
        flip: bool,
    },
}

// A live source can take the bar only after previews, overlays and Off
// have been ruled out. A covered effect stays local to keep its time.
enum EffectSource {
    Local(Effect),
    #[cfg(feature = "pixel-stream")]
    Stream,
    #[cfg(feature = "mercury")]
    Mercury,
}

impl Lighting {
    #[inline(always)]
    fn effect_source(
        &self,
        input: &LightingInput<'_>,
        slot: AnimSlot,
        style: BarStyle,
        #[cfg(feature = "mercury")] riding: bool,
    ) -> EffectSource {
        let selected = input.prefs.animation(slot);

        if self.preview_hue.is_some() {
            return EffectSource::Local(if selected.uses_personal_hue() {
                selected
            } else {
                Effect::Solid
            });
        }
        if style.overlay.is_some() || selected == Effect::Off {
            return EffectSource::Local(selected);
        }
        #[cfg(feature = "pixel-stream")]
        if matches!(slot, AnimSlot::Idle | AnimSlot::Ride | AnimSlot::Doze) && self.stream.active()
        {
            return EffectSource::Stream;
        }
        #[cfg(feature = "mercury")]
        if slot == AnimSlot::Ride && riding {
            return EffectSource::Mercury;
        }
        EffectSource::Local(selected)
    }

    fn charging_bar(&self, input: &LightingInput<'_>, status_intensity: u8) -> Option<Span> {
        let intensity = status_intensity.max(128);
        if input.charge_state == ChargeState::Full {
            return Span::solid([
                scale_u8(50, intensity),
                scale_u8(150, intensity),
                scale_u8(50, intensity),
            ]);
        }
        let pulse = pulse_half(intensity, input.phase);
        // An unknown charge level must not appear as a low battery.
        let Some(soc) = self.battery.percent() else {
            return Span::bar(1, [pulse; 3]);
        };
        let color = match soc.get() {
            ..20 => [pulse, 0, 0],
            20..50 => [pulse, pulse >> 1, 0],
            _ => [0, pulse, 0],
        };
        Span::bar(ceil_div_by_10(soc.get()).max(1), color)
    }

    // Each call site supplies a known indicator. Inlining keeps the priority
    // checks and removes the second dispatch on Cortex-M0.
    #[inline(always)]
    fn paint_indicator(
        &mut self,
        scene: Indicator,
        input: &LightingInput<'_>,
        style: BarStyle,
        advance_after: bool,
    ) -> Option<Span> {
        if style.overlay.is_some() {
            return None;
        }
        let status_intensity = style.intensity;
        match scene {
            Indicator::Charging => self.charging_bar(input, status_intensity),
            Indicator::Flywheel => {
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
                None
            }
            Indicator::Duty(duty) => {
                Display::paint_duty_bar(
                    duty,
                    input.prefs.duty_alert_pct,
                    status_intensity,
                    &mut self.pixels,
                );
                None
            }
            Indicator::Critical => {
                let intensity = status_intensity.max(CRITICAL_MIN_INTENSITY);
                let pulse = scale_u8(intensity, 26 + scale_u8(229, tri_wave(input.phase)));
                Span::solid([pulse, 0, 0])
            }
            Indicator::LowBattery => Span::solid([255, 20, 20]),
        }
    }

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
        let riding = matches!(t.motion, Motion::Riding { .. });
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
            self.boot_ms_remaining = 0;
        }
        // An overlay ends boot, but the covered animation still advances this frame.
        let boot_active = self.boot_ms_remaining != 0;
        if overlay_active {
            self.boot_ms_remaining = 0;
        }

        if input.charge_state != ChargeState::None && !has_preview {
            return self.paint_indicator(Indicator::Charging, input, style, advance_after);
        }
        if flywheel {
            return self.paint_indicator(Indicator::Flywheel, input, style, advance_after);
        }
        if input.prefs.enable_duty_alerts()
            && let Some(duty) =
                Display::high_duty_override(t.motion, Some(input.prefs.duty_alert_pct))
        {
            return self.paint_indicator(Indicator::Duty(duty), input, style, advance_after);
        }
        if self.battery.alert() == BatteryAlert::Critical {
            self.boot_ms_remaining = 0;
            return self.paint_indicator(Indicator::Critical, input, style, advance_after);
        }
        if self.low_batt_timer_ms >= LOW_BATT_FLASH_INTERVAL_MS {
            return self.paint_indicator(Indicator::LowBattery, input, style, advance_after);
        }

        let hue = self.preview_hue.unwrap_or(input.prefs.personal_color_hue);
        let base = if locked {
            self.boot_ms_remaining = 0;
            BaseScene::Animation {
                effect: Effect::Breathe,
                hue: 0,
                intensity: LOCK_BREATHE_INTENSITY,
                flip: false,
            }
        } else if !t.pads.is_clear()
            && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
        {
            self.boot_ms_remaining = 0;
            BaseScene::Pads { scale, hue }
        } else if !has_preview && !input.prefs.enable_status_leds() {
            self.boot_ms_remaining = 0;
            BaseScene::Fade
        } else {
            let effect = if let Some(preview) = self.preview_effect {
                self.boot_ms_remaining = 0;
                preview
            } else {
                self.boot_ms_remaining = self.boot_ms_remaining.saturating_sub(input.dt_ms);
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
                match self.effect_source(
                    input,
                    slot,
                    style,
                    #[cfg(feature = "mercury")]
                    riding,
                ) {
                    EffectSource::Local(effect) => effect,
                    #[cfg(feature = "pixel-stream")]
                    EffectSource::Stream => {
                        self.stream.paint(status_intensity, &mut self.pixels);
                        return None;
                    }
                    #[cfg(feature = "mercury")]
                    EffectSource::Mercury => {
                        return self.mercury.paint(
                            reminder,
                            status_intensity,
                            self.battery.percent(),
                            &mut self.pixels,
                        );
                    }
                }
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
        self.paint_local(base, t, input, style, advance_after)
    }

    #[inline(always)]
    fn paint_local(
        &mut self,
        base: BaseScene,
        t: &DisplaySample,
        input: &LightingInput<'_>,
        style: BarStyle,
        advance_after: bool,
    ) -> Option<Span> {
        let status_intensity = style.intensity;
        let overlay_active = style.overlay.is_some();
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
            BaseScene::Pads { scale, hue } => {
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
