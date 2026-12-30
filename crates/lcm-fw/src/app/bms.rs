//! Compile-time board-specialized external BMS state.
//!
//! Non-ADV2 boards bind [`NoBms`] (zero-sized, zero-branch no-ops) so
//! [`ExternalShutdown`] and the 1 Hz `PA1` heartbeat occupy 0 bytes of SRAM
//! and flash on those builds.
#![forbid(unsafe_code)]

use lcm_core::{Adv2, AdvDg40, AdvP42a, Atom, BoardProfile, Gtv, PintV, Xrv};

use crate::power::ExternalShutdown;

/// Period of the ADV2 `PA1` status LED heartbeat in milliseconds (1 Hz).
const ADV2_HEARTBEAT_MS: u16 = 1_000;
/// Active portion of each [`ADV2_HEARTBEAT_MS`] period (50% duty).
const ADV2_HEARTBEAT_ON_MS: u16 = 500;

/// Associates a [`BoardProfile`] with its compile-time BMS state type.
pub trait BoardBms: BoardProfile {
    /// Board-specific state for external shutdown and status LED heartbeat.
    type BmsState: BmsOps;
}

/// Operations on board-specific external BMS state.
pub trait BmsOps: Default {
    /// Construct initial BMS state.
    #[must_use]
    fn new() -> Self;

    /// Enter the external shutdown window when supported by the board.
    fn trigger_external_shutdown(&mut self);

    /// Whether the external shutdown window is currently active.
    #[must_use]
    fn is_external_shutdown_active(&self) -> bool;

    /// Advance the external shutdown window by `dt_ms` and return whether it remains active.
    fn tick_external_shutdown_ms(&mut self, dt_ms: u16) -> bool;

    /// Advance the 1 Hz `PA1` heartbeat counter by `dt_ms` when supported by the board.
    fn tick_heartbeat_ms(&mut self, dt_ms: u16);

    /// Steady-state `PA1` status LED level (ADV2 heartbeat or telemetry presence).
    #[must_use]
    fn status_led_steady(&self, has_telemetry: bool) -> bool;
}

/// Zero-sized BMS state for boards without ADV2 external BMS hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoBms;

const _: () = assert!(core::mem::size_of::<NoBms>() == 0);

impl BmsOps for NoBms {
    #[inline(always)]
    fn new() -> Self {
        Self
    }

    #[inline(always)]
    fn trigger_external_shutdown(&mut self) {}

    #[inline(always)]
    fn is_external_shutdown_active(&self) -> bool {
        false
    }

    #[inline(always)]
    fn tick_external_shutdown_ms(&mut self, _dt_ms: u16) -> bool {
        false
    }

    #[inline(always)]
    fn tick_heartbeat_ms(&mut self, _dt_ms: u16) {}

    #[inline(always)]
    fn status_led_steady(&self, has_telemetry: bool) -> bool {
        has_telemetry
    }
}

/// External BMS shutdown window and 1 Hz `PA1` heartbeat state for ADV2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Adv2Bms {
    external_shutdown: ExternalShutdown,
    hb_ms: u16,
}

impl BmsOps for Adv2Bms {
    #[inline(always)]
    fn new() -> Self {
        Self {
            external_shutdown: ExternalShutdown::new(),
            hb_ms: 0,
        }
    }

    #[inline(always)]
    fn trigger_external_shutdown(&mut self) {
        self.external_shutdown.trigger();
    }

    #[inline(always)]
    fn is_external_shutdown_active(&self) -> bool {
        self.external_shutdown.is_active()
    }

    #[inline(always)]
    fn tick_external_shutdown_ms(&mut self, dt_ms: u16) -> bool {
        self.external_shutdown.tick_ms(dt_ms)
    }

    #[inline(always)]
    fn tick_heartbeat_ms(&mut self, dt_ms: u16) {
        let next = self.hb_ms.saturating_add(dt_ms);
        self.hb_ms = if next >= ADV2_HEARTBEAT_MS {
            next - ADV2_HEARTBEAT_MS
        } else {
            next
        };
    }

