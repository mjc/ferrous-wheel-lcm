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

/// Single-byte `PD2` (`CHG_IN`) state with all-zero `Unknown` default so an
/// unread or timed-out channel never spoofs active-low charging.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Pd2State {
    #[default]
    Unknown = 0,
    Low = 1,
    High = 2,
}

const _: () = assert!(core::mem::size_of::<Pd2State>() == 1);

/// Decode thresholded `(footpads, pd2_high)` from `ChargeSense` (bit 2),
/// `Footpad2` (bit 1), and `Footpad1` (bit 0) value/failure bitmasks.
#[cfg(any(test, target_os = "none"))]
#[inline(always)]
pub const fn decode_adc_bits(bits: u8, failed: u8) -> (Option<FootpadState>, Option<bool>) {
    let footpads = if failed & 3 != 0 {
        None
    } else {
        Some(match bits & 3 {
            1 => FootpadState::Left,
            2 => FootpadState::Right,
            3 => FootpadState::Both,
            _ => FootpadState::None,
        })
    };
    let pd2_high = if failed & 4 != 0 {
        None
    } else {
        Some(bits & 4 != 0)
    };
    (footpads, pd2_high)
}

/// A fresh poll carries the control inputs computed from that sample. After
/// the first miss, only the miss count remains, even while display data lives.
#[derive(Clone, Copy)]
enum Freshness {
    Unavailable,
    Cached(u8),
    Fresh(FreshInput),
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

impl FreshInput {
    #[inline(always)]
    const fn new(
        pads: FootpadState,
        stationary: bool,
        control_ok: bool,
        locked: bool,
        fault: bool,
    ) -> Self {
        let mut bits = pads.id() & 0x03;
        if stationary {
            bits |= FI_STATIONARY;
        }
        if control_ok {
            bits |= FI_CONTROL;
        }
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
        (self.0 & FI_STATIONARY != 0) && (self.0 & 0x03 == 0)
    }

    /// Return whether fresh telemetry and clear footpads permit parked display
    /// selection (`LIGHT_SAFE`), including strict `0`-ERPM generic VESC fallback.
    ///
    /// Separate from [`Self::allows_parked_actions`], which stays Refloat-only so
    /// generic VESC fallback never advances idle auto-shutdown.
    #[inline(always)]
    pub(super) const fn allows_parked_display(self) -> bool {
        (self.0 & FI_CONTROL != 0) && (self.0 & 0x03 == 0)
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
            freshness: Freshness::Unavailable,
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

    #[cfg(any(feature = "mercury", all(feature = "imu-probe", target_os = "none")))]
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
        match self.freshness {
            Freshness::Fresh(input) => input,
            // A missing reply cannot report a motor fault or authorize a one-tap shutdown.
            Freshness::Unavailable | Freshness::Cached(_) => FreshInput(0),
        }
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
        self.fresh_input().control_pads() == Some(FootpadState::None)
    }

