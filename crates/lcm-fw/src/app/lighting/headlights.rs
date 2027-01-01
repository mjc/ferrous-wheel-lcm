//! Headlight output and fader updates.

use super::*;

impl Lighting {
    /// Advance headlight 4-factor fader (call at 20 ms cadence or per step).
    #[inline(never)]
    pub(in crate::app) fn update_headlights<P: Platform>(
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
}
