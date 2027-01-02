extern crate std;

use crate::tests::strategies::{arb_brightness, arb_footpad, arb_refloat_state};
use core::num::NonZeroU8;

use lcm_core::{
    Decivolts, FootpadState, LcmBrightness, Motion, RefloatFlags, RefloatState, Source, Telemetry,
};
use proptest::prelude::*;
use refloat_protocol::{
    LCM_POLL_HEADER, LcmExtension, LcmPollReply, LcmSample, Relay, encode_lcm_poll_reply,
};
use vesc_protocol::comm::COMM_GET_VALUES;

use super::{AdcState, TELEMETRY_STALE_MISSES, TelemetryTracker, is_disabled_refloat};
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

#[derive(Debug, Clone)]
enum TrackerEvent {
    Refloat {
        state: RefloatState,
        pads: FootpadState,
        handtest: bool,
        fault: u8,
        duty_or_pitch: i8,
        erpm: i16,
        input_amps: i16,
        decivolts: u16,
        brightness: Option<LcmBrightness>,
        relay: std::vec::Vec<u8>,
    },
    DisabledHeader,
    Vesc {
        fault: u8,
        erpm: i32,
        input_centiamps: i32,
        adc_pads: FootpadState,
    },
    Miss,
    Malformed(std::vec::Vec<u8>),
    BatteryPoll(u16),
}

