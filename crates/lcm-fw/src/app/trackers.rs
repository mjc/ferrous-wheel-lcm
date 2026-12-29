//! Freshness-tracked telemetry and IMU orientation state for [`super::App`].

use core::num::NonZeroU8;

use lcm_core::{
    imu::{ImuOrientation, ImuSample},
    relay::RelayCommand,
    Board, FootpadState, Link, Source, Telemetry,
};

use super::STALE_TIMEOUT_TICKS;
use crate::power::ShutdownEvidence;

pub(super) const IMU_STALE_MISSES: u8 = 4;

const _: () = {
    assert!(STALE_TIMEOUT_TICKS >= 2);
    assert!(IMU_STALE_MISSES >= 2);
};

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
    const fn classify(telemetry: Telemetry) -> Self {
        if !telemetry.is_stationary_for_menu() {
            Self::Unsafe
        } else if telemetry.pads.is_clear() {
            Self::SafeParked
        } else {
            Self::StationaryPadsActive
        }
    }

    const fn shutdown_evidence(self) -> ShutdownEvidence {
        match self {
            Self::SafeParked => ShutdownEvidence::Parked,
            Self::StationaryPadsActive | Self::Unsafe => ShutdownEvidence::Unsafe,
        }
    }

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

/// Sticky bench-OTA guard that stays blocked after an unsafe sample until a
/// fresh safe-parked Refloat reading arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BenchOtaGuard {
    Clear,
    BlockedUntilParked,
}

impl BenchOtaGuard {
    const fn from_access(access: TelemetryAccess) -> Self {
        match access {
            TelemetryAccess::SafeParked => Self::Clear,
            TelemetryAccess::StationaryPadsActive | TelemetryAccess::Unsafe => {
                Self::BlockedUntilParked
            }
        }
    }

    const fn allows_bench_ota(self) -> bool {
        match self {
            Self::Clear => true,
            Self::BlockedUntilParked => false,
        }
    }
}

/// Non-zero consecutive miss count strictly in `1..STALE_TIMEOUT_TICKS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StaleMisses(NonZeroU8);

impl StaleMisses {
    const ONE: Self = Self(NonZeroU8::MIN);

    const fn advance(self) -> Option<Self> {
        let next = self.0.get() + 1;
        if next < STALE_TIMEOUT_TICKS {
            match NonZeroU8::new(next) {
                Some(count) => Some(Self(count)),
                None => None,
            }
        } else {
            None
        }
    }
}

