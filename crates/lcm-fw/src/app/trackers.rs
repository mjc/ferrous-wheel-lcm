//! Freshness-tracked telemetry, ADC fallback, charging, and IMU orientation state for [`super::App`].

use core::num::NonZeroU8;

use lcm_core::{
    FootpadState, Link, Percent, ReceiveStatus, RefloatState, Source, Telemetry,
    decode_values_selective,
    imu::{ImuFlags, decode_imu_flags},
};

use crate::power::{CommHealth, ShutdownEvidence};

// Count failed requests of each kind, independently of the frame cadence.
const TELEMETRY_STALE_MISSES: u8 = 20;

pub(super) const IMU_STALE_MISSES: u8 = 4;

/// Dwell time at full charge (`>= 99%`) before transitioning to [`ChargeState::Full`].
const FULL_CHARGE_DWELL_MS: u16 = 2_000;

const _: () = {
    assert!(TELEMETRY_STALE_MISSES >= 2);
    assert!(IMU_STALE_MISSES >= 2);
};

/// Decoded analog inputs from `ADC1` (`PC4`/`PD3` footpads and `PD2` charge sense).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdcState {
    /// Decoded local footpad contact state (`>= 2.5 V` threshold).
    pub footpads: FootpadState,
    /// Whether `PD2` (`ADC1 CH4`) reads at or above `3.0 V` (proving an ADV2 active-low pull-up).
    pub pd2_high: bool,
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
    /// Charging complete (`>= 99%` VESC SoC for `>= 2 s` while charging).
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
        telemetry: Option<&Telemetry>,
        charger_present: bool,
        is_full_soc: bool,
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
        if !refloat_charging && !charger_present {
            self.full_dwell_ms = 0;
            self.state = ChargeState::None;
            return ChargeState::None;
        }
        if is_full_soc {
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
    /// Sticky riding guard: `true` initially or after fresh parked/stationary telemetry;
    /// `false` after active riding, charging, footpads, handtest, or moving/loaded VESC.
    missing_shutdown_allowed: bool,
    comm: CommHealth,
}

impl TelemetryTracker {
    pub(super) fn new() -> Self {
        Self {
            link: Link::default(),
            current: None,
            freshness: SampleFreshness::Unavailable,
            missing_shutdown_allowed: true,
            comm: CommHealth::new(),
        }
    }

