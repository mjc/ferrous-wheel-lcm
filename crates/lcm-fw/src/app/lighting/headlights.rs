//! Headlight output and fader updates.

use lcm_core::{
    Headlight, HeadlightDir,
    fader::{HeadlightFader, HeadlightMode},
};

use super::{
    LIGHT_EXT_SHUTDOWN, LIGHT_IMU_LIFTED, LIGHT_IMU_ROLLED, LIGHT_SAFE, Lighting, LightingInput,
};
use crate::{menu::SettingSlot, power::IdleMode};

impl Lighting {
    #[inline(always)]
    pub(super) fn headlight_output(&mut self, input: &LightingInput<'_>) -> Headlight {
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
        }
    }
}
