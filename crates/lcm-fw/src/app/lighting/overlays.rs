//! Status bar overlays.

use lcm_core::{
    Display, DisplaySample, Source,
    anim::{Effect, fill_range, pixels_for_percent, rem_by_10, scale_u8, tri_wave},
    prefs::AnimSlot,
};

use super::{
    LIGHT_ADVANCE_ANIM, LIGHT_COMM_FAULT, LIGHT_EXT_SHUTDOWN, LIGHT_MENU_MARKER, Lighting,
    LightingInput, OverlayKind, Span, TOGGLE_FLASH_MS,
};
use crate::{menu::SettingSlot, power::IdleMode};

const SLOT_INTENSITY: u8 = 200;

impl Lighting {
    #[inline(always)]
    pub(super) fn classify_overlay(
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

    pub(super) fn render_overlay(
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
                        let count = pixels_for_percent(input.prefs.headlight_preset.percent());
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
}

const fn toggle_span(enabled: bool, intensity: u8) -> Option<Span> {
    Span::solid(if enabled {
        [0, intensity, 0]
    } else {
        [intensity, 0, 0]
    })
}
