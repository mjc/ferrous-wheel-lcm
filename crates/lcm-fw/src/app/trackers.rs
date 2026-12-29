//! Freshness-tracked telemetry and IMU orientation state for [`super::App`].

use lcm_core::{
    Board, FootpadState, Link, Source, Telemetry,
    imu::{ImuOrientation, ImuSample},
    relay::RelayCommand,
};

use super::STALE_TIMEOUT_TICKS;
use crate::power::ShutdownEvidence;

pub(super) const IMU_STALE_MISSES: u8 = 4;

/// Fresh telemetry legality for parked shortcuts, idle display, and menu navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TelemetryAccess {
    /// Missing, stale, VESC fallback, or non-stationary Refloat reading.
    Unsafe,
    /// Fresh stationary Refloat reading with footpad contact (menu allowed).
    StationaryPadsActive,
    /// Fresh stationary Refloat reading with clear footpads (menu and parked shortcuts allowed).
    SafeParked,
}

impl TelemetryAccess {
    pub(super) const fn allows_parked_actions(self) -> bool {
        match self {
            Self::SafeParked => true,
            Self::Unsafe | Self::StationaryPadsActive => false,
        }
    }

    pub(super) const fn allows_menu(self) -> bool {
        match self {
            Self::StationaryPadsActive | Self::SafeParked => true,
            Self::Unsafe => false,
        }
    }
}

/// Stack-local view of fresh telemetry inputs consumed during one control tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FreshInput {
    pub(super) access: TelemetryAccess,
    pub(super) locked: bool,
    pub(super) fault: bool,
    pub(super) pads: (bool, bool),
}

/// Freshness-tracked Refloat/VESC telemetry with sticky bench-OTA riding guard.
pub(super) struct TelemetryTracker {
    link: Link,
    current: Option<Telemetry>,
    misses: u8,
    last_unsafe: bool,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            link: Link::default(),
            current: None,
            misses: STALE_TIMEOUT_TICKS,
            last_unsafe: false,
        }
    }

    pub(super) fn request(&mut self, board: Board) -> &'static [u8] {
        self.link.request(board)
    }

    pub(super) const fn current(&self) -> Option<Telemetry> {
        self.current
    }

    pub(super) const fn fresh_current(&self) -> Option<Telemetry> {
        if self.misses == 0 {
            self.current
        } else {
            None
        }
    }

    pub(super) fn fresh_input(&self, fallback_pads: impl FnOnce() -> (bool, bool)) -> FreshInput {
        match self.fresh_current() {
            Some(t) => {
                let access = if !t.is_stationary_for_menu() {
                    TelemetryAccess::Unsafe
                } else if t.pads.is_clear() {
                    TelemetryAccess::SafeParked
                } else {
                    TelemetryAccess::StationaryPadsActive
                };
                let pads = match t.pads {
                    FootpadState::None => (false, false),
                    FootpadState::Left => (true, false),
                    FootpadState::Right => (false, true),
                    FootpadState::Both => (true, true),
                };
                FreshInput {
                    access,
                    locked: is_disabled_refloat(t),
                    fault: t.fault.is_some(),
                    pads,
                }
            }
            None => FreshInput {
                access: TelemetryAccess::Unsafe,
                locked: false,
                fault: false,
                pads: fallback_pads(),
            },
        }
    }

    /// Return whether an OTA control frame may be accepted right now.
    pub(super) fn allows_enter_ota<const BENCH_OTA: bool>(&self) -> bool {
        let fresh_parked = self
            .fresh_current()
            .is_some_and(|t| t.is_safe_parked_for_shutdown());
        fresh_parked || (BENCH_OTA && !self.last_unsafe)
    }

    /// Ingest one non-IMU poll payload, returning shutdown evidence and any relay command.
    pub(super) fn observe_poll(
        &mut self,
        payload: Option<&[u8]>,
    ) -> (ShutdownEvidence, Option<RelayCommand>) {
        match payload.map(|p| self.link.receive_body_with_relay(p)) {
            Some(Ok(Some((telemetry, relay)))) => {
                self.current = Some(telemetry);
                self.misses = 0;
                if telemetry.is_safe_parked_for_shutdown() {
                    self.last_unsafe = false;
                    (ShutdownEvidence::Parked, relay)
                } else {
                    self.last_unsafe = true;
                    (ShutdownEvidence::Unsafe, relay)
                }
            }
            Some(Ok(None)) => {
                self.current = None;
                self.misses = STALE_TIMEOUT_TICKS;
                (ShutdownEvidence::Missing, None)
            }
            Some(Err(_)) | None => {
                self.misses = self.misses.saturating_add(1);
                if self.misses >= STALE_TIMEOUT_TICKS {
                    self.current = None;
                }
                (ShutdownEvidence::Missing, None)
            }
        }
    }
}

/// Freshness-tracked IMU lift and side-roll detector.
pub(super) struct ImuTracker {
    orientation: ImuOrientation,
    misses: u8,
    lifted: bool,
    rolled_on_side: bool,
}

impl ImuTracker {
    pub(super) fn new() -> Self {
        Self {
            orientation: ImuOrientation::default(),
            misses: IMU_STALE_MISSES,
            lifted: false,
            rolled_on_side: false,
        }
    }

    pub(super) const fn lifted(&self) -> bool {
        self.lifted
    }

    pub(super) const fn rolled_on_side(&self) -> bool {
        self.rolled_on_side
    }

    pub(super) fn observe(&mut self, payload: Option<&[u8]>) {
        if let Some(sample) = payload.and_then(ImuSample::decode_payload) {
            self.misses = 0;
            self.lifted = ImuOrientation::is_lifted(sample);
            self.rolled_on_side = self.orientation.is_rolled_on_side(sample);
        } else {
            self.misses = self.misses.saturating_add(1);
            if self.misses >= IMU_STALE_MISSES {
                self.lifted = false;
                self.rolled_on_side = false;
                self.orientation = ImuOrientation::default();
            }
        }
    }
}

pub(super) fn is_disabled_refloat(telemetry: Telemetry) -> bool {
    match telemetry.source {
        Source::Refloat {
            state: lcm_core::RefloatState::Disabled,
            ..
        } => true,
        Source::Refloat { .. } | Source::Vesc => false,
    }
}
