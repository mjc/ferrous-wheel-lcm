//! Freshness-tracked telemetry and ADC input.

use crate::power::{CommHealth, ShutdownEvidence};
use lcm_core::{
    DisplaySample, FootpadState, Link, Percent, ReceiveStatus, Source, Telemetry,
    decode_values_selective_battery,
};
use lcm_protocol::settings::{
    GUARD_FAULT_ACTIVE, GUARD_LOCKED, GUARD_PADS_ACTIVE, GUARD_STATIONARY,
};

// Count failed requests of each kind, independently of the frame cadence.
const TELEMETRY_STALE_MISSES: u8 = 20;

const _: () = assert!(TELEMETRY_STALE_MISSES >= 2);

/// Decoded analog inputs from `ADC1` (`PC4`/`PD3` footpads and `PD2` charge sense).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdcState {
    /// Decoded local footpad contact state (`>= 2.5 V` threshold).
    pub footpads: FootpadState,
    /// Whether `PD2` (`ADC1 CH4`) reads at or above `2.5 V` (used as evidence of an ADV2 active-low pull-up).
    pub pd2_high: bool,
}

const _: () = assert!(core::mem::size_of::<AdcState>() == 2);

/// Only fresh replies can authorize controls. The display can keep the last
/// sample until its remaining poll budget runs out.
struct Freshness {
    remaining: u8,
    input: FreshInput,
}

impl Freshness {
    const UNAVAILABLE: Self = Self {
        remaining: 0,
        input: FreshInput::NONE,
    };

    const fn from_sample(input: FreshInput) -> Self {
        Self {
            remaining: TELEMETRY_STALE_MISSES,
            input,
        }
    }

    const fn is_fresh(&self) -> bool {
        self.remaining == TELEMETRY_STALE_MISSES
    }

    /// Return true once, when the last display sample expires.
    fn record_miss(&mut self) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.input = FreshInput::NONE;
        self.remaining -= 1;
        self.remaining == 0
    }
}

/// Bit-packed 1-byte view of fresh telemetry inputs consumed during one control tick.
///
/// Replaces a 6-byte struct that forced `sret` stack returns on Cortex-M0:
/// - bits `0..=1`: `FootpadState` (`0..=3`)
/// - bit `2`: local control qualified (stationary Refloat or strict 0-ERPM VESC),
///   aligned with the settings stationary guard
/// - bit `3`: Refloat disabled/locked, aligned with the settings locked guard
/// - bit `4`: active footpads, aligned with the settings pads guard
/// - bit `5`: fresh stationary Refloat access
/// - bit `6`: motor fault reported by a fresh sample, aligned with the settings fault guard
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FreshInput(u8);

const _: () = assert!(core::mem::size_of::<FreshInput>() == 1);

const FI_STATIONARY: u8 = 1 << 5;
const FI_CONTROL: u8 = GUARD_STATIONARY;
const FI_LOCKED: u8 = GUARD_LOCKED;
const FI_PADS_ACTIVE: u8 = GUARD_PADS_ACTIVE;
const FI_FAULT: u8 = GUARD_FAULT_ACTIVE;

/// VESC fallback can authorize local controls. Only stationary Refloat
/// telemetry also enables footpad navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlAccess {
    Denied,
    ControlsOnly,
    ControlsAndMenu,
}

impl ControlAccess {
    fn classify(sample: &Telemetry) -> (Self, ShutdownEvidence) {
        match sample.source {
            Source::Vesc => {
                // The decoder already excludes high current from parked VESC readings.
                let parked = sample.is_stationary_vesc_for_shutdown();
                let access = if parked && sample.erpm == 0 {
                    Self::ControlsOnly
                } else {
                    Self::Denied
                };
                let evidence = if parked && sample.pads.is_clear() {
                    ShutdownEvidence::Missing
                } else {
                    ShutdownEvidence::Unsafe
                };
                (access, evidence)
            }
            Source::Refloat { .. } if !sample.is_stationary_for_menu() => {
                (Self::Denied, ShutdownEvidence::Unsafe)
            }
            Source::Refloat { .. } if sample.pads.is_clear() => {
                (Self::ControlsAndMenu, ShutdownEvidence::Parked)
            }
            Source::Refloat { .. } => (Self::ControlsAndMenu, ShutdownEvidence::Unsafe),
        }
    }
}

impl FreshInput {
    const NONE: Self = Self(0);

