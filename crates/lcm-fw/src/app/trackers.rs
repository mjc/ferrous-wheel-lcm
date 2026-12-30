//! Freshness-tracked telemetry, ADC fallback, charging, and IMU orientation state for [`super::App`].

use core::num::NonZeroU8;

use lcm_core::{
    Board, Error, FootpadState, Link, Percent, RefloatState, Source, Telemetry,
    imu::{ImuOrientation, ImuSample},
};

use crate::power::{CommHealth, ShutdownEvidence};

// Count failed requests of each kind, independently of the frame cadence.
const TELEMETRY_STALE_MISSES: u8 = 20;

pub(super) const IMU_STALE_MISSES: u8 = 4;

/// ADV2 full-charge voltage threshold (`83.0 V` in decivolts).
const ADV2_FULL_CHARGE_DV: u16 = 830;
/// Dwell time at or above full-charge voltage before transitioning to [`ChargeState::Full`].
const FULL_CHARGE_DWELL_MS: u16 = 2_000;

const _: () = {
    assert!(TELEMETRY_STALE_MISSES >= 2);
    assert!(IMU_STALE_MISSES >= 2);
};

/// Decoded analog inputs from `ADC1` (`PC4`/`PD3` footpads and ADV2 `PD2` charge sense).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdcState {
    /// Decoded local footpad contact state (`>= 2.5 V` threshold).
    pub footpads: FootpadState,
    /// Whether ADV2 `PD2` hardware charge sense detects a plugged charger (`< 3.0 V`).
    pub charger_present: bool,
}

const _: () = assert!(core::mem::size_of::<AdcState>() == 2);

/// Hardware + Refloat charging display state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChargeState {
    /// Not charging.
    #[default]
    None,
    /// Actively charging (Refloat `Charging` or ADV2 `PD2 < 3.0 V`).
    Charging,
    /// Charging complete (`>= 83.0 V` for `> 2 s` on ADV2).
    Full,
}

/// Tracks hardware (`PD2`) + Refloat charging state and full-charge dwell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ChargeTracker {
    full_dwell_ms: u16,
    state: ChargeState,
}

impl ChargeTracker {
    pub(super) const fn new() -> Self {
        Self {
            full_dwell_ms: 0,
            state: ChargeState::None,
        }
    }

    pub(super) const fn state(self) -> ChargeState {
        self.state
    }

    pub(super) fn update(
        &mut self,
        has_adv2_bms: bool,
        telemetry: Option<Telemetry>,
        charger_present: bool,
        dt_ms: u16,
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
        if !refloat_charging && !(has_adv2_bms && charger_present) {
            self.full_dwell_ms = 0;
            self.state = ChargeState::None;
            return ChargeState::None;
        }
        if !has_adv2_bms {
            self.full_dwell_ms = 0;
            self.state = ChargeState::Charging;
            return ChargeState::Charging;
        }
        if let Some(t) = telemetry
            && t.decivolts.get() >= ADV2_FULL_CHARGE_DV
        {
            self.full_dwell_ms = self.full_dwell_ms.saturating_add(dt_ms);
            if self.full_dwell_ms >= FULL_CHARGE_DWELL_MS {
                self.state = ChargeState::Full;
                return ChargeState::Full;
            }
        } else {
            self.full_dwell_ms = 0;
        }
        if self.state != ChargeState::Full {
            self.state = ChargeState::Charging;
        }
        self.state
    }
}

/// Fresh telemetry legality for parked shortcuts, idle display, and menu navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TelemetryAccess {
    /// Missing, stale, VESC fallback, or non-stationary Refloat reading.
    Unsafe,
    /// A fresh, stationary sample carries the original contact state.
    Stationary(FootpadState),
}

impl TelemetryAccess {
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
    pub(super) pads: FootpadState,
}

