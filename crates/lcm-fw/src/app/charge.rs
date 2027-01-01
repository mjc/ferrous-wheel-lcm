//! Charging and pack-voltage state.

use lcm_core::{DisplaySample, RefloatState, Source};

/// Dwell time at full charge (`>= 99%`) before transitioning to [`ChargeState::Full`].
const FULL_CHARGE_DWELL_MS: u16 = 2_000;
/// Interval between single-pip reminders while staying plugged in at full charge (1 hour).
pub(super) const FULL_CHARGE_REMINDER_SECS: u16 = 3_600;
const FULL_REMIND_TICKS_20MS: u8 = 50;
#[cfg(not(target_os = "none"))]
const FULL_REMIND_SUB_MS: u16 = 1_000;
/// Minimum smoothed pack-voltage drop (`1/64 dV`) from `doze_ref_q6` before
/// counting toward idle auto-shutdown (`192` = `3.0 dV` = `0.3 V`).
const VOLTAGE_DROP_THRESHOLD_Q6: u32 = 192;
/// Hysteresis recovery threshold (`64` = `1.0 dV` = `0.1 V`): clear sustained-drop
/// dwell once voltage recovers within `0.1 V` of `doze_ref_q6`.
const VOLTAGE_DROP_CLEAR_Q6: u32 = 64;
/// Raw pack-voltage step (`0.3 V`) above the dozing trough that identifies a
/// charger top-up pulse (live PintV pulses `+0.4..+0.5 V` every ~5 s) or slow
/// charger re-trigger cycle.
const CHARGER_RISE_STEP_DV: u16 = 3;
/// Consecutive telemetry polls (`~250 ms`) above `doze_min_dv + 0.3 V` required
/// to confirm a charger pulse/top-up while rejecting single-sample ADC glitches.
const CHARGER_RISE_CONSEC_POLLS: u8 = 3;
/// Consecutive telemetry polls (`~7 s`) below the drop threshold required before
/// permitting idle auto-shutdown (strictly longer than the ~5 s PintV top-up period).
const VOLTAGE_DROP_CONFIRM_POLLS: u8 = 80;

/// Universal pack-voltage drop gate preventing idle auto-shutdown while a charger
/// holds, raises, or periodically top-up pulses pack voltage (works on PintV, XRV,
/// GTV, ADV2, and custom packs without requiring a dedicated hardware charge-sense pin).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct VoltageDropWatch {
    avg_q6: u32,
    doze_ref_q6: u32,
    doze_min_dv: u16,
    rise_streak: u8,
    drop_dwell: u8,
}

const _: () = assert!(core::mem::size_of::<VoltageDropWatch>() == 12);

impl VoltageDropWatch {
    pub(super) const fn new() -> Self {
        Self {
            avg_q6: 0,
            doze_ref_q6: 0,
            doze_min_dv: 0,
            rise_streak: 0,
            drop_dwell: 0,
        }
    }

    /// Observe one fresh pack-voltage sample and return `true` when a sustained
    /// upward voltage step while dozing confirms a charger pulse or top-up cycle.
    pub(super) fn observe(&mut self, decivolts: u16, dozing: bool) -> bool {
        let dv = u32::from(decivolts);
        if self.avg_q6 == 0 {
            self.avg_q6 = dv << 6;
        } else {
            self.avg_q6 = self.avg_q6 - ((self.avg_q6 + 32) >> 6) + dv;
        }
        if !dozing || self.doze_ref_q6 == 0 {
            self.doze_ref_q6 = self.avg_q6;
            self.doze_min_dv = decivolts;
            self.rise_streak = 0;
            self.drop_dwell = 0;
            return false;
        }
        if decivolts < self.doze_min_dv {
            self.doze_min_dv = decivolts;
            self.rise_streak = 0;
        } else if decivolts >= self.doze_min_dv.saturating_add(CHARGER_RISE_STEP_DV) {
            self.rise_streak = self.rise_streak.saturating_add(1);
            if self.rise_streak >= CHARGER_RISE_CONSEC_POLLS {
                // Confirmed charger pulse or top-up: re-anchor to the current smoothed
                // level (clearing any stale CV peak) and reset the trough + drop dwell.
                self.doze_ref_q6 = self.avg_q6;
                self.doze_min_dv = decivolts;
                self.rise_streak = 0;
                self.drop_dwell = 0;
                return true;
            }
        } else {
            self.rise_streak = 0;
        }
        // Ratchet upward while dozing so charging up without PD2/Refloat::Charging
        // tracks the new peak and shuts down promptly after unplugging.
        self.doze_ref_q6 = self.doze_ref_q6.max(self.avg_q6);
        if self.avg_q6 + VOLTAGE_DROP_THRESHOLD_Q6 < self.doze_ref_q6 {
            if self.drop_dwell < VOLTAGE_DROP_CONFIRM_POLLS {
                self.drop_dwell += 1;
            }
        } else if self.avg_q6 + VOLTAGE_DROP_CLEAR_Q6 >= self.doze_ref_q6 {
            self.drop_dwell = 0;
        }
        false
    }

    pub(super) const fn has_dropped(&self) -> bool {
        self.drop_dwell >= VOLTAGE_DROP_CONFIRM_POLLS
    }
}

