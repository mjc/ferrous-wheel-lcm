//! Freshness-tracked telemetry, ADC fallback, charging, and IMU orientation state for [`super::App`].

use lcm_core::{
    DisplaySample, FootpadState, Link, Percent, ReceiveStatus, RefloatState, Source, Telemetry,
    decode_values_selective_battery,
    imu::{ImuFlags, decode_imu_flags},
};

use crate::power::{CommHealth, ShutdownEvidence};
use lcm_protocol::settings::{
    GUARD_FAULT_ACTIVE, GUARD_LOCKED, GUARD_PADS_ACTIVE, GUARD_STATIONARY,
};

// Count failed requests of each kind, independently of the frame cadence.
const TELEMETRY_STALE_MISSES: u8 = 20;

pub(super) const IMU_STALE_MISSES: u8 = 4;

/// Dwell time at full charge (`>= 99%`) before transitioning to [`ChargeState::Full`].
const FULL_CHARGE_DWELL_MS: u16 = 2_000;
/// Interval between single-pip reminders while staying plugged in at full charge (1 hour).
pub(super) const FULL_CHARGE_REMINDER_SECS: u16 = 3_600;
const FULL_REMIND_TICKS_20MS: u8 = 50;
#[cfg(not(target_os = "none"))]
const FULL_REMIND_SUB_MS: u16 = 1_000;
/// Minimum smoothed pack-voltage drop (`1/64 dV`) from `doze_ref_q6` before
/// counting toward idle auto-shutdown (`192` = `3.0 dV` = `0.3 V`).
const VOLTAGE_DROP_THRESHOLD_Q6: u32 = 192;
/// Hysteresis recovery threshold (`64` = `1.0 dV` = `0.1 V`): clear sustained-drop
/// dwell once voltage recovers within `0.1 V` of `doze_ref_q6`.
const VOLTAGE_DROP_CLEAR_Q6: u32 = 64;
/// Raw pack-voltage step (`0.3 V`) above the dozing trough that identifies a
/// charger top-up pulse (live PintV pulses `+0.4..+0.5 V` every ~5 s) or slow
/// charger re-trigger cycle.
const CHARGER_RISE_STEP_DV: u16 = 3;
/// Consecutive telemetry polls (`~250 ms`) above `doze_min_dv + 0.3 V` required
/// to confirm a charger pulse/top-up while rejecting single-sample ADC glitches.
const CHARGER_RISE_CONSEC_POLLS: u8 = 3;
/// Consecutive telemetry polls (`~7 s`) below the drop threshold required before
/// permitting idle auto-shutdown (strictly longer than the ~5 s PintV top-up period).
const VOLTAGE_DROP_CONFIRM_POLLS: u8 = 80;

/// Universal pack-voltage drop gate preventing idle auto-shutdown while a charger
/// holds, raises, or periodically top-up pulses pack voltage (works on PintV, XRV,
/// GTV, ADV2, and custom packs without requiring a dedicated hardware charge-sense pin).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct VoltageDropWatch {
    avg_q6: u32,
    doze_ref_q6: u32,
    doze_min_dv: u16,
    rise_streak: u8,
    drop_dwell: u8,
}

const _: () = assert!(core::mem::size_of::<VoltageDropWatch>() == 12);

impl VoltageDropWatch {
    pub(super) const fn new() -> Self {
        Self {
            avg_q6: 0,
            doze_ref_q6: 0,
            doze_min_dv: 0,
            rise_streak: 0,
            drop_dwell: 0,
        }
    }

    /// Observe one fresh pack-voltage sample and return `true` when a sustained
    /// upward voltage step while dozing confirms a charger pulse or top-up cycle.
    pub(super) fn observe(&mut self, decivolts: u16, dozing: bool) -> bool {
        let dv = u32::from(decivolts);
        if self.avg_q6 == 0 {
            self.avg_q6 = dv << 6;
        } else {
            self.avg_q6 = self.avg_q6 - ((self.avg_q6 + 32) >> 6) + dv;
        }
        if !dozing || self.doze_ref_q6 == 0 {
            self.doze_ref_q6 = self.avg_q6;
            self.doze_min_dv = decivolts;
            self.rise_streak = 0;
            self.drop_dwell = 0;
            return false;
        }
        if decivolts < self.doze_min_dv {
            self.doze_min_dv = decivolts;
            self.rise_streak = 0;
        } else if decivolts >= self.doze_min_dv.saturating_add(CHARGER_RISE_STEP_DV) {
            self.rise_streak = self.rise_streak.saturating_add(1);
            if self.rise_streak >= CHARGER_RISE_CONSEC_POLLS {
                // Confirmed charger pulse or top-up: re-anchor to the current smoothed
                // level (clearing any stale CV peak) and reset the trough + drop dwell.
                self.doze_ref_q6 = self.avg_q6;
                self.doze_min_dv = decivolts;
                self.rise_streak = 0;
                self.drop_dwell = 0;
                return true;
            }
        } else {
            self.rise_streak = 0;
        }
        // Ratchet upward while dozing so charging up without PD2/Refloat::Charging
        // tracks the new peak and shuts down promptly after unplugging.
        self.doze_ref_q6 = self.doze_ref_q6.max(self.avg_q6);
        if self.avg_q6 + VOLTAGE_DROP_THRESHOLD_Q6 < self.doze_ref_q6 {
            if self.drop_dwell < VOLTAGE_DROP_CONFIRM_POLLS {
                self.drop_dwell += 1;
            }
        } else if self.avg_q6 + VOLTAGE_DROP_CLEAR_Q6 >= self.doze_ref_q6 {
            self.drop_dwell = 0;
        }
        false
    }

