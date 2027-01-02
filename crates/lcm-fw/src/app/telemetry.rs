//! Freshness-tracked telemetry and ADC input.

use crate::power::{CommHealth, ShutdownEvidence};
use core::num::NonZeroU8;
use lcm_core::{
    DisplaySample, FootpadState, Link, Percent, Reply, Source, Telemetry,
    decode_values_selective_battery,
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

/// A reading can authorize controls only until the next telemetry poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reading<'a> {
    display: &'a DisplaySample,
    access: Access,
}

/// The five outcomes of a live poll. A pad can operate the menu while
/// preventing both deliberate and automatic shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Blocked,
    ManualOnly,
    ControlsWithContact,
    VescStopped,
    RefloatParked,
}

impl From<&Telemetry> for Access {
    #[inline(never)]
    fn from(sample: &Telemetry) -> Self {
        use lcm_core::Motion;
        match (sample.source, sample.motion, sample.erpm, sample.pads) {
            (Source::Vesc, Motion::Parked { .. }, 0, FootpadState::None) => Self::VescStopped,
            (Source::Vesc, Motion::Parked { .. }, 0, _) => Self::ControlsWithContact,
            (Source::Vesc, Motion::Parked { .. }, _, FootpadState::None) => Self::ManualOnly,
            (Source::Refloat { .. }, _, _, pads) if sample.is_stationary_for_menu() => match pads {
                FootpadState::None => Self::RefloatParked,
                _ => Self::ControlsWithContact,
            },
            _ => Self::Blocked,
        }
    }
}

impl Access {
    fn shutdown_evidence(self) -> ShutdownEvidence {
        match self {
            Self::Blocked | Self::ControlsWithContact => ShutdownEvidence::Unsafe,
            Self::ManualOnly | Self::VescStopped => ShutdownEvidence::Missing,
            Self::RefloatParked => ShutdownEvidence::Parked,
        }
    }
}

impl Reading<'_> {
    pub(super) fn pads(self) -> FootpadState {
        self.display.pads
    }

    pub(super) fn control_pads(self) -> Option<FootpadState> {
        use Access::*;
        match self.access {
            VescStopped | RefloatParked | ControlsWithContact => Some(self.pads()),
            Blocked | ManualOnly => None,
        }
    }

    pub(super) fn allows_parked_actions(self) -> bool {
        self.access == Access::RefloatParked
    }

    /// Return whether fresh telemetry and clear footpads permit parked display
    /// selection (`LIGHT_SAFE`), including strict `0`-ERPM generic VESC fallback.
    ///
    /// Separate from [`Self::allows_parked_actions`], which stays Refloat-only so
    /// generic VESC fallback never advances idle auto-shutdown.
    pub(super) fn allows_parked_display(self) -> bool {
        matches!(self.access, Access::VescStopped | Access::RefloatParked)
    }

    pub(super) fn locked(self) -> bool {
        is_disabled_refloat(self.display)
    }
    pub(super) fn fault(self) -> bool {
        self.display.fault.is_some()
    }
}

/// Once a reply is missed we can retain a veto, never proof of parking.
#[derive(Clone, Copy)]
enum ShutdownGuard {
    Clear,
    Blocked,
}

impl ShutdownGuard {
    fn evidence(self) -> ShutdownEvidence {
        match self {
            Self::Clear => ShutdownEvidence::Missing,
            Self::Blocked => ShutdownEvidence::Unsafe,
        }
    }
}

#[derive(Clone, Copy)]
enum Reception {
    Live {
        sample: DisplaySample,
        access: Access,
    },
    Cached {
        sample: DisplaySample,
        remaining: NonZeroU8,
    },
    Unavailable,
}

impl Reception {
    fn on_miss(&mut self) {
        const CACHE_LIFETIME: NonZeroU8 = NonZeroU8::new(TELEMETRY_STALE_MISSES - 1).unwrap();
        match self {
            Self::Live { sample, .. } => {
                *self = Self::Cached {
                    sample: *sample,
                    remaining: CACHE_LIFETIME,
                };
            }
            Self::Cached { remaining, .. } => match NonZeroU8::new(remaining.get() - 1) {
                Some(next) => *remaining = next,
                None => *self = Self::Unavailable,
            },
            Self::Unavailable => {}
        }
    }
}

