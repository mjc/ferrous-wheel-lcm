//! Status bar base scenes and animation.

use lcm_core::{
    Display, DisplaySample, Motion,
    anim::{
        Direction, Effect, RenderOptions, StepOrder, decay_pixels, fill_range, hsv_to_rgb,
        pixels_for_percent, pulse_half, scale_u8, tri_wave,
    },
    battery::BatteryAlert,
    prefs::AnimSlot,
};

use super::{BarStyle, LOW_BATT_FLASH_INTERVAL_MS, Lighting, LightingInput, Span};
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
        step: StepOrder,
        #[cfg(feature = "mercury")] reminder: super::mercury::Reminder,
    ) -> Option<Span> {
        let status_intensity = style.intensity;
        let overlay_active = style.overlay.is_some();
        let has_preview = self.retain_valid_previews(t, input);
        let boot_active = self.update_boot_lifetime(input, overlay_active);

        if input.charge_state != ChargeState::None && !has_preview {
            return if overlay_active {
                None
            } else {
                self.render_charge(input, status_intensity.max(128))
            };
        }
        if t.is_flywheel() {
            if !overlay_active {
                self.animator.render_flywheel_with_step(
                    status_intensity.max(64),
                    step,
                    &mut self.pixels,
                );
            }
            return None;
        }

        let duty_alarm = input.prefs.duty_alert_pct;
        if input.prefs.enable_duty_alerts()
            && let Some(duty) = Display::high_duty_override(t.motion, Some(duty_alarm))
        {
            if !overlay_active {
                Display::paint_duty_bar(duty, duty_alarm, status_intensity, &mut self.pixels);
            }
            return None;
        }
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
        if is_disabled_refloat(t) {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            let options = RenderOptions::new(step, Direction::Normal);
            self.animator.render_effect_with_step(
                Effect::Breathe,
                0,
                LOCK_BREATHE_INTENSITY,
                options,
                (!overlay_active).then_some(&mut self.pixels),
            );
            return None;
        }
        if !t.pads.is_clear()
            && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
        {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            if overlay_active {
                return None;
            }
            let hue = self.preview_hue.unwrap_or(input.prefs.personal_color_hue);
            let custom = (hue != 0).then(|| hsv_to_rgb(hue, status_intensity));
            if let Some(footpads) = Display::footpad_bar(t, scale, status_intensity, custom) {
                footpads.paint(&mut self.pixels);
                return None;
            }
            return self.render_battery(t, status_intensity);
        }
        if !has_preview && !input.prefs.enable_status_leds() {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            if !overlay_active {
                decay_pixels(&mut self.pixels);
            }
            return None;
        }

        self.render_selected_effect(
            t,
            input,
            style,
            step,
            boot_active,
            #[cfg(feature = "mercury")]
            reminder,
        )
    }

    fn retain_valid_previews(&mut self, t: &DisplaySample, input: &LightingInput<'_>) -> bool {
        if let Motion::Parked { .. } = t.motion
            && !t.is_flywheel()
            && t.fault.is_none()
            && !is_disabled_refloat(t)
            && input.active_slot.is_none()
            && input.mode < IdleMode::Dozing
        {
            return self.preview_effect.is_some() || self.preview_hue.is_some();
        }
        self.clear_previews();
        false
    }

    fn update_boot_lifetime(&mut self, input: &LightingInput<'_>, overlay_active: bool) -> bool {
        let parked = input.flags.parked_display();
        if !parked || input.active_slot.is_some() || input.charge_state != ChargeState::None {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
        }
        // An overlay cancels future boot frames. This frame can still advance the hidden effect.
        let boot_active = self.boot_ms_elapsed < BOOT_ANIM_MS && parked;
        if overlay_active {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
        }
        boot_active
    }

    fn render_charge(&self, input: &LightingInput<'_>, intensity: u8) -> Option<Span> {
        if input.charge_state == ChargeState::Full {
            return Span::solid([
                scale_u8(50, intensity),
                scale_u8(150, intensity),
                scale_u8(50, intensity),
            ]);
        }

        let pulse = pulse_half(intensity, input.phase);
        let (count, rgb) = match self.battery.percent() {
            Some(pct) => {
                let rgb = match pct.get() {
                    ..20 => [pulse, 0, 0],
                    20..50 => [pulse, pulse >> 1, 0],
                    _ => [0, pulse, 0],
                };
                (pixels_for_percent(pct).max(1), rgb)
            }
            // Unknown SoC pulses white.
            None => (1, [pulse, pulse, pulse]),
        };
        Span::bar(count, rgb)
    }

    fn animation_slot(&mut self, input: &LightingInput<'_>, boot_active: bool) -> AnimSlot {
        if boot_active {
            self.boot_ms_elapsed = self.boot_ms_elapsed.saturating_add(input.dt_ms);
        }
        if input.mode == IdleMode::Dozing {
            AnimSlot::Doze
        } else if input.mode >= IdleMode::ShuttingDown {
            AnimSlot::Shutdown
        } else if boot_active {
            AnimSlot::Boot
        } else if input.flags.parked_display() {
            AnimSlot::Idle
        } else {
            AnimSlot::Ride
        }
    }

    fn render_selected_effect(
        &mut self,
        t: &DisplaySample,
        input: &LightingInput<'_>,
        style: BarStyle,
        step: StepOrder,
        boot_active: bool,
        #[cfg(feature = "mercury")] reminder: super::mercury::Reminder,
    ) -> Option<Span> {
        let status_intensity = style.intensity;
        let overlay_active = style.overlay.is_some();
        let effect = if let Some(preview) = self.preview_effect {
            self.boot_ms_elapsed = BOOT_ANIM_MS;
            preview
        } else {
            let slot = self.animation_slot(input, boot_active);
            let selected = input.prefs.animation(slot);
            if self.preview_hue.is_some() {
                if (Effect::HUE_PREVIEW_MASK >> selected.id()) & 1 == 0 {
                    Effect::Solid
                } else {
                    selected
                }
            } else {
                #[cfg(any(feature = "pixel-stream", feature = "mercury"))]
                let can_replace = !overlay_active && selected != Effect::Off;
                #[cfg(feature = "pixel-stream")]
                if can_replace
                    && let AnimSlot::Idle | AnimSlot::Ride | AnimSlot::Doze = slot
                    && self.stream.active()
                {
                    self.stream.paint(status_intensity, &mut self.pixels);
                    return None;
                }
                #[cfg(feature = "mercury")]
                if can_replace
                    && slot == AnimSlot::Ride
                    && let Motion::Riding { .. } = t.motion
                {
                    return self.mercury.paint(
                        reminder,
                        status_intensity,
                        self.battery.percent(),
                        &mut self.pixels,
                    );
                }
                selected
            }
        };
        match effect {
            // Existing boards store Breathe in the default doze slot.
            // Keep the marker independent of the rider's personal hue.
            Effect::Breathe if input.mode == IdleMode::Dozing => {
                fill_range(&mut self.pixels, 4, 6, [status_intensity.min(8); 3]);
            }
            Effect::Battery if !overlay_active => return self.render_battery(t, status_intensity),
            Effect::Off if !overlay_active => decay_pixels(&mut self.pixels),
            Effect::Battery | Effect::Off => {}
            effect => {
                let hue = self.preview_hue.unwrap_or(input.prefs.personal_color_hue);
                let direction = Direction::from_flip(input.flags.is_roll_negative());
                let options = RenderOptions::new(step, direction);
                self.animator.render_effect_with_step(
                    effect,
                    hue,
                    status_intensity,
                    options,
                    (!overlay_active).then_some(&mut self.pixels),
                );
            }
        }
        None
    }

    fn render_battery(&mut self, t: &DisplaySample, intensity: u8) -> Option<Span> {
        if let Some(soc) = self.battery.percent() {
            Display::paint_battery_bar(soc, t, intensity, true, &mut self.pixels);
            None
        } else {
            Span::bar(0, [0; 3])
        }
    }
}