    pub(super) const fn has_dropped(&self) -> bool {
        self.drop_dwell >= VOLTAGE_DROP_CONFIRM_POLLS
    }
}

const _: () = {
    assert!(TELEMETRY_STALE_MISSES >= 2);
    assert!(IMU_STALE_MISSES >= 2);
    assert!(FULL_REMIND_TICKS_20MS == 50);
    assert!(FULL_CHARGE_REMINDER_SECS == 225 << 4);
};

/// Decoded analog inputs from `ADC1` (`PC4`/`PD3` footpads and `PD2` charge sense).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdcState {
    /// Decoded local footpad contact state (`>= 2.5 V` threshold).
    pub footpads: FootpadState,
    /// Whether `PD2` (`ADC1 CH4`) reads at or above `2.5 V` (used as evidence of an ADV2 active-low pull-up).
    pub pd2_high: bool,
}

const _: () = assert!(core::mem::size_of::<AdcState>() == 2);

/// Hardware + Refloat charging display state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ChargeState {
    /// Not charging.
    #[default]
    None,
    /// Actively charging (Refloat `Charging` or ADV2 `PD2 < 2.5 V`).
    Charging,
    /// Charging complete (`>= 99%` VESC SoC for `>= 2 s` while charging).
    Full,
}

/// Tracks hardware (`PD2`) + Refloat charging state and full-charge dwell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ChargeTracker {
    full_dwell_ms: u16,
    full_remind_secs: u16,
    full_remind_ticks: u8,
    #[cfg(not(target_os = "none"))]
    full_remind_sub_ms: u16,
    state: ChargeState,
}

impl ChargeTracker {
    pub(super) const fn new() -> Self {
        Self {
            full_dwell_ms: 0,
            full_remind_secs: 0,
            full_remind_ticks: 0,
            #[cfg(not(target_os = "none"))]
            full_remind_sub_ms: 0,
            state: ChargeState::None,
        }
    }

    pub(super) const fn state(&self) -> ChargeState {
        self.state
    }

    /// Clear full-charge evidence when the SoC source expires while plugged in.
    pub(super) fn expire_full_soc(&mut self) {
        self.full_dwell_ms = 0;
        self.reset_reminder();
        if self.state == ChargeState::Full {
            self.state = ChargeState::Charging;
        }
    }

    fn reset_reminder(&mut self) {
        self.full_remind_ticks = 0;
        #[cfg(not(target_os = "none"))]
        {
            self.full_remind_sub_ms = 0;
        }
        self.full_remind_secs = 0;
    }

    fn tick_reminder_20ms(&mut self) {
        let ticks = self.full_remind_ticks + 1;
        if ticks >= FULL_REMIND_TICKS_20MS {
            self.full_remind_ticks = 0;
            self.full_remind_secs = self.full_remind_secs.saturating_add(1);
        } else {
            self.full_remind_ticks = ticks;
        }
    }

    #[cfg(not(target_os = "none"))]
    fn tick_reminder_ms(&mut self, dt_ms: u16) {
        let sub = u32::from(self.full_remind_sub_ms) + u32::from(dt_ms);
        let period = u32::from(FULL_REMIND_SUB_MS);
        let secs = u16::try_from(sub / period).unwrap_or(u16::MAX);
        self.full_remind_sub_ms = u16::try_from(sub % period).unwrap_or(0);
        self.full_remind_secs = self.full_remind_secs.saturating_add(secs);
    }

    pub(super) fn take_full_reminder(&mut self) -> bool {
        if self.state == ChargeState::Full && self.full_remind_secs >= FULL_CHARGE_REMINDER_SECS {
            self.full_remind_secs -= FULL_CHARGE_REMINDER_SECS;
            true
        } else {
            false
        }
    }

