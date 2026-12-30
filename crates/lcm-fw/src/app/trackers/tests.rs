extern crate std;

use core::num::NonZeroU8;

use lcm_core::{
    Decivolts, FootpadState, LcmBrightness, Motion, Percent, RefloatFlags, RefloatState, Source,
    Telemetry,
};
use refloat_protocol::{
    LCM_POLL_HEADER, LcmExtension, LcmPollReply, LcmSample, Relay, encode_lcm_poll_reply,
};
use vesc_protocol::comm::COMM_GET_VALUES;
use vesc_protocol::telemetry::encode_imu_roll_pitch;

use super::{
    AdcState, ChargeState, ChargeTracker, FULL_CHARGE_DWELL_MS, IMU_STALE_MISSES, ImuTracker,
    TELEMETRY_STALE_MISSES, TelemetryAccess, TelemetryTracker, is_disabled_refloat,
};
use crate::power::ShutdownEvidence;

#[derive(Clone, Copy)]
struct RefloatSpec<'a> {
    state: RefloatState,
    pads: FootpadState,
    handtest: bool,
    fault: u8,
    duty_or_pitch: i8,
    erpm: i16,
    input_amps: i16,
    decivolts: u16,
    brightness: Option<LcmBrightness>,
    relay: &'a [u8],
}

impl Default for RefloatSpec<'_> {
    fn default() -> Self {
        Self {
            state: RefloatState::FaultStartup,
            pads: FootpadState::None,
            handtest: false,
            fault: 0,
            duty_or_pitch: 0,
            erpm: 0,
            input_amps: 0,
            decivolts: 600,
            brightness: None,
            relay: &[],
        }
    }
}

fn refloat_payload(spec: RefloatSpec<'_>) -> ([u8; 24], usize) {
    let flags = RefloatFlags {
        state: spec.state,
        footpad: spec.pads,
        handtest: spec.handtest,
    };
    let extension = match (spec.brightness, spec.relay.is_empty()) {
        (Some(brightness), _) => LcmExtension::Lighting {
            brightness,
            relay: Relay::try_new(spec.relay).unwrap(),
        },
        (None, false) => LcmExtension::Lighting {
            brightness: LcmBrightness::parse([100, 100, 20]).unwrap(),
            relay: Relay::try_new(spec.relay).unwrap(),
        },
        (None, true) => LcmExtension::None,
    };
    let sample = LcmSample::try_new(
        flags,
        spec.fault,
        spec.duty_or_pitch.to_le_bytes()[0],
        spec.erpm,
        spec.input_amps,
        Decivolts::try_new(spec.decivolts).unwrap(),
        extension,
    )
    .unwrap();
    let mut payload = [0u8; 24];
    let len = encode_lcm_poll_reply(&LcmPollReply::Active(sample), &mut payload).unwrap();
    (payload, len)
}

fn parked_payload() -> [u8; 12] {
    let (buf, len) = refloat_payload(RefloatSpec::default());
    buf[..len].try_into().unwrap()
}

fn riding_payload(duty: i8, fault: u8) -> [u8; 12] {
    let (buf, len) = refloat_payload(RefloatSpec {
        state: RefloatState::Running,
        fault,
        duty_or_pitch: duty,
        erpm: 500,
        input_amps: 2,
        ..RefloatSpec::default()
    });
    buf[..len].try_into().unwrap()
}

fn pads_payload(pads: FootpadState) -> [u8; 12] {
    let (buf, len) = refloat_payload(RefloatSpec {
        pads,
        ..RefloatSpec::default()
    });
    buf[..len].try_into().unwrap()
}

fn disabled_refloat_sample_payload() -> [u8; 12] {
    let (buf, len) = refloat_payload(RefloatSpec {
        state: RefloatState::Disabled,
        ..RefloatSpec::default()
    });
    buf[..len].try_into().unwrap()
}

fn vesc_values_payload(fault: u8, erpm: i32, input_centiamps: i32) -> [u8; 54] {
    let mut payload = [0u8; 54];
    payload[0] = COMM_GET_VALUES;
    payload[9..13].copy_from_slice(&input_centiamps.to_be_bytes());
    payload[21..23].copy_from_slice(&0i16.to_be_bytes()); // duty permille
    payload[23..27].copy_from_slice(&erpm.to_be_bytes());
    payload[27..29].copy_from_slice(&600i16.to_be_bytes()); // decivolts
    payload[53] = fault;
    payload
}