fn arb_tracker_event() -> impl Strategy<Value = TrackerEvent> {
    prop_oneof![
        4 => (
            arb_refloat_state(),
            arb_footpad(),
            any::<bool>(),
            0u8..=15u8,
            0i8..=100i8,
            prop_oneof![Just(0i16), -20i16..=20i16, -2000i16..=2000i16],
            prop_oneof![Just(0i16), -2i16..=2i16, -50i16..=50i16],
            400u16..=900u16,
            prop::option::of(arb_brightness()),
            prop::collection::vec(any::<u8>(), 0..=8usize),
        ).prop_map(|(state, pads, handtest, fault, duty_or_pitch, erpm, input_amps, decivolts, brightness, relay)| {
            TrackerEvent::Refloat {
                state,
                pads,
                handtest,
                fault,
                duty_or_pitch,
                erpm,
                input_amps,
                decivolts,
                brightness,
                relay,
            }
        }),
        1 => Just(TrackerEvent::DisabledHeader),
        3 => (
            0u8..=15u8,
            prop_oneof![Just(0i32), -200i32..=200i32, -2000i32..=2000i32],
            prop_oneof![Just(0i32), -150i32..=150i32, -500i32..=500i32],
            arb_footpad(),
        ).prop_map(|(fault, erpm, input_centiamps, adc_pads)| TrackerEvent::Vesc {
            fault,
            erpm,
            input_centiamps,
            adc_pads,
        }),
        2 => Just(TrackerEvent::Miss),
        1 => prop::collection::vec(any::<u8>(), 0..=6usize).prop_map(TrackerEvent::Malformed),
        1 => (0u16..=1000u16).prop_map(TrackerEvent::BatteryPoll),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn fresh_input_bit_packing_round_trips(
        pads in arb_footpad(),
        stationary in any::<bool>(),
        control_ok in any::<bool>(),
        locked in any::<bool>(),
        fault in any::<bool>(),
    ) {
        let fi = super::FreshInput::new(pads, stationary, control_ok, locked, fault);
        prop_assert_eq!(fi.pads(), pads);
        prop_assert_eq!(fi.allows_parked_actions(), stationary && pads.is_clear());
        prop_assert_eq!(fi.allows_parked_display(), control_ok && pads.is_clear());
        prop_assert_eq!(fi.control_pads(), control_ok.then_some(pads));
        prop_assert_eq!(fi.locked(), locked);
        prop_assert_eq!(fi.fault(), fault);
    }

    #[test]
    fn fresh_input_maps_parked_pads_riding_and_fault_while_ignoring_opaque_relay(
        state in arb_refloat_state(),
        pads in arb_footpad(),
        handtest in any::<bool>(),
        fault in 0u8..=15u8,
        duty_or_pitch in 0i8..=100i8,
        erpm in prop_oneof![Just(0i16), -2000i16..=2000i16],
        input_amps in prop_oneof![Just(0i16), -50i16..=50i16],
        decivolts in 400u16..=900u16,
        brightness in prop::option::of(arb_brightness()),
        relay in prop::collection::vec(any::<u8>(), 0..=8usize),
    ) {
        let mut t_plain = TelemetryTracker::new();
        let mut t_relay = TelemetryTracker::new();
        let (buf_plain, len_plain) = refloat_payload(RefloatSpec {
            state,
            pads,
            handtest,
            fault,
            duty_or_pitch,
            erpm,
            input_amps,
            decivolts,
            brightness,
            relay: &[],
        });
        let (buf_relay, len_relay) = refloat_payload(RefloatSpec {
            state,
            pads,
            handtest,
            fault,
            duty_or_pitch,
            erpm,
            input_amps,
            decivolts,
            brightness,
            relay: &relay,
        });
        let ev_plain = poll_refloat(&mut t_plain, &buf_plain[..len_plain]);
        let ev_relay = poll_refloat(&mut t_relay, &buf_relay[..len_relay]);

        prop_assert_eq!(ev_plain, ev_relay);
        prop_assert_eq!(t_plain.fresh_input(), t_relay.fresh_input());
        prop_assert_eq!(t_plain.allows_enter_ota(), t_relay.allows_enter_ota());
        prop_assert_eq!(t_plain.is_stationary_for_settings(), t_relay.is_stationary_for_settings());
        prop_assert_eq!(t_plain.allows_fault_kill(), t_relay.allows_fault_kill());

        let Some(sample) = t_plain.current() else {
            prop_assert!(false, "valid Refloat reply must be retained for display");
            return Ok(());
        };
        prop_assert_eq!(sample.pads, pads);
        assert!(matches!(sample.source, Source::Refloat { state: got, handtest: got_handtest, .. } if got == state && got_handtest == handtest));
        prop_assert_eq!(t_plain.fresh_input().locked(), state == RefloatState::Disabled);
        prop_assert_eq!(t_plain.fresh_input().fault(), fault != 0);
        prop_assert_eq!(ev_plain, ev_relay);
    }

    #[test]
    fn is_disabled_refloat_matches_only_refloat_disabled_source(
        is_vesc in any::<bool>(),
        state in arb_refloat_state(),
        handtest in any::<bool>(),
        brightness in prop::option::of(arb_brightness()),
        pads in arb_footpad(),
        decivolts in 1u16..=32767u16,
    ) {
        let source = if is_vesc {
            Source::Vesc
        } else {
            Source::Refloat {
                state,
                handtest,
                brightness,
            }
        };
        let t = Telemetry {
            source,
            motion: Motion::Parked { pitch: 0 },
            pads,
            fault: None,
            erpm: 0,
            input_current: lcm_core::CentiampCurrent::ZERO,
            decivolts: Decivolts::try_new(decivolts).unwrap(),
        };
        prop_assert_eq!(
            is_disabled_refloat(&t),
            !is_vesc && state == RefloatState::Disabled
        );
    }

    #[test]
    fn stale_expiry_retains_cached_until_timeout_and_never_wraps(
        erpm in prop_oneof![Just(0i16), -500i16..=500i16],
        extra_misses in 0usize..=300usize,
    ) {
        let mut tracker = TelemetryTracker::new();
        let (buf, len) = refloat_payload(RefloatSpec {
            erpm,
            ..RefloatSpec::default()
        });
        let _ = poll_refloat(&mut tracker, &buf[..len]);
        let expected = tracker.fresh_current().copied();
        prop_assert!(expected.is_some());

        for miss in 1..=usize::from(TELEMETRY_STALE_MISSES) + extra_misses {
            let _ = tracker.request(false);
            let _ = tracker.observe_poll(None);
            prop_assert_eq!(tracker.fresh_current(), None);
            if miss < usize::from(TELEMETRY_STALE_MISSES) {
                prop_assert_eq!(tracker.current(), expected);
            } else {
                prop_assert_eq!(tracker.current(), None);
            }
        }
    }

    #[test]
    fn telemetry_tracker_state_machine_matches_model(
        events in prop::collection::vec(arb_tracker_event(), 1..=60),
    ) {
        let mut tracker = TelemetryTracker::new();
        let mut blocked = false;
        let mut consecutive_misses = 0u16;
        let mut expected_settings_stationary = false;

        for event in events {
            match event {
                TrackerEvent::BatteryPoll(permille) => {
                    let prev_current = tracker.current();
                    let prev_fresh = tracker.is_fresh();
                    let prev_ota = tracker.allows_enter_ota();
                    let prev_kill = tracker.allows_fault_kill();
                    let mut payload = [0u8; 20];
                    payload[0] = vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE;
                    payload[1..5].copy_from_slice(&lcm_core::VALUES_SETUP_SELECTIVE_MASK.to_be_bytes());
                    payload[15..17].copy_from_slice(&600i16.to_be_bytes());
                    payload[17..19].copy_from_slice(&i16::try_from(permille).unwrap().to_be_bytes());
                    let _ = tracker.observe_battery_poll(Some(&payload));
                    prop_assert_eq!(tracker.current(), prev_current);
                    prop_assert_eq!(tracker.is_fresh(), prev_fresh);
                    prop_assert_eq!(tracker.allows_enter_ota(), prev_ota);
                    prop_assert_eq!(tracker.allows_fault_kill(), prev_kill);
                }
                TrackerEvent::Refloat {
                    state,
                    pads,
                    handtest,
                    fault,
                    duty_or_pitch,
                    erpm,
                    input_amps,
                    decivolts,
                    brightness,
                    relay,
                } => {
                    let (buf, len) = refloat_payload(RefloatSpec {
                        state,
                        pads,
                        handtest,
                        fault,
                        duty_or_pitch,
                        erpm,
                        input_amps,
                        decivolts,
                        brightness,
                        relay: &relay,
                    });
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll(Some(&buf[..len]));
                    if tracker.is_fresh() {
                        consecutive_misses = 0;
                        let motion = Motion::decode(state, duty_or_pitch.to_le_bytes()[0]);
                        let stationary = matches!(motion, Ok(Motion::Parked { .. }))
                            && state.allows_shutdown()
                            && !handtest
                            && erpm.unsigned_abs() <= 10
                            && input_amps.unsigned_abs() <= 1;
                        expected_settings_stationary = stationary;
                        blocked = !(stationary && pads.is_clear());
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Parked });
                    } else {
                        expected_settings_stationary = false;
                        consecutive_misses = consecutive_misses.saturating_add(1);
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                    }
                }
                TrackerEvent::DisabledHeader => {
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll(Some(&disabled_header_payload()));
                    prop_assert!(!tracker.is_fresh());
                    expected_settings_stationary = false;
                    prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                }
                TrackerEvent::Vesc { fault, erpm, input_centiamps, adc_pads } => {
                    let payload = vesc_values_payload(fault, erpm, input_centiamps);
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll_with_adc(Some(&payload), adc_pads);
                    if tracker.is_fresh() {
                        consecutive_misses = 0;
                        let stationary = erpm.unsigned_abs() <= 100
                            && input_centiamps.unsigned_abs() <= 100;
                        expected_settings_stationary = erpm == 0 && input_centiamps.unsigned_abs() <= 100;
                        blocked = !(stationary && adc_pads.is_clear());
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                    } else {
                        expected_settings_stationary = false;
                        consecutive_misses = consecutive_misses.saturating_add(1);
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                    }
                }
                TrackerEvent::Miss => {
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll(None);
                    consecutive_misses = consecutive_misses.saturating_add(1);
                    prop_assert!(!tracker.is_fresh());
                    expected_settings_stationary = false;
                    prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                }
                TrackerEvent::Malformed(bytes) => {
                    let _ = tracker.request(false);
                    let _ = tracker.observe_poll(Some(&bytes));
                    if !tracker.is_fresh() {
                        expected_settings_stationary = false;
                        consecutive_misses = consecutive_misses.saturating_add(1);
                    } else {
                        consecutive_misses = 0;
                        // A malformed response cannot replace or refresh the display sample.
                    }
                }
            }

            // Core cross-cutting invariants hold after every single event.
            prop_assert_eq!(tracker.fresh_current().is_some(), tracker.is_fresh());
            if tracker.is_fresh() {
                prop_assert!(tracker.current().is_some());
            }
            prop_assert_eq!(tracker.allows_fault_kill(), !blocked);
            if consecutive_misses >= u16::from(TELEMETRY_STALE_MISSES) {
                prop_assert_eq!(tracker.current(), None);
            }
            let input = tracker.fresh_input();
            prop_assert_eq!(tracker.is_stationary_for_settings(), expected_settings_stationary);
            prop_assert_eq!(
                tracker.allows_enter_ota(),
                expected_settings_stationary && input.pads().is_clear()
            );
            if let Some(s) = tracker.fresh_current() {
                prop_assert_eq!(input.pads(), s.pads);
                prop_assert_eq!(input.locked(), is_disabled_refloat(s));
                prop_assert_eq!(input.fault(), s.fault.is_some());
                prop_assert_eq!(input.control_pads(), tracker.is_stationary_for_settings().then_some(s.pads));
            } else {
                prop_assert_eq!(input.pads(), FootpadState::None);
                prop_assert_eq!(input.control_pads(), None);
                prop_assert!(!input.locked());
                prop_assert!(!input.fault());
                prop_assert!(!tracker.allows_enter_ota());
                prop_assert!(!tracker.is_stationary_for_settings());
            }
        }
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
    assert_eq!(input.control_pads(), None);
    assert!(!input.allows_parked_actions());
    assert!(!input.locked());
    assert!(!input.fault());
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
    assert_eq!(input.control_pads(), None);
    assert!(!input.allows_parked_actions());
    assert!(!input.locked());
    assert!(!tracker.allows_enter_ota());

    // Active Refloat sample carrying RefloatState::Disabled reports locked=true.
    let locked_payload = disabled_refloat_sample_payload();
    let evidence = poll_refloat(&mut tracker, &locked_payload);
    let sample = tracker.fresh_current().expect("active disabled sample");
    assert!(is_disabled_refloat(sample));
    assert_eq!(evidence, ShutdownEvidence::Parked);
    let input = tracker.fresh_input();
    assert!(input.locked());
    assert_eq!(input.control_pads(), Some(FootpadState::None));
    assert!(input.allows_parked_actions());
    assert!(tracker.allows_enter_ota());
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
    let tx = tracker.request(false).frame();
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
    assert_eq!(input.control_pads(), Some(FootpadState::None));
    assert!(!input.allows_parked_actions());
    assert!(input.allows_parked_display());
    assert!(!input.locked());
    assert!(input.fault());
    // Stationary VESC fallback with clear ADC pads allows manual shutdown (Missing) and OTA.
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Missing);
    assert!(tracker.allows_enter_ota());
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
    let tx = tracker.request(false).frame();
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll(Some(&vesc_ok)),
        ShutdownEvidence::Missing
    );
    assert_eq!(tracker.missing_evidence(), ShutdownEvidence::Missing);
    assert!(tracker.allows_enter_ota());

    // Active local ADC footpad blocks OTA even with 0 ERPM / 0 A VESC telemetry.
    let tx = tracker.request(false).frame();
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll_with_adc(Some(&vesc_ok), FootpadState::Left),
        ShutdownEvidence::Unsafe
    );
    assert!(!tracker.allows_enter_ota());

    // Moving VESC sample (above Motion::Parked threshold) blocks manual shutdown and OTA.
    let vesc_moving = vesc_values_payload(0, 150, 0);
    let tx = tracker.request(false).frame();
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
        let tx = tracker.request(false).frame();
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
    let tx = tracker.request(false).frame();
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
        let tx = tracker.request(true).frame();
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
        let tx = tracker.request(false).frame();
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
fn adc_state_is_two_bytes_and_defaults_low() {
    assert_eq!(core::mem::size_of::<AdcState>(), 2);
    let state = AdcState::default();
    assert_eq!(state.footpads, FootpadState::None);
    assert!(!state.pd2_high);
}