    #[inline(never)]
    pub(super) fn update_20ms(
        &mut self,
        telemetry: Option<&DisplaySample>,
        charger_present: bool,
        is_full_soc: bool,
    ) -> ChargeState {
        #[cfg(target_os = "none")]
        {
            self.update_inner(telemetry, charger_present, is_full_soc, 20)
        }
        #[cfg(not(target_os = "none"))]
        {
            self.update_inner(telemetry, charger_present, is_full_soc, 20, None)
        }
    }

    #[cfg(not(target_os = "none"))]
    pub(super) fn update(
        &mut self,
        telemetry: Option<&DisplaySample>,
        charger_present: bool,
        is_full_soc: bool,
        dt_ms: u16,
    ) -> ChargeState {
        self.update_inner(telemetry, charger_present, is_full_soc, dt_ms, Some(dt_ms))
    }

    #[inline(always)]
    fn update_inner(
        &mut self,
        telemetry: Option<&DisplaySample>,
        charger_present: bool,
        is_full_soc: bool,
        dt_ms: u16,
        #[cfg(not(target_os = "none"))] variable_ms: Option<u16>,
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
            self.reset_reminder();
            self.state = ChargeState::None;
            return ChargeState::None;
        }
        // Full survives brief SoC dips. Unplugging or stale SoC clears the latch.
        if self.state == ChargeState::Full {
            #[cfg(not(target_os = "none"))]
            if let Some(ms) = variable_ms {
                self.tick_reminder_ms(ms);
            } else {
                self.tick_reminder_20ms();
            }
            #[cfg(target_os = "none")]
            {
                self.tick_reminder_20ms();
            }
        } else {
            self.full_dwell_ms = if is_full_soc {
                self.full_dwell_ms.saturating_add(dt_ms)
            } else {
                0
            };
            self.state = if self.full_dwell_ms >= FULL_CHARGE_DWELL_MS {
                ChargeState::Full
            } else {
                ChargeState::Charging
            };
        }
        self.state
    }
}

/// Fresh telemetry legality for parked shortcuts, idle display, and menu navigation.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TelemetryAccess {
    /// Missing, stale, VESC fallback, or non-stationary Refloat reading.
    Unsafe,
    /// A fresh, stationary sample carries the original contact state.
    Stationary(FootpadState),
}

#[cfg(test)]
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

    #[cfg(test)]
    pub(super) const fn access(self) -> TelemetryAccess {
        if self.0 & FI_STATIONARY != 0 {
            TelemetryAccess::Stationary(self.pads())
        } else {
            TelemetryAccess::Unsafe
        }
    }

    #[inline(always)]
    pub(super) const fn allows_parked_actions(self) -> bool {
        (self.0 & FI_STATIONARY != 0) && (self.0 & 0x03 == 0)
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
    // Property tests compare the derived access bits against the original
    // values, which are deliberately unavailable to production consumers.
    #[cfg(test)]
    observed: Option<Telemetry>,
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
            #[cfg(test)]
            observed: None,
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
    pub(super) fn current(&self) -> Option<Telemetry> {
        assert_eq!(
            self.current,
            self.observed.as_ref().map(Telemetry::display_sample)
        );
        self.observed
    }

    pub(super) const fn current_ref(&self) -> Option<&DisplaySample> {
        self.current.as_ref()
    }

    #[cfg(test)]
    pub(super) const fn fresh_current(&self) -> Option<&Telemetry> {
        if self.is_fresh() {
            self.observed.as_ref()
        } else {
            None
        }
    }

    pub(super) const fn comm_timeout_fault(&self) -> bool {
        self.comm.comm_timeout_fault()
    }

    #[cfg(not(target_os = "none"))]
    pub(super) fn tick_comm_ms(&mut self, dt_ms: u32) {
        self.comm.tick_ms(dt_ms);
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
        #[cfg(test)]
        {
            self.observed = None;
        }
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
                            && telemetry.input_current.as_centiamps().unsigned_abs() <= 100;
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
                #[cfg(test)]
                {
                    self.observed = sample;
                }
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
    /// Remaining missed IMU slots before flags expire (`0` = stale/initial, all-zero).
    fresh_left: u8,
}

const _: () = assert!(core::mem::size_of::<ImuTracker>() == 2);

impl ImuTracker {
    pub(super) const fn new() -> Self {
        Self {
            flags: 0,
            fresh_left: 0,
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
            self.fresh_left = IMU_STALE_MISSES;
            let mut next = decoded.bits() & (ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
            if decoded.is_side_roll() {
                next |= IMU_PREV_SIDE_ROLL;
                if self.flags & IMU_PREV_SIDE_ROLL != 0 {
                    next |= ImuFlags::SIDE_ROLL;
                }
            }
            self.flags = next;
        } else if let Some(next) = self.fresh_left.checked_sub(1) {
            self.fresh_left = next;
            if next == 0 {
                self.flags = 0;
            }
        }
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