const _: () = {
    assert!(FULL_REMIND_TICKS_20MS == 50);
    assert!(FULL_CHARGE_REMINDER_SECS == 225 << 4);
};

/// Hardware + Refloat charging display state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChargeState {
    /// Not charging.
    #[default]
    None,
    /// Actively charging (Refloat `Charging` or ADV2 `PD2 < 2.5 V`).
    Charging,
    /// Charging complete (`>= 99%` VESC SoC for `>= 2 s` while charging).
    Full,
}

/// Tracks hardware (`PD2`) + Refloat charging state and full-charge dwell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ChargeTracker {
    full_dwell_ms: u16,
    full_remind_secs: u16,
    full_remind_ticks: u8,
    #[cfg(not(target_os = "none"))]
    full_remind_sub_ms: u16,
    state: ChargeState,
}

impl ChargeTracker {
    pub(super) const fn new() -> Self {
        Self {
            full_dwell_ms: 0,
            full_remind_secs: 0,
            full_remind_ticks: 0,
            #[cfg(not(target_os = "none"))]
            full_remind_sub_ms: 0,
            state: ChargeState::None,
        }
    }

    pub(super) const fn state(&self) -> ChargeState {
        self.state
    }

    /// Clear full-charge evidence when the SoC source expires while plugged in.
    pub(super) fn expire_full_soc(&mut self) {
        self.full_dwell_ms = 0;
        self.reset_reminder();
        if self.state == ChargeState::Full {
            self.state = ChargeState::Charging;
        }
    }

    fn reset_reminder(&mut self) {
        self.full_remind_ticks = 0;
        #[cfg(not(target_os = "none"))]
        {
            self.full_remind_sub_ms = 0;
        }
        self.full_remind_secs = 0;
    }

    fn tick_reminder_20ms(&mut self) {
        let ticks = self.full_remind_ticks + 1;
        if ticks >= FULL_REMIND_TICKS_20MS {
            self.full_remind_ticks = 0;
            self.full_remind_secs = self.full_remind_secs.saturating_add(1);
        } else {
            self.full_remind_ticks = ticks;
        }
    }

    #[cfg(not(target_os = "none"))]
    fn tick_reminder_ms(&mut self, dt_ms: u16) {
        let sub = u32::from(self.full_remind_sub_ms) + u32::from(dt_ms);
        let period = u32::from(FULL_REMIND_SUB_MS);
        let secs = u16::try_from(sub / period).unwrap_or(u16::MAX);
        self.full_remind_sub_ms = u16::try_from(sub % period).unwrap_or(0);
        self.full_remind_secs = self.full_remind_secs.saturating_add(secs);
    }

    pub(super) fn take_full_reminder(&mut self) -> bool {
        if self.state == ChargeState::Full && self.full_remind_secs >= FULL_CHARGE_REMINDER_SECS {
            self.full_remind_secs -= FULL_CHARGE_REMINDER_SECS;
            true
        } else {
            false
        }
    }

    #[inline(never)]
    pub(super) fn update_20ms(
        &mut self,
        telemetry: Option<&DisplaySample>,
        charger_present: bool,
        is_full_soc: bool,
    ) -> ChargeState {
        #[cfg(target_os = "none")]
        {
            self.update_inner(telemetry, charger_present, is_full_soc, 20)
        }
        #[cfg(not(target_os = "none"))]
        {
            self.update_inner(telemetry, charger_present, is_full_soc, 20, None)
        }
    }

    #[cfg(not(target_os = "none"))]
    pub(super) fn update(
        &mut self,
        telemetry: Option<&DisplaySample>,
        charger_present: bool,
        is_full_soc: bool,
        dt_ms: u16,
    ) -> ChargeState {
        self.update_inner(telemetry, charger_present, is_full_soc, dt_ms, Some(dt_ms))
    }

    #[inline(always)]
    fn update_inner(
        &mut self,
        telemetry: Option<&DisplaySample>,
        charger_present: bool,
        is_full_soc: bool,
        dt_ms: u16,
        #[cfg(not(target_os = "none"))] variable_ms: Option<u16>,
    ) -> ChargeState {
        let refloat_charging = match telemetry {
            Some(t) => match t.source {
                Source::Refloat {
                    state: RefloatState::Charging,
                    ..
                } => true,
                Source::Refloat { .. } | Source::Vesc => false,
            },
            None => false,
        };
        if !refloat_charging && !charger_present {
            self.full_dwell_ms = 0;
            self.reset_reminder();
            self.state = ChargeState::None;
            return ChargeState::None;
        }
        // Full survives brief SoC dips. Unplugging or stale SoC clears the latch.
        if self.state == ChargeState::Full {
            #[cfg(not(target_os = "none"))]
            if let Some(ms) = variable_ms {
                self.tick_reminder_ms(ms);
            } else {
                self.tick_reminder_20ms();
            }
            #[cfg(target_os = "none")]
            {
                self.tick_reminder_20ms();
            }
        } else {
            self.full_dwell_ms = if is_full_soc {
                self.full_dwell_ms.saturating_add(dt_ms)
            } else {
                0
            };
            self.state = if self.full_dwell_ms >= FULL_CHARGE_DWELL_MS {
                ChargeState::Full
            } else {
                ChargeState::Charging
            };
        }
        self.state
    }
}

#[cfg(test)]
mod tests;