    #[inline(always)]
    pub(super) const fn is_fresh(&self) -> bool {
        match self.freshness {
            Freshness::Fresh(_) => true,
            Freshness::Unavailable | Freshness::Cached(_) => false,
        }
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
    /// reply for its VESC-computed `battery_level` percentage while revoking
    /// parked/OTA permission if the reply reports motion, load, or a motor fault.
    pub(super) fn observe_battery_poll(&mut self, payload: Option<&[u8]>) -> Option<Percent> {
        let body = payload?;
        let pct = decode_values_selective_battery(body)?;
        self.comm.record_reply();
        if let Some(prefix) =
            body.first_chunk::<{ vesc_protocol::telemetry::VALUES_SETUP_LCM_PAYLOAD_LEN }>()
        {
            let input_current_ca = i32::from_be_bytes([prefix[5], prefix[6], prefix[7], prefix[8]]);
            let duty_permille = i16::from_be_bytes([prefix[9], prefix[10]]);
            let erpm = i32::from_be_bytes([prefix[11], prefix[12], prefix[13], prefix[14]]);
            let fault = prefix[19];
            let moving_or_loaded = erpm != 0
                || duty_permille != 0
                || input_current_ca.unsigned_abs() > lcm_core::PARKED_MAX_INPUT_CENTIAMPS;
            if moving_or_loaded || fault != 0 {
                let fault_bit = if fault != 0 { FI_FAULT } else { 0 };
                if let Freshness::Fresh(input) = &mut self.freshness {
                    input.0 = (input.0 & !(FI_STATIONARY | FI_CONTROL)) | fault_bit;
                }
                if moving_or_loaded {
                    self.missing_shutdown_blocked = true;
                }
            }
        }
        pct
    }

    /// Update cached footpad state immediately when a live `ADC1` sample reports
    /// contact during VESC fallback, revoking parked/OTA control until a fresh
    /// parked telemetry sample arrives.
    pub(super) fn note_adc_footpads(&mut self, pads: FootpadState) {
        if self.in_vesc_fallback() && !pads.is_clear() {
            if let Freshness::Fresh(input) = &mut self.freshness {
                input.0 = (input.0 & !(FI_STATIONARY | FI_CONTROL | 0x03))
                    | (pads.id() & 0x03)
                    | FI_PADS_ACTIVE;
            }
            self.missing_shutdown_blocked = true;
        }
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
        self.ingest(payload, adc_pads, |_, _| {})
    }

    /// Deliver the current reply once, while the complete decoded fields are available.
    #[inline(never)]
    pub(super) fn ingest(
        &mut self,
        payload: Option<&[u8]>,
        adc_pads: FootpadState,
        on_sample: impl FnOnce(&Telemetry, Option<Percent>),
    ) -> ShutdownEvidence {
        let mut sample = None;
        let (status, battery) = match payload {
            Some(p) => self.link.receive_sample(p, &mut sample),
            None => (ReceiveStatus::Error, None),
        };
        match status {
            ReceiveStatus::Sample => {
                self.comm.record_reply();
                let Some(telemetry) = sample.as_mut() else {
                    self.freshness = Freshness::Unavailable;
                    self.missing_shutdown_blocked = true;
                    return ShutdownEvidence::Unsafe;
                };
                let (stationary, control_ok, evidence) = match telemetry.source {
                    Source::Vesc => {
                        telemetry.pads = adc_pads;
                        let still = telemetry.erpm == 0
                            && telemetry.input_current.as_centiamps().unsigned_abs()
                                <= lcm_core::PARKED_MAX_INPUT_CENTIAMPS;
                        let evidence =
                            if telemetry.is_stationary_vesc_for_shutdown() && adc_pads.is_clear() {
                                ShutdownEvidence::Missing
                            } else {
                                ShutdownEvidence::Unsafe
                            };
                        (false, still, evidence)
                    }
                    Source::Refloat { .. } => {
                        let stationary = telemetry.is_stationary_for_menu();
                        let evidence = if stationary && telemetry.pads.is_clear() {
                            ShutdownEvidence::Parked
                        } else {
                            ShutdownEvidence::Unsafe
                        };
                        (stationary, stationary, evidence)
                    }
                };
                self.freshness = Freshness::Fresh(FreshInput::new(
                    telemetry.pads,
                    stationary,
                    control_ok,
                    is_disabled_refloat(telemetry),
                    telemetry.fault.is_some(),
                ));
                on_sample(telemetry, battery);
                self.current = Some(telemetry.display_sample());
                self.missing_shutdown_blocked = evidence == ShutdownEvidence::Unsafe;
                evidence
            }
            ReceiveStatus::Disabled => {
                self.clear_sample();
                self.comm.record_reply();
                self.freshness = Freshness::Unavailable;
                self.missing_evidence()
            }
            ReceiveStatus::Error => {
                self.comm.record_miss();
                self.freshness = match self.freshness {
                    Freshness::Fresh(_) => Freshness::Cached(1),
                    Freshness::Unavailable => Freshness::Unavailable,
                    Freshness::Cached(misses) => {
                        if misses + 1 < TELEMETRY_STALE_MISSES {
                            Freshness::Cached(misses + 1)
                        } else {
                            self.clear_sample();
                            Freshness::Unavailable
                        }
                    }
                };
                self.missing_evidence()
            }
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
