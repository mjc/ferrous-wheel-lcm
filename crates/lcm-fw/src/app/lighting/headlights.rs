//! Headlight output and fader updates.

use lcm_core::{
    Headlight, HeadlightDir,
    fader::{HeadlightFader, HeadlightMode},
};

use super::{Lighting, LightingInput};
use crate::{menu::SettingSlot, power::IdleMode};

impl Lighting {
    #[inline(always)]
    pub(super) fn headlight_output(&mut self, input: &LightingInput<'_>) -> Headlight {
        if let (Some(t), Some(display_dir)) = (input.telemetry, self.display.direction()) {
            let preview_hl = input.active_slot == Some(SettingSlot::Brightness);
            let enabled = input.prefs.enable_headlights();
            let safe = input.flags.parked_display();
            let mode = input.mode;
            let percent = self
                .brightness
                .effective_headlight(input.prefs.headlight_brightness, safe);

            let headlight = if preview_hl {
                Headlight::forward(percent)
            } else if !enabled
                || (safe && input.flags.is_lifted())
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

            let hl_mode = if input.flags.external_shutdown() || mode == IdleMode::ShuttingDown {
                HeadlightMode::ShuttingDown
            } else if preview_hl {
                HeadlightMode::Active
            } else if !enabled {
                HeadlightMode::Off
            } else if mode == IdleMode::Dozing || (safe && input.flags.is_side_roll()) {
                HeadlightMode::Dozing
            } else if safe && mode == IdleMode::Parked {
                HeadlightMode::IdleDim
            } else {
                HeadlightMode::Active
            };
            self.fader.tick_mode(headlight, hl_mode)
        } else {
            self.fader = HeadlightFader::new(Headlight::OFF);
            Headlight::OFF
        }
    }
}