fn disabled_header_payload() -> [u8; 3] {
    LCM_POLL_HEADER
}

const ZERO_RAD: u32 = 0x0000_0000;
const NINETY_DEG_RAD: u32 = 0x3fc9_0fdb;
const NEG_NINETY_DEG_RAD: u32 = 0xbfc9_0fdb;

fn poll_refloat(tracker: &mut TelemetryTracker, payload: &[u8]) -> ShutdownEvidence {
    let _ = tracker.request(false);
    tracker.observe_poll(Some(payload))
}

fn enter_vesc_fallback(tracker: &mut TelemetryTracker) {
    // 3 missed Refloat probes trigger VESC GET_VALUES fallback on the 4th request.
    for _ in 0..3 {
        let _ = tracker.request(false);
        assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
    }
}

#[test]
fn telemetry_access_predicates_match_contract() {
    assert!(!TelemetryAccess::Unsafe.allows_parked_actions());
    assert_eq!(TelemetryAccess::Unsafe.stationary_pads(), None);
    for pads in [
        FootpadState::None,
        FootpadState::Left,
        FootpadState::Right,
        FootpadState::Both,
    ] {
        let access = TelemetryAccess::Stationary(pads);
        assert_eq!(access.stationary_pads(), Some(pads));
        assert_eq!(access.allows_parked_actions(), pads == FootpadState::None);
    }
}

#[test]
fn initial_state_is_unavailable_and_blocks_ota() {
    let tracker = TelemetryTracker::new();
    assert_eq!(tracker.current(), None);
    assert_eq!(tracker.fresh_current(), None);
    assert!(!tracker.allows_enter_ota());
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Missing);

    let input = tracker.fresh_input();
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
    assert!(!input.locked());
    assert!(!input.fault());
}

#[test]
fn fresh_input_maps_parked_pads_riding_and_fault_while_ignoring_opaque_relay() {
    let mut tracker = TelemetryTracker::new();
    let brightness = LcmBrightness::new(
        Percent::try_new(80).unwrap(),
        Percent::try_new(60).unwrap(),
        Percent::try_new(40).unwrap(),
    );
    let relay = [6u8];
    let (buf, len) = refloat_payload(RefloatSpec {
        brightness: Some(brightness),
        relay: &relay,
        ..RefloatSpec::default()
    });
    let evidence = poll_refloat(&mut tracker, &buf[..len]);
    assert_eq!(evidence, ShutdownEvidence::Parked);
    assert!(tracker.fresh_current().is_some());
    assert_eq!(tracker.current(), tracker.fresh_current().copied());
    assert!(tracker.allows_enter_ota());

    let input = tracker.fresh_input();
    assert_eq!(
        input.access(),
        TelemetryAccess::Stationary(FootpadState::None)
    );
    assert!(!input.locked());
    assert!(!input.fault());

    for pad_state in [FootpadState::Left, FootpadState::Right, FootpadState::Both] {
        let payload = pads_payload(pad_state);
        assert_eq!(
            poll_refloat(&mut tracker, &payload),
            ShutdownEvidence::Unsafe
        );
        let input = tracker.fresh_input();
        assert_eq!(input.access(), TelemetryAccess::Stationary(pad_state));
        assert!(!input.locked());
        assert!(!input.fault());
        assert!(!tracker.allows_enter_ota());
    }

    let riding = riding_payload(35, 7);
    assert_eq!(
        poll_refloat(&mut tracker, &riding),
        ShutdownEvidence::Unsafe
    );
    let input = tracker.fresh_input();
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
    assert!(!input.locked());
    assert!(input.fault());
    assert!(!tracker.allows_enter_ota());
}