    #[inline(always)]
    const fn new(pads: FootpadState, access: ControlAccess, locked: bool, fault: bool) -> Self {
        let mut bits = pads.id()
            | match access {
                ControlAccess::Denied => 0,
                ControlAccess::ControlsOnly => FI_CONTROL,
                ControlAccess::ControlsAndMenu => FI_CONTROL | FI_STATIONARY,
            };
        if !pads.is_clear() {
            bits |= FI_PADS_ACTIVE;
        }
        if locked {
            bits |= FI_LOCKED;
        }
        if fault {
            bits |= FI_FAULT;
        }
        Self(bits)
    }

    #[inline(always)]
    pub(super) const fn pads(self) -> FootpadState {
        match FootpadState::from_wire_id(self.0 & 0x03) {
            Some(p) => p,
            None => FootpadState::None,
        }
    }

    #[inline(always)]
    pub(super) const fn allows_parked_actions(self) -> bool {
        self.0 & (FI_STATIONARY | FI_PADS_ACTIVE) == FI_STATIONARY
    }

    const fn allows_ota(self) -> bool {
        self.0 & (FI_CONTROL | FI_PADS_ACTIVE) == FI_CONTROL
    }

    #[inline(always)]
    pub(super) const fn control_pads(self) -> Option<FootpadState> {
        if self.0 & FI_CONTROL != 0 {
            Some(self.pads())
        } else {
            None
        }
    }

    #[inline(always)]
    pub(super) const fn pads_active(self) -> bool {
        self.0 & FI_PADS_ACTIVE != 0
    }

    #[inline(always)]
    pub(super) const fn locked(self) -> bool {
        self.0 & FI_LOCKED != 0
    }

    #[inline(always)]
    pub(super) const fn fault(self) -> bool {
        self.0 & FI_FAULT != 0
    }

    /// Return settings guard bits already aligned with the wire representation.
    #[inline(always)]
    pub(super) const fn settings_guard_flags(self) -> u8 {
        self.0 & (GUARD_STATIONARY | GUARD_LOCKED | GUARD_PADS_ACTIVE | GUARD_FAULT_ACTIVE)
    }
}

/// Every poll contributes shutdown evidence. Only an accepted sample
/// produces a value for the caller, even while the previous display is held.
pub(super) struct PollOutcome<T> {
    pub(super) evidence: ShutdownEvidence,
    pub(super) observation: Option<T>,
}