/// Mutually exclusive freshness state paired with [`TelemetryTracker::current`].
///
/// Keeping `current: Option<Telemetry>` separate from this tag avoids adding an
/// extra discriminant around `Telemetry` (which increased Cortex-M0 code size
/// in our measurements) while still encoding unavailable, cached-with-bounded-
/// misses, and fresh-with-precomputed-access explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleFreshness {
    /// No telemetry available (initial state, Refloat disabled, or expired).
    Unavailable,
    /// Last accepted sample retained for display while waiting for a fresh reply.
    Cached(StaleMisses),
    /// Sample accepted on the most recent telemetry poll with precomputed access.
    Fresh(TelemetryAccess),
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
///
/// Module-private invariants maintained by [`Self::observe_poll`]:
/// - `current.is_some()` iff `freshness` is [`SampleFreshness::Fresh`] or
///   [`SampleFreshness::Cached`].
/// - Whenever `freshness` is `Fresh(access)`, `guard` matches
///   `BenchOtaGuard::from_access(access)`.
pub(super) struct TelemetryTracker {
    link: Link,
    current: Option<Telemetry>,
    freshness: SampleFreshness,
    guard: BenchOtaGuard,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            link: Link::default(),
            current: None,
            freshness: SampleFreshness::Unavailable,
            guard: BenchOtaGuard::Clear,
        }
    }

    pub(super) fn request(&mut self, board: Board) -> &'static [u8] {
        self.link.request(board)
    }

    pub(super) const fn current(&self) -> Option<Telemetry> {
        self.current
    }

    pub(super) const fn fresh_current(&self) -> Option<Telemetry> {
        match self.freshness {
            SampleFreshness::Fresh(_) => self.current,
            SampleFreshness::Cached(_) | SampleFreshness::Unavailable => None,
        }
    }

    pub(super) fn fresh_input(&self, fallback_pads: impl FnOnce() -> (bool, bool)) -> FreshInput {
        match (self.freshness, self.current) {
            (SampleFreshness::Fresh(access), Some(t)) => {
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
            (SampleFreshness::Fresh(_), None)
            | (SampleFreshness::Cached(_) | SampleFreshness::Unavailable, _) => FreshInput {
                access: TelemetryAccess::Unsafe,
                locked: false,
                fault: false,
                pads: fallback_pads(),
            },
        }
    }

    /// Return whether an OTA control frame may be accepted right now.
    pub(super) fn allows_enter_ota<const BENCH_OTA: bool>(&self) -> bool {
        let fresh_parked = match self.freshness {
            SampleFreshness::Fresh(TelemetryAccess::SafeParked) => true,
            SampleFreshness::Fresh(
                TelemetryAccess::StationaryPadsActive | TelemetryAccess::Unsafe,
            )
            | SampleFreshness::Cached(_)
            | SampleFreshness::Unavailable => false,
        };
        fresh_parked || (BENCH_OTA && self.guard.allows_bench_ota())
    }

    /// Ingest one non-IMU poll payload, returning shutdown evidence and any relay command.
    pub(super) fn observe_poll(
        &mut self,
        payload: Option<&[u8]>,
    ) -> (ShutdownEvidence, Option<RelayCommand>) {
        match payload.map(|p| self.link.receive_body_with_relay(p)) {
            Some(Ok(Some((telemetry, relay)))) => {
                let access = TelemetryAccess::classify(telemetry);
                self.current = Some(telemetry);
                self.freshness = SampleFreshness::Fresh(access);
                self.guard = BenchOtaGuard::from_access(access);
                (access.shutdown_evidence(), relay)
            }
            Some(Ok(None)) => {
                self.current = None;
                self.freshness = SampleFreshness::Unavailable;
                (ShutdownEvidence::Missing, None)
            }
            Some(Err(_)) | None => {
                match self.freshness {
                    SampleFreshness::Fresh(_) => {
                        self.freshness = SampleFreshness::Cached(StaleMisses::ONE);
                    }
                    SampleFreshness::Cached(misses) => match misses.advance() {
                        Some(next) => self.freshness = SampleFreshness::Cached(next),
                        None => {
                            self.current = None;
                            self.freshness = SampleFreshness::Unavailable;
                        }
                    },
                    SampleFreshness::Unavailable => {}
                }
                (ShutdownEvidence::Missing, None)
            }
        }
    }
}

/// Active vs expired IMU orientation state.
enum ImuState {
    /// Initial or expired state; orientation dwell has been reset.
    Unavailable,
    /// Valid sample accepted within the last `IMU_STALE_MISSES - 1` misses.
    Active {
        orientation: ImuOrientation,
        misses: u8,
        lifted: bool,
        rolled_on_side: bool,
    },
}

/// Freshness-tracked IMU lift and side-roll detector.
pub(super) struct ImuTracker {
    state: ImuState,
}

impl ImuTracker {
    pub(super) fn new() -> Self {
        Self {
            state: ImuState::Unavailable,
        }
    }

    pub(super) const fn lifted(&self) -> bool {
        match self.state {
            ImuState::Active { lifted, .. } => lifted,
            ImuState::Unavailable => false,
        }
    }

    pub(super) const fn rolled_on_side(&self) -> bool {
        match self.state {
            ImuState::Active { rolled_on_side, .. } => rolled_on_side,
            ImuState::Unavailable => false,
        }
    }

    pub(super) fn observe(&mut self, payload: Option<&[u8]>) {
        if let Some(sample) = payload.and_then(ImuSample::decode_payload) {
            let mut orientation = match self.state {
                ImuState::Active { orientation, .. } => orientation,
                ImuState::Unavailable => ImuOrientation::default(),
            };
            let lifted = ImuOrientation::is_lifted(sample);
            let rolled_on_side = orientation.is_rolled_on_side(sample);
            self.state = ImuState::Active {
                orientation,
                misses: 0,
                lifted,
                rolled_on_side,
            };
        } else if let ImuState::Active { misses, .. } = &mut self.state {
            let next = *misses + 1;
            if next < IMU_STALE_MISSES {
                *misses = next;
            } else {
                self.state = ImuState::Unavailable;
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

#[cfg(test)]
mod tests;