pub(super) enum PollOutcome<'a> {
    Sample {
        evidence: ShutdownEvidence,
        telemetry: &'a Telemetry,
        battery: Option<Percent>,
        #[cfg(feature = "pixel-stream")]
        relay: Option<lcm_core::RgbRelay<'a>>,
    },
    Missed(ShutdownEvidence),
}

#[cfg(test)]
impl PollOutcome<'_> {
    pub(super) const fn evidence(&self) -> ShutdownEvidence {
        match *self {
            Self::Sample { evidence, .. } | Self::Missed(evidence) => evidence,
        }
    }
}

/// Freshness-tracked Refloat/VESC telemetry with sticky riding guard and comm health.
pub(super) struct TelemetryTracker {
    reception: Reception,
    link: Link<()>,
    guard: ShutdownGuard,
    comm: CommHealth,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            reception: Reception::Unavailable,
            link: Link::streaming(),
            guard: ShutdownGuard::Clear,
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
    pub(super) fn current(&self) -> Option<DisplaySample> {
        self.display().copied()
    }

    #[cfg(any(feature = "mercury", all(feature = "imu-probe", target_os = "none")))]
    pub(super) fn is_riding(&self) -> bool {
        self.live()
            .is_some_and(|r| matches!(r.display.motion, lcm_core::Motion::Riding { .. }))
    }

    pub(super) fn display(&self) -> Option<&DisplaySample> {
        match &self.reception {
            Reception::Live { sample, .. } | Reception::Cached { sample, .. } => Some(sample),
            Reception::Unavailable => None,
        }
    }

    pub(super) fn live(&self) -> Option<Reading<'_>> {
        match &self.reception {
            Reception::Live { sample, access } => Some(Reading {
                display: sample,
                access: *access,
            }),
            Reception::Cached { .. } | Reception::Unavailable => None,
        }
    }

    #[cfg(test)]
    pub(super) fn fresh_current(&self) -> Option<&DisplaySample> {
        self.live().map(|r| r.display)
    }

    pub(super) const fn comm_timeout_fault(&self) -> bool {
        self.comm.comm_timeout_fault()
    }

    fn missing_evidence(&self) -> ShutdownEvidence {
        self.guard.evidence()
    }

    pub(super) fn allows_fault_kill(&self) -> bool {
        self.missing_evidence() != ShutdownEvidence::Unsafe
    }

    pub(super) fn allows_enter_ota(&self) -> bool {
        self.live().and_then(Reading::control_pads) == Some(FootpadState::None)
    }

    pub(super) fn is_fresh(&self) -> bool {
        self.live().is_some()
    }

    #[cfg(test)]
    pub(super) fn is_stationary_for_settings(&self) -> bool {
        self.live().and_then(Reading::control_pads).is_some()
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

    #[cfg(test)]
    pub(super) fn observe_poll_with_adc(
        &mut self,
        payload: Option<&[u8]>,
        adc_pads: FootpadState,
    ) -> ShutdownEvidence {
        let mut slot = None;
        self.ingest(payload, adc_pads, &mut slot).evidence()
    }

    /// Decode one poll into `slot`, update tracker freshness and safety guards,
    /// and borrow any accepted sample while the UART buffer is live.
    pub(super) fn ingest<'a>(
        &mut self,
        payload: Option<&'a [u8]>,
        adc_pads: FootpadState,
        slot: &'a mut Option<Telemetry>,
    ) -> PollOutcome<'a> {
        match payload.and_then(|body| self.link.receive(body, slot)) {
            Some(Reply::Sample {
                telemetry,
                battery,
                relay: _relay,
            }) => {
                self.comm.record_reply();
                if telemetry.source == Source::Vesc {
                    telemetry.pads = adc_pads;
                }
                let access = Access::from(&*telemetry);
                let evidence = access.shutdown_evidence();
                let sample = telemetry.display_sample();
                self.reception = Reception::Live { sample, access };
                self.guard = if evidence == ShutdownEvidence::Unsafe {
                    ShutdownGuard::Blocked
                } else {
                    ShutdownGuard::Clear
                };
                PollOutcome::Sample {
                    evidence,
                    telemetry,
                    battery,
                    #[cfg(feature = "pixel-stream")]
                    relay: _relay,
                }
            }
            Some(Reply::Disabled) => {
                self.comm.record_reply();
                self.reception = Reception::Unavailable;
                PollOutcome::Missed(self.guard.evidence())
            }
            None => {
                self.comm.record_miss();
                self.reception.on_miss();
                PollOutcome::Missed(self.guard.evidence())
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