#[test]
fn decode_adc_bits_distinguishes_channel_timeouts_from_low_volts() {
    use super::{Pd2State, decode_adc_bits};
    assert_eq!(core::mem::size_of::<Pd2State>(), 1);
    assert_eq!(Pd2State::default(), Pd2State::Unknown);

    assert_eq!(
        decode_adc_bits(0b000, 0),
        (Some(FootpadState::None), Some(false))
    );
    assert_eq!(
        decode_adc_bits(0b001, 0),
        (Some(FootpadState::Left), Some(false))
    );
    assert_eq!(
        decode_adc_bits(0b010, 0),
        (Some(FootpadState::Right), Some(false))
    );
    assert_eq!(
        decode_adc_bits(0b111, 0),
        (Some(FootpadState::Both), Some(true))
    );

    // ChargeSense (bit 2) timeout leaves footpads valid and pd2 unknown.
    assert_eq!(
        decode_adc_bits(0b001, 0b100),
        (Some(FootpadState::Left), None)
    );
    assert_eq!(
        decode_adc_bits(0b010, 0b100),
        (Some(FootpadState::Right), None)
    );

    // Either footpad channel (bit 0 or bit 1) timeout invalidates footpads only.
    assert_eq!(decode_adc_bits(0b110, 0b001), (None, Some(true)));
    assert_eq!(decode_adc_bits(0b001, 0b010), (None, Some(false)));

    // All channels timed out.
    assert_eq!(decode_adc_bits(0b000, 0b111), (None, None));
}