    #[inline(always)]
    fn status_led_steady(&self, _has_telemetry: bool) -> bool {
        self.hb_ms < ADV2_HEARTBEAT_ON_MS
    }
}

impl BoardBms for PintV {
    type BmsState = NoBms;
}

impl BoardBms for Xrv {
    type BmsState = NoBms;
}

impl BoardBms for Gtv {
    type BmsState = NoBms;
}

impl BoardBms for AdvP42a {
    type BmsState = NoBms;
}

impl BoardBms for AdvDg40 {
    type BmsState = NoBms;
}

impl BoardBms for Adv2 {
    type BmsState = Adv2Bms;
}

impl BoardBms for Atom {
    type BmsState = NoBms;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::EXTERNAL_SHUTDOWN_WAIT_MS;

    #[test]
    fn non_adv2_boards_use_zero_sized_no_bms() {
        assert_eq!(core::mem::size_of::<NoBms>(), 0);
        assert_eq!(core::mem::size_of::<<PintV as BoardBms>::BmsState>(), 0);
        assert_eq!(core::mem::size_of::<<Xrv as BoardBms>::BmsState>(), 0);
        assert_eq!(core::mem::size_of::<<Gtv as BoardBms>::BmsState>(), 0);
        assert_eq!(core::mem::size_of::<<AdvP42a as BoardBms>::BmsState>(), 0);
        assert_eq!(core::mem::size_of::<<AdvDg40 as BoardBms>::BmsState>(), 0);
        assert_eq!(core::mem::size_of::<<Atom as BoardBms>::BmsState>(), 0);
        assert!(core::mem::size_of::<<Adv2 as BoardBms>::BmsState>() > 0);
    }

    #[test]
    fn no_bms_operations_are_no_ops_and_follow_telemetry() {
        let mut bms = NoBms::new();
        assert!(!bms.is_external_shutdown_active());
        assert!(!bms.status_led_steady(false));
        assert!(bms.status_led_steady(true));

        bms.trigger_external_shutdown();
        assert!(!bms.is_external_shutdown_active());
        assert!(!bms.tick_external_shutdown_ms(100));

        bms.tick_heartbeat_ms(500);
        assert!(!bms.status_led_steady(false));
        assert!(bms.status_led_steady(true));

        bms.tick_heartbeat_ms(500);
        assert!(!bms.status_led_steady(false));
        assert!(bms.status_led_steady(true));
    }

    #[test]
    fn adv2_bms_heartbeat_toggles_at_500ms_and_wraps_at_1000ms() {
        let mut bms = Adv2Bms::new();
        assert!(bms.status_led_steady(false));
        assert!(bms.status_led_steady(true));

        bms.tick_heartbeat_ms(499);
        assert!(bms.status_led_steady(false));

        bms.tick_heartbeat_ms(1);
        assert!(!bms.status_led_steady(true));

        bms.tick_heartbeat_ms(499);
        assert!(!bms.status_led_steady(true));

        bms.tick_heartbeat_ms(1);
        assert!(bms.status_led_steady(false));

        // Multi-ms host step wraps cleanly across the 1000 ms boundary.
        bms.tick_heartbeat_ms(450);
        assert!(bms.status_led_steady(false));
        bms.tick_heartbeat_ms(76);
        assert!(!bms.status_led_steady(true));
        bms.tick_heartbeat_ms(474);
        assert!(bms.status_led_steady(false));
    }

    #[test]
    fn adv2_bms_external_shutdown_triggers_and_recovers() {
        let mut bms = Adv2Bms::new();
        assert!(!bms.is_external_shutdown_active());
        assert!(!bms.tick_external_shutdown_ms(100));

        bms.trigger_external_shutdown();
        assert!(bms.is_external_shutdown_active());
        assert!(bms.tick_external_shutdown_ms(EXTERNAL_SHUTDOWN_WAIT_MS - 1));
        assert!(bms.is_external_shutdown_active());

        // Repeated trigger while active does not reset the recovery timer.
        bms.trigger_external_shutdown();
        assert!(!bms.tick_external_shutdown_ms(1));
        assert!(!bms.is_external_shutdown_active());
    }
}