/// Freshness-tracked Refloat/VESC telemetry with sticky riding guard and comm health.
pub(super) struct TelemetryTracker {
    link: Link<()>,
    current: Option<DisplaySample>,
    freshness: Freshness,
    /// Sticky riding guard: `false` initially or after fresh parked/stationary telemetry;
    /// `true` after active riding, charging, footpads, handtest, or moving/loaded VESC.
    missing_shutdown_blocked: bool,
    comm: CommHealth,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            link: Link::streaming(),
            current: None,
            freshness: Freshness::UNAVAILABLE,
            missing_shutdown_blocked: false,
            comm: CommHealth::new(),
        }
    }

    pub(super) fn request(&mut self, defer_reprobe: bool) -> lcm_core::UniversalRequest {
        if defer_reprobe {
            self.link.defer_refloat_reprobe();
        }
        self.link.request_universal_kind()
    }

    pub(super) const fn in_vesc_fallback(&self) -> bool {
        self.link.in_vesc_fallback()
    }

    #[cfg(test)]
    pub(super) const fn current(&self) -> Option<lcm_core::DisplaySample> {
        self.current
    }

    #[cfg(any(
        feature = "mercury",
        all(feature = "imu-probe", any(target_os = "none", test))
    ))]
    pub(super) fn is_riding(&self) -> bool {
        self.is_fresh()
            && self
                .current_ref()
                .is_some_and(|t| matches!(t.motion, lcm_core::Motion::Riding { .. }))
    }

    pub(super) const fn current_ref(&self) -> Option<&DisplaySample> {
        self.current.as_ref()
    }

    #[cfg(test)]
    pub(super) const fn fresh_current(&self) -> Option<&DisplaySample> {
        if self.is_fresh() {
            self.current.as_ref()
        } else {
            None
        }
    }

    pub(super) const fn comm_timeout_fault(&self) -> bool {
        self.comm.comm_timeout_fault()
    }

    pub(super) const fn fresh_input(&self) -> FreshInput {
        self.freshness.input
    }

    const fn missing_evidence(&self) -> ShutdownEvidence {
        if self.missing_shutdown_blocked {
            ShutdownEvidence::Unsafe
        } else {
            ShutdownEvidence::Missing
        }
    }

    /// Return whether an immediate fault-kill button press is permitted
    /// (requires the sticky riding shutdown guard not to be active).
    #[inline(always)]
    pub(super) const fn allows_fault_kill(&self) -> bool {
        !self.missing_shutdown_blocked
    }

    /// Return whether an OTA control frame may be accepted right now.
    ///
    /// Accepts fresh parked Refloat telemetry with clear pads or fresh
    /// stationary generic VESC telemetry (`0` ERPM, `<= 1 A`) with clear local
    /// ADC footpads.
    pub(super) fn allows_enter_ota(&self) -> bool {
        self.fresh_input().allows_ota()
    }

    #[inline(always)]
    pub(super) const fn is_fresh(&self) -> bool {
        self.freshness.is_fresh()
    }

    #[cfg(test)]
    pub(super) const fn is_stationary_for_settings(&self) -> bool {
        self.fresh_input().control_pads().is_some()
    }

    #[inline(always)]
    pub(super) fn prepare_settings_reply_poll(&mut self) {
        self.link.expect_settings_telemetry();
    }

    /// Decode a dedicated slow-slot `COMM_GET_VALUES_SETUP_SELECTIVE` (`cmd 51`)
    /// reply solely for its VESC-computed `battery_level` percentage without
    /// altering Refloat telemetry freshness or safety guards.
    pub(super) fn observe_battery_poll(&mut self, payload: Option<&[u8]>) -> Option<Percent> {
        let body = payload?;
        let pct = decode_values_selective_battery(body)?;
        self.comm.record_reply();
        pct
    }

    fn clear_sample(&mut self) {
        self.current = None;
    }

    #[cfg(test)]
    pub(super) fn observe_poll_with_adc(
        &mut self,
        payload: Option<&[u8]>,
        adc_pads: FootpadState,
    ) -> ShutdownEvidence {
        self.ingest(payload, adc_pads, |_, _| {}).evidence
    }

    /// Borrow the complete reply for this poll only. The tracker retains
    /// just the display fields and control permissions between polls.
    pub(super) fn ingest<R>(
        &mut self,
        payload: Option<&[u8]>,
        adc_pads: FootpadState,
        on_sample: impl FnOnce(&Telemetry, Option<Percent>) -> R,
    ) -> PollOutcome<R> {
        let mut sample = None;
        let (status, battery) = match payload {
            Some(p) => self.link.receive_sample(p, &mut sample),
            None => (ReceiveStatus::Error, None),
        };
        match (status, sample.as_mut()) {
            (ReceiveStatus::Sample, Some(telemetry)) => {
                self.comm.record_reply();
                if matches!(telemetry.source, Source::Vesc) {
                    telemetry.pads = adc_pads;
                }
                let (access, evidence) = ControlAccess::classify(telemetry);
                self.freshness = Freshness::from_sample(FreshInput::new(
                    telemetry.pads,
                    access,
                    is_disabled_refloat(telemetry),
                    telemetry.fault.is_some(),
                ));
                let result = on_sample(telemetry, battery);
                self.current = Some(telemetry.display_sample());
                self.missing_shutdown_blocked = evidence == ShutdownEvidence::Unsafe;
                return PollOutcome {
                    evidence,
                    observation: Some(result),
                };
            }
            (ReceiveStatus::Sample, None) => {
                // A decoder reporting success without data cannot authorize shutdown.
                self.comm.record_reply();
                self.freshness = Freshness::UNAVAILABLE;
                self.missing_shutdown_blocked = true;
            }
            (ReceiveStatus::Disabled, _) => {
                self.clear_sample();
                self.comm.record_reply();
                self.freshness = Freshness::UNAVAILABLE;
            }
            (ReceiveStatus::Error, _) => {
                self.comm.record_miss();
                if self.freshness.record_miss() {
                    self.clear_sample();
                }
            }
        }
        PollOutcome {
            evidence: self.missing_evidence(),
            observation: None,
        }
    }

    #[cfg(test)]
    pub(super) fn observe_poll(&mut self, payload: Option<&[u8]>) -> ShutdownEvidence {
        self.observe_poll_with_adc(payload, FootpadState::None)
    }
}

pub(super) fn is_disabled_refloat<I, V, B>(telemetry: &Telemetry<I, V, B>) -> bool {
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