fn selective_battery_payload(
    erpm: i32,
    input_current_ca: i32,
    duty_permille: i16,
    battery_permille: u16,
    fault: u8,
) -> [u8; 20] {
    let mut payload = [0u8; 20];
    payload[0] = vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE;
    payload[1..5].copy_from_slice(&lcm_core::VALUES_SETUP_SELECTIVE_MASK.to_be_bytes());
    payload[5..9].copy_from_slice(&input_current_ca.to_be_bytes());
    payload[9..11].copy_from_slice(&duty_permille.to_be_bytes());
    payload[11..15].copy_from_slice(&erpm.to_be_bytes());
    payload[15..17].copy_from_slice(&600i16.to_be_bytes());
    payload[17..19].copy_from_slice(&battery_permille.to_be_bytes());
    payload[19] = fault;
    payload
}

#[test]
fn battery_poll_motion_load_or_fault_revokes_enter_ota_until_parked_sample() {
    let parked = parked_payload();

    // Stationary, fault-free battery poll (at the 1 A boundary) preserves OTA permission.
    let mut tracker = TelemetryTracker::new();
    assert_eq!(
        poll_refloat(&mut tracker, &parked),
        ShutdownEvidence::Parked
    );
    assert_eq!(
        tracker
            .observe_battery_poll(Some(&selective_battery_payload(0, 100, 0, 550, 0)))
            .map(lcm_core::Percent::get),
        Some(55)
    );
    assert!(tracker.allows_enter_ota());
    assert!(tracker.allows_fault_kill());
    assert!(!tracker.fresh_input().fault());

    // Motion, nonzero duty, or over-limit current revokes OTA and blocks fault kill until a fresh parked sample arrives.
    for (erpm, current_ca, duty_pm) in [
        (1, 0, 0),
        (-150, 0, 0),
        (0, 0, 10),
        (0, 101, 0),
        (0, -150, 0),
        (0, i32::MIN, 0),
    ] {
        let mut tracker = TelemetryTracker::new();
        assert_eq!(
            poll_refloat(&mut tracker, &parked),
            ShutdownEvidence::Parked
        );
        let payload = selective_battery_payload(erpm, current_ca, duty_pm, 550, 0);
        assert_eq!(
            tracker
                .observe_battery_poll(Some(&payload))
                .map(lcm_core::Percent::get),
            Some(55)
        );
        assert!(
            !tracker.allows_enter_ota(),
            "erpm={erpm} current_ca={current_ca} duty_pm={duty_pm} must revoke OTA"
        );
        assert!(!tracker.allows_fault_kill());
        assert_eq!(tracker.fresh_input().control_pads(), None);

        // A subsequent stationary battery poll does not re-grant OTA without a full telemetry sample.
        assert_eq!(
            tracker
                .observe_battery_poll(Some(&selective_battery_payload(0, 0, 0, 550, 0)))
                .map(lcm_core::Percent::get),
            Some(55)
        );
        assert!(!tracker.allows_enter_ota());

        // A fresh parked Refloat sample restores OTA permission.
        assert_eq!(
            poll_refloat(&mut tracker, &parked),
            ShutdownEvidence::Parked
        );
        assert!(tracker.allows_enter_ota());
    }

    // A fault reported in a newer battery poll revokes OTA and marks fault active immediately.
    let mut tracker = TelemetryTracker::new();
    assert_eq!(
        poll_refloat(&mut tracker, &parked),
        ShutdownEvidence::Parked
    );
    assert_eq!(
        tracker
            .observe_battery_poll(Some(&selective_battery_payload(0, 0, 0, 550, 3)))
            .map(lcm_core::Percent::get),
        Some(55)
    );
    assert!(!tracker.allows_enter_ota());
    assert!(tracker.fresh_input().fault());
    assert_eq!(tracker.fresh_input().control_pads(), None);
}