    pub(super) fn request(&mut self) -> &'static [u8] {
        self.link.request_universal()
    }

    pub(super) const fn in_vesc_fallback(&self) -> bool {
        self.link.in_vesc_fallback()
    }

    #[cfg(test)]
    pub(super) const fn current(&self) -> Option<Telemetry> {
        self.current
    }

    pub(super) const fn current_ref(&self) -> Option<&Telemetry> {
        self.current.as_ref()
    }

    pub(super) const fn fresh_current(&self) -> Option<&Telemetry> {
        match self.freshness {
            SampleFreshness::Fresh(_) => self.current.as_ref(),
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
        match (self.freshness, self.current.as_ref()) {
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
        if self.missing_shutdown_allowed {
            ShutdownEvidence::Missing
        } else {
            ShutdownEvidence::Unsafe
        }
    }

    /// Return whether an OTA control frame may be accepted right now.
    pub(super) fn allows_enter_ota(&self) -> bool {
        match self.freshness {
            SampleFreshness::Fresh(access) => access.allows_parked_actions(),
            SampleFreshness::Cached(_) | SampleFreshness::Unavailable => false,
        }
    }

    /// Decode a dedicated slow-slot `COMM_GET_VALUES_SETUP_SELECTIVE` (`cmd 51`)
    /// reply solely for its VESC-computed `battery_level` percentage without
    /// altering Refloat telemetry freshness or safety guards.
    pub(super) fn observe_battery_poll(&mut self, payload: Option<&[u8]>) -> Option<Percent> {
        let body = payload?;
        let (_, pct) = decode_values_selective(body).ok()?;
        self.comm.record_reply();
        pct
    }

    /// Ingest one non-IMU poll payload (with local ADC footpad fallback for
    /// generic VESC replies), returning shutdown evidence.
    #[inline(never)]
    pub(super) fn observe_poll_with_adc(
        &mut self,
        payload: Option<&[u8]>,
        adc_pads: FootpadState,
    ) -> ShutdownEvidence {
        let status = match payload {
            Some(p) => self.link.receive_body_into(p, &mut self.current),
            None => ReceiveStatus::Error,
        };
        match status {
            ReceiveStatus::Sample => {
                self.comm.record_reply();
                let mut access = TelemetryAccess::Unsafe;
                let mut allow_missing = false;
                let mut evidence = ShutdownEvidence::Unsafe;
                if let Some(telemetry) = self.current.as_mut() {
                    if let Source::Vesc = telemetry.source {
                        telemetry.pads = adc_pads;
                        if telemetry.is_stationary_vesc_for_shutdown() && adc_pads.is_clear() {
                            allow_missing = true;
                            evidence = ShutdownEvidence::Missing;
                        }
                    } else if telemetry.is_stationary_for_menu() {
                        access = TelemetryAccess::Stationary(telemetry.pads);
                        if telemetry.pads.is_clear() {
                            allow_missing = true;
                            evidence = ShutdownEvidence::Parked;
                        }
                    }
                }
                self.freshness = SampleFreshness::Fresh(access);
                self.missing_shutdown_allowed = allow_missing;
                evidence
            }
            ReceiveStatus::Disabled => {
                self.comm.record_reply();
                self.freshness = SampleFreshness::Unavailable;
                self.missing_evidence()
            }
            ReceiveStatus::Error => {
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
/// Uses a 2-sample side-roll dwell (`~2.4 s` at the 1.2 s interleaved IMU cadence).
/// `misses == IMU_STALE_MISSES` represents the initial/expired state with
/// `orientation` and all output flags cleared.
/// Previous-sample side-roll bit in `ImuTracker::flags` (2 consecutive ticks = 1 bit).
const IMU_PREV_SIDE_ROLL: u8 = 1 << 3;

/// 2-byte packed orientation tracker backed by IEEE-754 integer bit-range decoding.
pub(super) struct ImuTracker {
    /// Bit 0: lifted, bit 1: rolled_on_side, bit 2: roll_negative, bit 3: prev_side_roll.
    flags: u8,
    misses: u8,
}

const _: () = assert!(core::mem::size_of::<ImuTracker>() == 2);

impl ImuTracker {
    pub(super) const fn new() -> Self {
        Self {
            flags: 0,
            misses: IMU_STALE_MISSES,
        }
    }

    #[cfg(test)]
    pub(super) const fn lifted(&self) -> bool {
        self.flags & ImuFlags::LIFTED != 0
    }

    #[cfg(test)]
    pub(super) const fn rolled_on_side(&self) -> bool {
        self.flags & ImuFlags::SIDE_ROLL != 0
    }

    #[cfg(test)]
    pub(super) const fn roll_negative(&self) -> bool {
        self.flags & ImuFlags::ROLL_NEGATIVE != 0
    }

    /// Return the three orientation bits (`LIFTED | SIDE_ROLL | ROLL_NEGATIVE`)
    /// already aligned to bits `0..=2` of [`super::lighting::LightingInput::flags`].
    #[inline(always)]
    pub(super) const fn light_flags(&self) -> u8 {
        self.flags & (ImuFlags::LIFTED | ImuFlags::SIDE_ROLL | ImuFlags::ROLL_NEGATIVE)
    }

    #[inline(never)]
    pub(super) fn observe(&mut self, payload: Option<&[u8]>) {
        if let Some(decoded) = payload.and_then(decode_imu_flags) {
            self.misses = 0;
            let mut next = decoded.bits() & (ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
            if decoded.is_side_roll() {
                next |= IMU_PREV_SIDE_ROLL;
                if self.flags & IMU_PREV_SIDE_ROLL != 0 {
                    next |= ImuFlags::SIDE_ROLL;
                }
            }
            self.flags = next;
        } else if self.misses < IMU_STALE_MISSES {
            self.misses += 1;
            if self.misses == IMU_STALE_MISSES {
                self.flags = 0;
            }
        }
    }
}

pub(super) fn is_disabled_refloat(telemetry: &Telemetry) -> bool {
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
