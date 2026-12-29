//! Integer-only melody and duty-alert buzzer engine.
#![forbid(unsafe_code)]

use lcm_core::prefs::DutyAlertThreshold;

/// Tone patterns use MSB-first 16-tick bitmasks; a one bit drives the pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneId {
    /// Power-up acknowledgement.
    Startup,
    /// Short acknowledgement.
    Ack,
    /// Mute enabled confirmation.
    MuteOn,
    /// Mute disabled confirmation.
    MuteOff,
    /// Lock action inhibited.
    LockInhibited,
    /// Menu navigation tick.
    MenuTick,
    /// Menu selection confirmation.
    MenuConfirm,
    /// Factory reset warning melody.
    FactoryReset,
    /// Repeating fault warning.
    Fault,
    /// Shutdown warning melody.
    Shutdown,
    /// Duty-dependent alert.
    DutyWarn,
}

#[derive(Clone, Copy, Debug)]
struct Pattern {
    bits: u16,
    ticks: u8,
    critical: bool,
}

const fn pattern(id: ToneId) -> Pattern {
    match id {
        ToneId::Startup => Pattern {
            bits: 0b1110_1000_1110_0000,
            ticks: 16,
            critical: false,
        },
        ToneId::Ack => Pattern {
            bits: 0b1000_0000_0000_0000,
            ticks: 5,
            critical: false,
        },
        ToneId::MuteOn => Pattern {
            bits: 0b1111_0000_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::MuteOff => Pattern {
            bits: 0b1000_1111_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::LockInhibited => Pattern {
            bits: 0b1010_1010_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::MenuTick => Pattern {
            bits: 0b1000_0000_0000_0000,
            ticks: 3,
            critical: false,
        },
        ToneId::MenuConfirm => Pattern {
            bits: 0b1100_1111_0000_0000,
            ticks: 8,
            critical: false,
        },
        ToneId::FactoryReset => Pattern {
            bits: 0b1111_0011_1100_1111,
            ticks: 16,
            critical: true,
        },
        ToneId::Fault => Pattern {
            bits: 0b1111_0000_1111_0000,
            ticks: 16,
            critical: true,
        },
        ToneId::Shutdown => Pattern {
            bits: 0b1111_1100_1111_1100,
            ticks: 16,
            critical: true,
        },
        ToneId::DutyWarn => Pattern {
            bits: 0b1000_0000_0000_0000,
            ticks: 16,
            critical: false,
        },
    }
}

/// Stateful tone player and duty-warning cadence generator.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuzzerEngine {
    active: Option<ActiveTone>,
    duty_phase: u8,
}

#[derive(Clone, Copy, Debug)]
struct ActiveTone {
    id: ToneId,
    tick: u8,
}

impl BuzzerEngine {
    /// Create a silent engine.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: None,
            duty_phase: 0,
        }
    }

    /// Advance one ~76 ms tick and return whether the active buzzer pin is high.
    /// Fault, shutdown, and factory-reset signals override mute. All other melodies
    /// are muted when requested. Duty warning cadence uses thresholds only.
    pub fn step(
        &mut self,
        duty: u8,
        duty_alert_pct: DutyAlertThreshold,
        fault_active: bool,
        muted: bool,
        trigger: Option<ToneId>,
    ) -> bool {
        if fault_active {
            let already_fault = match self.active {
                Some(ActiveTone {
                    id: ToneId::Fault, ..
                }) => true,
                Some(_) | None => false,
            };
            if !already_fault {
                self.active = Some(ActiveTone {
                    id: ToneId::Fault,
                    tick: 0,
                });
            }
        } else {
            if let Some(ActiveTone {
                id: ToneId::Fault, ..
            }) = self.active
            {
                self.active = None;
            }
            if let Some(id) = trigger {
                self.active = Some(ActiveTone { id, tick: 0 });
            }
        }

        // Critical active tones (Fault, Shutdown, FactoryReset) always take priority over
        // muteable duty alerts so a muted high duty never silences a critical warning.
        let mut active_on = false;
        let mut active_critical = false;
        if let Some(active) = self.active {
            let p = pattern(active.id);
            active_critical = p.critical;
            let enabled = p.critical || !muted;
            active_on = enabled && (p.bits & (1_u16 << (15 - active.tick)) != 0);
            let next = active.tick.saturating_add(1);
            self.active = if next >= p.ticks {
                None
            } else {
                Some(ActiveTone {
                    id: active.id,
                    tick: next,
                })
            };
        }
        if active_critical {
            return active_on;
        }

        if duty >= duty_alert_pct.get() {
            let pattern: u8 = if duty >= 98 {
                0b1111_1111
            } else if duty >= 96 {
                0b1111_1110
            } else if duty >= 93 {
                0b1110_1110
            } else if duty >= 90 {
                0b1010_1100
            } else if duty >= 87 {
                0b1010_0000
            } else {
                0b1000_0000
            };
            let bit = 1_u8 << (7 - (self.duty_phase & 0x07));
            self.duty_phase = self.duty_phase.wrapping_add(1) & 0x07;
            if !muted && (pattern & bit != 0) {
                return true;
            }
        }
        active_on
    }

    /// Cancel the current melody immediately.
    pub fn stop(&mut self) {
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patterns_play_msb_first_and_finish() {
        let mut b = BuzzerEngine::new();
        assert!(b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            false,
            Some(ToneId::MuteOn)
        ));
        assert!(b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            false,
            None
        ));
        assert!(b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            false,
            None
        ));
        assert!(b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            false,
            None
        ));
        for _ in 0..5 {
            let _ = b.step(
                0,
                DutyAlertThreshold::try_new(85).unwrap(),
                false,
                false,
                None,
            );
        }
        assert!(!b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            false,
            None
        ));
    }
    #[test]
    fn noncritical_tones_obey_mute_but_fault_overrides_it() {
        let mut b = BuzzerEngine::new();
        assert!(!b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            true,
            Some(ToneId::Ack)
        ));
        b.stop();
        assert!(b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            true,
            true,
            None
        ));
    }
    #[test]
    fn duty_alert_gets_faster_as_duty_rises() {
        let count = |duty| {
            let mut b = BuzzerEngine::new();
            (0..8)
                .filter(|_| {
                    b.step(
                        duty,
                        DutyAlertThreshold::try_new(85).unwrap(),
                        false,
                        false,
                        None,
                    )
                })
                .count()
        };
        assert!(count(98) > count(95));
        assert!(count(95) > count(88));
        assert_eq!(count(84), 0);
    }
    #[test]
    fn critical_factory_reset_is_audible_while_muted() {
        let mut b = BuzzerEngine::new();
        assert!(b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            true,
            Some(ToneId::FactoryReset)
        ));
    }

    #[test]
    fn duty_warning_obeys_user_mute() {
        let mut b = BuzzerEngine::new();
        for _ in 0..16 {
            assert!(!b.step(
                100,
                DutyAlertThreshold::try_new(85).unwrap(),
                false,
                true,
                None
            ));
        }
    }

    #[test]
    fn persistent_fault_advances_pattern_and_overrides_muted_max_duty() {
        let mut b = BuzzerEngine::new();
        let threshold = DutyAlertThreshold::try_new(85).unwrap();
        let seq: [bool; 8] = core::array::from_fn(|_| b.step(100, threshold, true, true, None));
        // Fault pattern 0b1111_0000_1111_0000 must alternate high/low rather than sticking high.
        assert_eq!(seq, [true, true, true, true, false, false, false, false]);
    }

    #[test]
    fn cleared_transient_fault_does_not_suppress_high_duty_alert() {
        let mut b = BuzzerEngine::new();
        let threshold = DutyAlertThreshold::try_new(85).unwrap();
        // Trigger fault for 4 ticks (high portion), then clear fault during low portion with 99% duty.
        for _ in 0..4 {
            assert!(b.step(99, threshold, true, false, None));
        }
        // Fault cleared: high duty must immediately buzz rather than being silenced by Fault's 0-bits.
        assert!(b.step(99, threshold, false, false, None));
    }
}