#[test]
fn handtest_and_active_disabled_refloat_samples_match_existing_policy() {
    let mut tracker = TelemetryTracker::new();
    let (handtest, len) = refloat_payload(RefloatSpec {
        handtest: true,
        ..RefloatSpec::default()
    });
    assert_eq!(
        poll_refloat(&mut tracker, &handtest[..len]),
        ShutdownEvidence::Unsafe
    );
    let input = tracker.fresh_input();
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
    assert!(!input.locked());
    assert!(!tracker.allows_enter_ota());

    // Active Refloat sample carrying RefloatState::Disabled reports locked=true.
    let locked_payload = disabled_refloat_sample_payload();
    let evidence = poll_refloat(&mut tracker, &locked_payload);
    let sample = tracker.fresh_current().expect("active disabled sample");
    assert!(is_disabled_refloat(sample));
    let expected_parked = sample.is_safe_parked_for_shutdown();
    assert_eq!(
        evidence,
        if expected_parked {
            ShutdownEvidence::Parked
        } else {
            ShutdownEvidence::Unsafe
        }
    );
    let input = tracker.fresh_input();
    assert!(input.locked());
    assert_eq!(
        input.access(),
        if expected_parked {
            TelemetryAccess::Stationary(FootpadState::None)
        } else {
            TelemetryAccess::Unsafe
        }
    );
    assert_eq!(tracker.allows_enter_ota(), expected_parked);
}

#[test]
fn is_disabled_refloat_matches_only_refloat_disabled_source() {
    let base = Telemetry {
        source: Source::Vesc,
        motion: Motion::Parked { pitch: 0 },
        pads: FootpadState::None,
        fault: None,
        erpm: 0,
        input_current: lcm_core::CentiampCurrent::ZERO,
        decivolts: Decivolts::try_new(600).unwrap(),
    };
    assert!(!is_disabled_refloat(&base));

    for state in [
        RefloatState::FaultStartup,
        RefloatState::Running,
        RefloatState::Charging,
    ] {
        let mut t = base;
        t.source = Source::Refloat {
            state,
            handtest: false,
            brightness: None,
        };
        assert!(!is_disabled_refloat(&t));
    }

    let mut disabled = base;
    disabled.source = Source::Refloat {
        state: RefloatState::Disabled,
        handtest: false,
        brightness: None,
    };
    assert!(is_disabled_refloat(&disabled));
}

#[test]
fn disabled_header_differs_from_single_miss_and_preserves_guard() {
    let mut tracker = TelemetryTracker::new();
    let parked = parked_payload();
    assert_eq!(
        poll_refloat(&mut tracker, &parked),
        ShutdownEvidence::Parked
    );
    let disabled = disabled_header_payload();
    assert_eq!(
        poll_refloat(&mut tracker, &disabled),
        ShutdownEvidence::Missing
    );
    // Header-only Disabled expires cached telemetry immediately (unlike a single miss).
    assert_eq!(tracker.current(), None);
    assert_eq!(tracker.fresh_current(), None);
    assert!(!tracker.allows_enter_ota());

    // Next request switches straight to VESC GET_VALUES_SETUP_SELECTIVE.
    let tx = tracker.request(false);
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    let vesc_ok = vesc_values_payload(3, 0, 0);
    assert_eq!(
        tracker.observe_poll(Some(&vesc_ok)),
        ShutdownEvidence::Missing
    );
    let sample = tracker.fresh_current().expect("vesc fallback sample");
    assert_eq!(sample.source, Source::Vesc);
    assert_eq!(sample.fault, NonZeroU8::new(3));
    let input = tracker.fresh_input();
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
    assert!(!input.locked());
    assert!(input.fault());
    // Stationary VESC fallback with clear ADC pads allows manual shutdown (Missing) and OTA.
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Missing);
    assert!(tracker.allows_enter_ota());
}

#[test]
fn stale_expiry_retains_cached_until_timeout_and_never_wraps() {
    let mut tracker = TelemetryTracker::new();
    let parked = parked_payload();
    assert_eq!(
        poll_refloat(&mut tracker, &parked),
        ShutdownEvidence::Parked
    );
    let expected = tracker.fresh_current().copied();
    assert!(expected.is_some());

    // Miss #1 makes fresh_current None immediately, but keeps current cached.
    let _ = tracker.request(false);
    assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
    assert_eq!(tracker.fresh_current(), None);
    assert_eq!(tracker.current(), expected);

    let input = tracker.fresh_input();
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
    assert!(!input.locked());
    assert!(!input.fault());

    // Misses #2 through TELEMETRY_STALE_MISSES - 1 retain cached telemetry.
    for _ in 1..usize::from(TELEMETRY_STALE_MISSES - 1) {
        let _ = tracker.request(false);
        assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
        assert_eq!(tracker.fresh_current(), None);
        assert_eq!(tracker.current(), expected);
    }

    // Miss #TELEMETRY_STALE_MISSES clears cached telemetry.
    let _ = tracker.request(false);
    assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
    assert_eq!(tracker.current(), None);
    assert_eq!(tracker.fresh_current(), None);

    // Extra misses well past u8::MAX must never wrap back to fresh.
    for _ in 0..270 {
        let _ = tracker.request(false);
        assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
        assert_eq!(tracker.current(), None);
        assert_eq!(tracker.fresh_current(), None);
    }
}