#[test]
fn adc_footpad_contact_in_vesc_fallback_revokes_enter_ota_immediately() {
    let mut tracker = TelemetryTracker::new();
    enter_vesc_fallback(&mut tracker);
    let vesc_ok = vesc_values_payload(0, 0, 0);
    let tx = tracker.request(false).frame();
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll_with_adc(Some(&vesc_ok), FootpadState::None),
        ShutdownEvidence::Missing
    );
    assert!(tracker.allows_enter_ota());

    // Live active ADC footpad revokes OTA and updates FreshInput pads without waiting for cmd 51.
    tracker.note_adc_footpads(FootpadState::Left);
    assert!(!tracker.allows_enter_ota());
    assert!(!tracker.allows_fault_kill());
    assert_eq!(tracker.fresh_input().pads(), FootpadState::Left);
    assert_eq!(tracker.fresh_input().control_pads(), None);

    // Clearing ADC pads does not restore OTA until a fresh parked cmd 51 sample arrives.
    tracker.note_adc_footpads(FootpadState::None);
    assert!(!tracker.allows_enter_ota());

    let tx = tracker.request(false).frame();
    assert_eq!(tx, lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME);
    assert_eq!(
        tracker.observe_poll_with_adc(Some(&vesc_ok), FootpadState::None),
        ShutdownEvidence::Missing
    );
    assert!(tracker.allows_enter_ota());
}
