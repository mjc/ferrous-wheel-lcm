//! Universal external BMS shutdown window and 1 Hz `PA1` heartbeat state.
//!
//! External shutdown (`cmd 202`) is always armed and purely reactive to incoming
//! frames. The 1 Hz `PA1` status LED heartbeat is selected when a high `PD2`
//! reading has latched the active-low ADV2 `CHG_IN` charge-sense capability.
#![forbid(unsafe_code)]

use crate::power::ExternalShutdown;

/// Period of the ADV2 `PA1` status LED heartbeat in milliseconds (1 Hz).
const HEARTBEAT_MS: u16 = 1_000;
/// Active portion of each [`HEARTBEAT_MS`] period (50% duty).
const HEARTBEAT_ON_MS: u16 = 500;

/// Compact 4-byte external BMS shutdown window and 1 Hz `PA1` heartbeat tracker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BmsState {
    external_shutdown: ExternalShutdown,
    hb_ms: u16,
}

const _: () = assert!(core::mem::size_of::<BmsState>() == 4);

impl BmsState {
    /// Construct initial BMS state.
    #[inline(always)]
    #[must_use]
    pub(super) const fn new() -> Self {
        Self {
            external_shutdown: ExternalShutdown::new(),
            hb_ms: 0,
        }
    }

    /// Enter the 4 s external shutdown window after receiving `[36, 202, 0, 1]`.
    #[inline(always)]
    pub(super) fn trigger_external_shutdown(&mut self) {
        self.external_shutdown.trigger();
    }

    #[cfg(test)]
    pub(super) const fn is_external_shutdown_active(&self) -> bool {
        self.external_shutdown.is_active()
    }

    /// Advance the external shutdown window by `dt_ms` and return whether it remains active.
    #[inline(always)]
    pub(super) fn tick_external_shutdown_ms(&mut self, dt_ms: u16) -> bool {
        self.external_shutdown.tick_ms(dt_ms)
    }

    /// Advance the 1 Hz `PA1` heartbeat counter by `dt_ms`.
    #[inline(always)]
    pub(super) fn tick_heartbeat_ms(&mut self, dt_ms: u16) {
        let next = self.hb_ms.wrapping_add(dt_ms);
        self.hb_ms = if next >= HEARTBEAT_MS {
            next - HEARTBEAT_MS
        } else {
            next
        };
    }

    /// Steady-state `PA1` status LED level (1 Hz heartbeat on ADV2 BMS boards,
    /// telemetry presence otherwise).
    #[inline(always)]
    #[must_use]
    pub(super) const fn status_led_steady(&self, adv2_bms: bool, has_telemetry: bool) -> bool {
        if adv2_bms {
            self.hb_ms < HEARTBEAT_ON_MS
        } else {
            has_telemetry
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power::EXTERNAL_SHUTDOWN_WAIT_MS;

    #[test]
    fn bms_state_heartbeat_and_external_shutdown_behave_as_specified() {
        let mut bms = BmsState::new();
        assert!(bms.status_led_steady(true, false));
        assert!(!bms.status_led_steady(false, false));
        assert!(bms.status_led_steady(false, true));

        bms.tick_heartbeat_ms(499);
        assert!(bms.status_led_steady(true, false));
        bms.tick_heartbeat_ms(1);
        assert!(!bms.status_led_steady(true, true));
        bms.tick_heartbeat_ms(499);
        assert!(!bms.status_led_steady(true, true));
        bms.tick_heartbeat_ms(1);
        assert!(bms.status_led_steady(true, false));

        bms.trigger_external_shutdown();
        assert!(bms.tick_external_shutdown_ms(EXTERNAL_SHUTDOWN_WAIT_MS - 1));
        assert!(!bms.tick_external_shutdown_ms(1));
    }
}