#[test]
fn rejected_payloads_count_as_misses_without_clearing_cached_early_or_guard() {
    let mut tracker = TelemetryTracker::new();
    let riding = riding_payload(25, 0);
    assert_eq!(
        poll_refloat(&mut tracker, &riding),
        ShutdownEvidence::Unsafe
    );
    let cached = tracker.fresh_current().copied();
    assert!(cached.is_some());

    // Malformed payload while guard is blocked reports Unsafe (cached kept, fresh dropped).
    let _ = tracker.request(false);
    assert_eq!(
        tracker.observe_poll(Some(&[0xff, 0x00])),
        ShutdownEvidence::Unsafe
    );
    assert_eq!(tracker.fresh_current(), None);
    assert_eq!(tracker.current(), cached);
    assert!(!tracker.allows_enter_ota());

    // Unexpected VESC GET_VALUES reply to a Refloat request counts as miss #2.
    let vesc_reply = vesc_values_payload(0, 0, 0);
    let _ = tracker.request(false);
    assert_eq!(
        tracker.observe_poll(Some(&vesc_reply)),
        ShutdownEvidence::Unsafe
    );
    assert_eq!(tracker.fresh_current(), None);
    assert_eq!(tracker.current(), cached);
    assert!(!tracker.allows_enter_ota());
}

#[test]
fn sticky_riding_guard_persists_across_expiry_disabled_errors_and_vesc_until_parked() {
    let mut tracker = TelemetryTracker::new();
    let riding = riding_payload(40, 0);
    let parked = parked_payload();
    let disabled = disabled_header_payload();
    let vesc_ok = vesc_values_payload(0, 0, 0);

    // Riding blocks OTA and missing-telemetry shutdown.
    assert_eq!(
        poll_refloat(&mut tracker, &riding),
        ShutdownEvidence::Unsafe
    );
    assert!(!tracker.allows_enter_ota());

    // Header-only Disabled clears current and stays Unsafe while guard is blocked.
    assert_eq!(
        poll_refloat(&mut tracker, &disabled),
        ShutdownEvidence::Unsafe
    );
    assert_eq!(tracker.current(), None);
    assert!(!tracker.allows_enter_ota());

    // Stationary VESC fallback with clear ADC pads allows manual shutdown and OTA.
    let tx = tracker.request(false);
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll(Some(&vesc_ok)),
        ShutdownEvidence::Missing
    );
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Missing);
    assert!(tracker.allows_enter_ota());

    // Active local ADC footpad blocks OTA even with 0 ERPM / 0 A VESC telemetry.
    let tx = tracker.request(false);
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll_with_adc(Some(&vesc_ok), FootpadState::Left),
        ShutdownEvidence::Unsafe
    );
    assert!(!tracker.allows_enter_ota());

    // Moving VESC sample (above Motion::Parked threshold) blocks manual shutdown and OTA.
    let vesc_moving = vesc_values_payload(0, 150, 0);
    let tx = tracker.request(false);
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll(Some(&vesc_moving)),
        ShutdownEvidence::Unsafe
    );
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Unsafe);
    assert!(!tracker.allows_enter_ota());

    // Misses past stale expiry and u8::MAX still do not clear the guard.
    for _ in 0..270 {
        let _ = tracker.request(false);
        assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Unsafe);
        assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Unsafe);
        assert!(!tracker.allows_enter_ota());
    }
    assert_eq!(tracker.current(), None);

    // Stationary with active pads is unsafe and keeps guard blocked.
    let left_pad = pads_payload(FootpadState::Left);
    let mut cleared = false;
    for _ in 0..60 {
        let tx = tracker.request(false);
        if tx.get(2..5) == Some(LCM_POLL_HEADER.as_slice()) {
            assert_eq!(
                tracker.observe_poll(Some(&left_pad)),
                ShutdownEvidence::Unsafe
            );
            cleared = true;
            break;
        }
        assert_eq!(
            tracker.observe_poll(Some(&vesc_ok)),
            ShutdownEvidence::Missing
        );
    }
    assert!(cleared, "expected link to reprobe Refloat");
    assert!(!tracker.allows_enter_ota());

    // Fresh parked Refloat sample clears the sticky guard.
    assert_eq!(
        poll_refloat(&mut tracker, &parked),
        ShutdownEvidence::Parked
    );
    assert!(tracker.allows_enter_ota());

    // Missing after parked keeps OTA blocked while allowing manual shutdown.
    let _ = tracker.request(false);
    assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
    assert!(!tracker.allows_enter_ota());

    // Entering VESC fallback and receiving a 0-ERPM / <=1 A VESC sample with clear ADC pads
    // allows manual shutdown and OTA entry, while a subsequent miss blocks OTA again.
    enter_vesc_fallback(&mut tracker);
    let tx = tracker.request(false);
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll(Some(&vesc_ok)),
        ShutdownEvidence::Missing
    );
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Missing);
    assert!(tracker.allows_enter_ota());
    let _ = tracker.request(false);
    assert_eq!(tracker.observe_poll(None), ShutdownEvidence::Missing);
    assert!(!tracker.allows_enter_ota());
}