/// Freshness-tracked Refloat/VESC telemetry with sticky riding guard and comm health.
pub(super) struct TelemetryTracker {
    link: Link,
    current: Option<Telemetry>,
    freshness: SampleFreshness,
    guard: SafetyGuard,
    comm: CommHealth,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            link: Link::default(),
            current: None,
            freshness: SampleFreshness::Unavailable,
            guard: SafetyGuard::Clear,
            comm: CommHealth::new(),
        }
    }

    pub(super) fn request(&mut self, board: Board) -> &'static [u8] {
        self.link.request(board)
    }

    pub(super) const fn current(&self) -> Option<Telemetry> {
        self.current
    }

    pub(super) const fn current_ref(&self) -> Option<&Telemetry> {
        self.current.as_ref()
    }

    pub(super) const fn fresh_current(&self) -> Option<Telemetry> {
        match self.freshness {
            SampleFreshness::Fresh(_) => self.current,
            SampleFreshness::Cached(_) | SampleFreshness::Unavailable => None,
        }
    }

    pub(super) const fn last_vesc_battery_pct(&self) -> Option<Percent> {
        self.link.last_vesc_battery_pct()
    }

    pub(super) const fn is_flywheel(&self) -> bool {
        match self.current {
            Some(t) => t.is_flywheel(),
            None => false,
        }
    }

    pub(super) const fn comm_timeout_fault(&self) -> bool {
        self.comm.comm_timeout_fault()
    }

    pub(super) fn tick_comm_ms(&mut self, dt_ms: u32) {
        self.comm.tick_ms(dt_ms);
    }

    pub(super) fn fresh_input(&self) -> FreshInput {
        match (self.freshness, self.current) {
            (SampleFreshness::Fresh(access), Some(t)) => FreshInput {
                access,
                locked: is_disabled_refloat(t),
                fault: t.fault.is_some(),
                pads: t.pads,
            },
            (SampleFreshness::Fresh(_), None)
            | (SampleFreshness::Cached(_) | SampleFreshness::Unavailable, _) => FreshInput {
                access: TelemetryAccess::Unsafe,
                locked: false,
                fault: self.comm.comm_timeout_fault(),
                pads: FootpadState::None,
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

    /// Ingest one non-IMU poll payload (with local ADC footpad fallback for
    /// generic VESC replies), returning shutdown evidence.
    #[inline(never)]
    pub(super) fn observe_poll_with_adc(
        &mut self,
        payload: Option<&[u8]>,
        adc_pads: FootpadState,
    ) -> ShutdownEvidence {
        let reply = match payload {
            Some(p) => self.link.receive_body(p),
            None => Err(Error::Payload),
        };
        match reply {
            Ok(Some(mut telemetry)) => {
                self.comm.record_reply();
                let mut access = TelemetryAccess::Unsafe;
                let mut guard = SafetyGuard::Blocked;
                let mut evidence = ShutdownEvidence::Unsafe;
                if let Source::Vesc = telemetry.source {
                    telemetry.pads = adc_pads;
                    if telemetry.is_stationary_vesc_for_shutdown() && adc_pads.is_clear() {
                        guard = SafetyGuard::ManualShutdownOnly;
                        evidence = ShutdownEvidence::Missing;
                    }
                } else if telemetry.is_stationary_for_menu() {
                    access = TelemetryAccess::Stationary(telemetry.pads);
                    if telemetry.pads.is_clear() {
                        guard = SafetyGuard::Clear;
                        evidence = ShutdownEvidence::Parked;
                    }
                }
                self.current = Some(telemetry);
                self.freshness = SampleFreshness::Fresh(access);
                self.guard = guard;
                evidence
            }
            Ok(None) => {
                self.comm.record_reply();
                self.current = None;
                self.freshness = SampleFreshness::Unavailable;
                self.missing_evidence()
            }
            Err(_) => {
                self.comm.record_miss();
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
                self.missing_evidence()
            }
        }
    }

    #[cfg(test)]
    pub(super) fn observe_poll(&mut self, payload: Option<&[u8]>) -> ShutdownEvidence {
        self.observe_poll_with_adc(payload, FootpadState::None)
    }
}

/// Freshness-tracked IMU lift, side-roll, and roll-sign detector.
///
/// `misses == IMU_STALE_MISSES` represents the initial/expired state with
/// `orientation` and all output flags cleared.
pub(super) struct ImuTracker {
    orientation: ImuOrientation,
    misses: u8,
    lifted: bool,
    rolled_on_side: bool,
    roll_negative: bool,
}

impl ImuTracker {
    pub(super) const fn new() -> Self {
        Self {
            orientation: ImuOrientation::new(),
            misses: IMU_STALE_MISSES,
            lifted: false,
            rolled_on_side: false,
            roll_negative: false,
        }
    }

    pub(super) const fn lifted(&self) -> bool {
        self.lifted
    }

    pub(super) const fn rolled_on_side(&self) -> bool {
        self.rolled_on_side
    }

    pub(super) const fn roll_negative(&self) -> bool {
        self.roll_negative
    }

    #[inline(never)]
    pub(super) fn observe(&mut self, payload: Option<&[u8]>) {
        if let Some(sample) = payload.and_then(ImuSample::decode_payload) {
            self.misses = 0;
            self.lifted = ImuOrientation::is_lifted(sample);
            self.rolled_on_side = self.orientation.is_rolled_on_side(sample);
            self.roll_negative = ImuOrientation::is_roll_negative(sample);
        } else if self.misses < IMU_STALE_MISSES {
            self.misses += 1;
            if self.misses == IMU_STALE_MISSES {
                self.orientation = ImuOrientation::new();
                self.lifted = false;
                self.rolled_on_side = false;
                self.roll_negative = false;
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
