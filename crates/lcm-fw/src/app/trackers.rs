//! Freshness-tracked telemetry and IMU orientation state for [`super::App`].

use core::num::NonZeroU8;

use lcm_core::{
    Board, FootpadState, Link, Source, Telemetry,
    imu::{ImuOrientation, ImuSample},
    relay::RelayCommand,
};

// Count failed requests of each kind, independently of the frame cadence.
const TELEMETRY_STALE_MISSES: u8 = 20;
use crate::power::ShutdownEvidence;

pub(super) const IMU_STALE_MISSES: u8 = 4;

const _: () = {
    assert!(TELEMETRY_STALE_MISSES >= 2);
    assert!(IMU_STALE_MISSES >= 2);
};

/// Fresh telemetry legality for parked shortcuts, idle display, and menu navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TelemetryAccess {
    /// Missing, stale, VESC fallback, or non-stationary Refloat reading.
    Unsafe,
    /// A fresh, stationary sample carries the original contact state.
    Stationary(FootpadState),
}

impl TelemetryAccess {
    const fn classify(telemetry: Telemetry) -> Self {
        if telemetry.is_stationary_for_menu() {
            Self::Stationary(telemetry.pads)
        } else {
            Self::Unsafe
        }
    }

    pub(super) const fn stationary_pads(self) -> Option<FootpadState> {
        match self {
            Self::Stationary(pads) => Some(pads),
            Self::Unsafe => None,
        }
    }

    pub(super) const fn allows_parked_actions(self) -> bool {
        match self {
            Self::Stationary(pads) => pads.is_clear(),
            Self::Unsafe => false,
        }
    }

    const fn shutdown_evidence(self) -> ShutdownEvidence {
        if self.allows_parked_actions() {
            ShutdownEvidence::Parked
        } else {
            ShutdownEvidence::Unsafe
        }
    }
}

/// Sticky safety guard across unconfirmed (`Missing`) telemetry frames.
///
/// - `Clear`: initial state or fresh parked Refloat/FOB telemetry; allows both
///   bench OTA and missing-telemetry manual shutdown.
/// - `ManualShutdownOnly`: fresh stationary generic VESC fallback (no Refloat/FOB);
///   allows missing-telemetry manual shutdown while still blocking bench OTA.
/// - `Blocked`: active riding, charging, footpads, handtest, or moving/loaded VESC;
///   blocks both bench OTA and missing-telemetry manual shutdown until parked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SafetyGuard {
    Clear,
    ManualShutdownOnly,
    Blocked,
}

impl SafetyGuard {
    const fn from_fresh(access: TelemetryAccess, vesc_parked: bool) -> Self {
        if access.allows_parked_actions() {
            Self::Clear
        } else if vesc_parked {
            Self::ManualShutdownOnly
        } else {
            Self::Blocked
        }
    }

    const fn allows_bench_ota(self) -> bool {
        match self {
            Self::Clear => true,
            Self::ManualShutdownOnly | Self::Blocked => false,
        }
    }

    const fn allows_missing_shutdown(self) -> bool {
        match self {
            Self::Clear | Self::ManualShutdownOnly => true,
            Self::Blocked => false,
        }
    }
}

/// Non-zero consecutive miss count strictly in `1..TELEMETRY_STALE_MISSES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StaleMisses(NonZeroU8);

impl StaleMisses {
    const ONE: Self = Self(NonZeroU8::MIN);

    const fn advance(self) -> Option<Self> {
        let next = self.0.get() + 1;
        if next < TELEMETRY_STALE_MISSES {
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
}

/// Freshness-tracked Refloat/VESC telemetry with sticky riding guard.
///
/// Module-private invariants maintained by [`Self::observe_poll`]:
/// - `current.is_some()` iff `freshness` is [`SampleFreshness::Fresh`] or
///   [`SampleFreshness::Cached`].
/// - Whenever `freshness` is `Fresh(access)`, `guard` reflects that sample.
pub(super) struct TelemetryTracker {
    link: Link,
    current: Option<Telemetry>,
    freshness: SampleFreshness,
    guard: SafetyGuard,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            link: Link::default(),
            current: None,
            freshness: SampleFreshness::Unavailable,
            guard: SafetyGuard::Clear,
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

    pub(super) fn fresh_input(&self) -> FreshInput {
        match (self.freshness, self.current) {
            (SampleFreshness::Fresh(access), Some(t)) => FreshInput {
                access,
                locked: is_disabled_refloat(t),
                fault: t.fault.is_some(),
            },
            (SampleFreshness::Fresh(_), None)
            | (SampleFreshness::Cached(_) | SampleFreshness::Unavailable, _) => FreshInput {
                access: TelemetryAccess::Unsafe,
                locked: false,
                fault: false,
            },
        }
    }

    const fn missing_evidence(&self) -> ShutdownEvidence {
        if self.guard.allows_missing_shutdown() {
            ShutdownEvidence::Missing
        } else {
            ShutdownEvidence::Unsafe
        }
    }

    /// Return whether an OTA control frame may be accepted right now.
    pub(super) fn allows_enter_ota<const BENCH_OTA: bool>(&self) -> bool {
        if BENCH_OTA {
            return self.guard.allows_bench_ota();
        }
        match self.freshness {
            SampleFreshness::Fresh(access) => access.allows_parked_actions(),
            SampleFreshness::Cached(_) | SampleFreshness::Unavailable => false,
        }
    }

    /// Ingest one non-IMU poll payload, returning shutdown evidence and any relay command.
    pub(super) fn observe_poll(
        &mut self,
        payload: Option<&[u8]>,
    ) -> (ShutdownEvidence, Option<RelayCommand>) {
        match payload.map(|p| self.link.receive_body_with_relay(p)) {
            Some(Ok(Some((telemetry, relay)))) => {
                let access = TelemetryAccess::classify(telemetry);
                let vesc_parked = telemetry.is_stationary_vesc_for_shutdown();
                let evidence = if vesc_parked {
                    ShutdownEvidence::Missing
                } else {
                    access.shutdown_evidence()
                };
                self.current = Some(telemetry);
                self.freshness = SampleFreshness::Fresh(access);
                self.guard = SafetyGuard::from_fresh(access, vesc_parked);
                (evidence, relay)
            }
            Some(Ok(None)) => {
                self.current = None;
                self.freshness = SampleFreshness::Unavailable;
                (self.missing_evidence(), None)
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
                (self.missing_evidence(), None)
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

    #[inline(never)]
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