#[test]
fn vesc_fallback_defers_refloat_reprobe_while_menu_open() {
    let mut tracker = TelemetryTracker::new();
    let vesc_ok = vesc_values_payload(0, 0, 0);
    enter_vesc_fallback(&mut tracker);

    // Passing defer_reprobe = true (settings menu open) stays on VESC cmd 51 past 49 polls.
    for _ in 0..65 {
        let tx = tracker.request(true);
        assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
        assert_eq!(
            tracker.observe_poll(Some(&vesc_ok)),
            ShutdownEvidence::Missing
        );
        assert!(tracker.fresh_input().control_pads().is_some());
    }

    // Closing the menu resumes Refloat re-probe within two polls.
    let mut saw_refloat_probe = false;
    for _ in 0..3 {
        let tx = tracker.request(false);
        if tx.get(2..5) == Some(LCM_POLL_HEADER.as_slice()) {
            saw_refloat_probe = true;
            break;
        }
        let _ = tracker.observe_poll(Some(&vesc_ok));
    }
    assert!(
        saw_refloat_probe,
        "expected Refloat re-probe after menu closed"
    );
}

#[test]
fn imu_tracker_cadence_retention_rejection_and_expiry() {
    let mut imu = ImuTracker::new();
    assert!(!imu.lifted());
    assert!(!imu.rolled_on_side());
    assert!(!imu.roll_negative());

    // Valid negative-roll sample sets roll_negative until IMU_STALE_MISSES.
    let neg_roll = encode_imu_roll_pitch(NEG_NINETY_DEG_RAD, ZERO_RAD);
    imu.observe(Some(&neg_roll));
    assert!(imu.roll_negative());
    for _ in 0..usize::from(IMU_STALE_MISSES - 1) {
        imu.observe(None);
        assert!(imu.roll_negative());
    }
    imu.observe(None);
    assert!(!imu.roll_negative());

    // Valid lifted sample (pitch 90, roll 0).
    let lifted = encode_imu_roll_pitch(ZERO_RAD, NINETY_DEG_RAD);
    imu.observe(Some(&lifted));
    assert!(imu.lifted());
    assert!(!imu.rolled_on_side());
    assert!(!imu.roll_negative());

    // Retained across IMU_STALE_MISSES - 1 misses / invalid payloads.
    for _ in 0..usize::from(IMU_STALE_MISSES - 1) {
        imu.observe(None);
        assert!(imu.lifted());
    }
    // Expires on the IMU_STALE_MISSES-th consecutive miss.
    imu.observe(Some(&[0xff]));
    assert!(!imu.lifted());
    assert!(!imu.rolled_on_side());

    // Sustained roll requires 2 valid rolled samples; up to 3 misses preserve dwell.
    let rolled = encode_imu_roll_pitch(NINETY_DEG_RAD, ZERO_RAD);
    imu.observe(Some(&rolled));
    assert!(!imu.rolled_on_side());
    for _ in 0..usize::from(IMU_STALE_MISSES - 1) {
        imu.observe(None);
        assert!(!imu.rolled_on_side());
    }
    imu.observe(Some(&rolled));
    assert!(imu.rolled_on_side());

    // Level sample clears roll dwell immediately.
    let level = encode_imu_roll_pitch(ZERO_RAD, ZERO_RAD);
    imu.observe(Some(&level));
    assert!(!imu.lifted());
    assert!(!imu.rolled_on_side());

    // 4 consecutive misses after 1 rolled sample reset dwell completely.
    imu.observe(Some(&rolled));
    assert!(!imu.rolled_on_side());
    for _ in 0..usize::from(IMU_STALE_MISSES) {
        imu.observe(None);
    }
    imu.observe(Some(&rolled));
    assert!(!imu.rolled_on_side());
    imu.observe(Some(&rolled));
    assert!(imu.rolled_on_side());

    // First IMU_STALE_MISSES - 1 misses keep rolled_on_side true, miss IMU_STALE_MISSES clears it.
    for _ in 0..usize::from(IMU_STALE_MISSES - 1) {
        imu.observe(None);
        assert!(imu.rolled_on_side());
    }
    imu.observe(None);
    assert!(!imu.lifted());
    assert!(!imu.rolled_on_side());

    // Extra misses well past u8::MAX never wrap.
    for _ in 0..270 {
        imu.observe(None);
        assert!(!imu.lifted());
        assert!(!imu.rolled_on_side());
    }
}

fn telemetry_with(source: Source, decivolts: u16) -> Telemetry {
    Telemetry {
        source,
        motion: Motion::Parked { pitch: 0 },
        pads: FootpadState::None,
        fault: None,
        erpm: 0,
        input_current: lcm_core::CentiampCurrent::ZERO,
        decivolts: Decivolts::try_new(decivolts).unwrap(),
    }
}

#[test]
fn adc_state_is_two_bytes_and_defaults_low() {
    assert_eq!(core::mem::size_of::<AdcState>(), 2);
    let state = AdcState::default();
    assert_eq!(state.footpads, FootpadState::None);
    assert!(!state.pd2_high);
}

#[test]
fn charge_tracker_tracks_refloat_and_hw_charge_full_dwell_and_resets() {
    let mut tracker = ChargeTracker::new();
    assert_eq!(tracker.state(), ChargeState::None);

    let refloat_charging = telemetry_with(
        Source::Refloat {
            state: RefloatState::Charging,
            handtest: false,
            brightness: None,
        },
        600,
    );
    // Refloat Charging without full SoC stays Charging.
    assert_eq!(
        tracker.update(Some(&refloat_charging), false, false, FULL_CHARGE_DWELL_MS),
        ChargeState::Charging
    );
    // Unplugged + non-charging returns None.
    assert_eq!(
        tracker.update(None, false, true, FULL_CHARGE_DWELL_MS),
        ChargeState::None
    );

    // Hardware charger enters Charging immediately without telemetry.
    assert_eq!(
        tracker.update(None, true, false, 1_000),
        ChargeState::Charging
    );
    // Partial dwell at full SoC stays Charging.
    assert_eq!(
        tracker.update(None, true, true, 1_500),
        ChargeState::Charging
    );
    // SoC dip resets dwell.
    assert_eq!(
        tracker.update(None, true, false, 500),
        ChargeState::Charging
    );
    // Must accumulate the full 2,000 ms again after the dip.
    assert_eq!(
        tracker.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(tracker.update(None, true, true, 999), ChargeState::Charging);
    assert_eq!(tracker.update(None, true, true, 1), ChargeState::Full);
    // Stays Full across a SoC dip while still plugged in.
    assert_eq!(tracker.update(None, true, false, 500), ChargeState::Full);
    // Unplug resets state and dwell.
    assert_eq!(tracker.update(None, false, true, 500), ChargeState::None);
    assert_eq!(
        tracker.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(tracker.update(None, true, true, 1_000), ChargeState::Full);
}
