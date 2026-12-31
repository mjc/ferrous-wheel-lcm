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
    fn telemetry_access_predicates_match_contract(pads in prop::option::of(arb_footpad())) {
        let access = match pads {
            Some(p) => TelemetryAccess::Stationary(p),
            None => TelemetryAccess::Unsafe,
        };
        prop_assert_eq!(access.stationary_pads(), pads);
        prop_assert_eq!(access.allows_parked_actions(), pads == Some(FootpadState::None));
    }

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
        prop_assert_eq!(
            fi.access(),
            if stationary {
                TelemetryAccess::Stationary(pads)
            } else {
                TelemetryAccess::Unsafe
            }
        );
        prop_assert_eq!(fi.allows_parked_actions(), stationary && pads.is_clear());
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

        let sample = t_plain.fresh_current().expect("valid sample");
        prop_assert_eq!(t_plain.current(), Some(*sample));
        prop_assert_eq!(t_plain.fresh_input().locked(), state == RefloatState::Disabled);
        prop_assert_eq!(t_plain.fresh_input().fault(), fault != 0);
        prop_assert_eq!(
            t_plain.allows_enter_ota(),
            sample.is_stationary_for_menu() && sample.pads.is_clear()
        );
        prop_assert_eq!(
            t_plain.is_stationary_for_settings(),
            sample.is_stationary_for_menu()
        );
        prop_assert_eq!(
            ev_plain,
            if sample.is_stationary_for_menu() && sample.pads.is_clear() {
                ShutdownEvidence::Parked
            } else {
                ShutdownEvidence::Unsafe
            }
        );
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
                        let sample = tracker.fresh_current().unwrap();
                        blocked = !(sample.is_stationary_for_menu() && sample.pads.is_clear());
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Parked });
                    } else {
                        consecutive_misses = consecutive_misses.saturating_add(1);
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                    }
                }
                TrackerEvent::DisabledHeader => {
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll(Some(&disabled_header_payload()));
                    prop_assert!(!tracker.is_fresh());
                    prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                }
                TrackerEvent::Vesc { fault, erpm, input_centiamps, adc_pads } => {
                    let payload = vesc_values_payload(fault, erpm, input_centiamps);
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll_with_adc(Some(&payload), adc_pads);
                    if tracker.is_fresh() {
                        consecutive_misses = 0;
                        let sample = tracker.fresh_current().unwrap();
                        blocked = !(sample.is_stationary_vesc_for_shutdown() && adc_pads.is_clear());
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                    } else {
                        consecutive_misses = consecutive_misses.saturating_add(1);
                        prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                    }
                }
                TrackerEvent::Miss => {
                    let _ = tracker.request(false);
                    let ev = tracker.observe_poll(None);
                    consecutive_misses = consecutive_misses.saturating_add(1);
                    prop_assert!(!tracker.is_fresh());
                    prop_assert_eq!(ev, if blocked { ShutdownEvidence::Unsafe } else { ShutdownEvidence::Missing });
                }
                TrackerEvent::Malformed(bytes) => {
                    let _ = tracker.request(false);
                    let _ = tracker.observe_poll(Some(&bytes));
                    if !tracker.is_fresh() {
                        consecutive_misses = consecutive_misses.saturating_add(1);
                    } else {
                        consecutive_misses = 0;
                        if let Some(s) = tracker.fresh_current() {
                            blocked = match s.source {
                                Source::Vesc => !(s.is_stationary_vesc_for_shutdown() && s.pads.is_clear()),
                                Source::Refloat { .. } => {
                                    !(s.is_stationary_for_menu() && s.pads.is_clear())
                                }
                            };
                        }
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
            if let Some(s) = tracker.fresh_current() {
                prop_assert_eq!(input.pads(), s.pads);
                prop_assert_eq!(input.locked(), is_disabled_refloat(s));
                prop_assert_eq!(input.fault(), s.fault.is_some());
                prop_assert_eq!(input.control_pads(), tracker.is_stationary_for_settings().then_some(s.pads));
                match s.source {
                    Source::Vesc => {
                        let strict_still = s.erpm == 0 && s.input_current.as_centiamps().unsigned_abs() <= 100;
                        prop_assert_eq!(tracker.is_stationary_for_settings(), strict_still);
                        prop_assert_eq!(tracker.allows_enter_ota(), strict_still && s.pads.is_clear());
                    }
                    Source::Refloat { .. } => {
                        prop_assert_eq!(tracker.is_stationary_for_settings(), s.is_stationary_for_menu());
                        prop_assert_eq!(
                            tracker.allows_enter_ota(),
                            s.is_stationary_for_menu() && s.pads.is_clear()
                        );
                    }
                }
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

    #[test]
    fn imu_tracker_cadence_retention_rejection_and_expiry(
        ops in prop::collection::vec(
            prop_oneof![
                3 => (
                    prop_oneof![Just(ZERO_RAD), Just(NINETY_DEG_RAD), Just(NEG_NINETY_DEG_RAD), any::<u32>()],
                    prop_oneof![Just(ZERO_RAD), Just(NINETY_DEG_RAD), Just(NEG_NINETY_DEG_RAD), any::<u32>()],
                ).prop_map(|(r, p)| Some(std::vec::Vec::from(encode_imu_roll_pitch(r, p)))),
                2 => Just(None),
                1 => prop::collection::vec(any::<u8>(), 0..=6usize).prop_map(Some),
            ],
            1..=80,
        ),
    ) {
        use lcm_core::imu::{ImuFlags, decode_imu_flags};
        use super::IMU_PREV_SIDE_ROLL;

        let mut imu = ImuTracker::new();
        let mut model_flags = 0u8;
        let mut model_fresh = 0u8;

        for op in ops {
            let slice = op.as_deref();
            imu.observe(slice);
            if let Some(decoded) = slice.and_then(decode_imu_flags) {
                model_fresh = IMU_STALE_MISSES;
                let mut next = decoded.bits() & (ImuFlags::LIFTED | ImuFlags::ROLL_NEGATIVE);
                if decoded.is_side_roll() {
                    next |= IMU_PREV_SIDE_ROLL;
                    if model_flags & IMU_PREV_SIDE_ROLL != 0 {
                        next |= ImuFlags::SIDE_ROLL;
                    }
                }
                model_flags = next;
            } else if let Some(next) = model_fresh.checked_sub(1) {
                model_fresh = next;
                if next == 0 {
                    model_flags = 0;
                }
            }
            prop_assert_eq!(imu.lifted(), model_flags & ImuFlags::LIFTED != 0);
            prop_assert_eq!(imu.rolled_on_side(), model_flags & ImuFlags::SIDE_ROLL != 0);
            prop_assert_eq!(imu.roll_negative(), model_flags & ImuFlags::ROLL_NEGATIVE != 0);
            prop_assert_eq!(
                imu.light_flags(),
                model_flags & (ImuFlags::LIFTED | ImuFlags::SIDE_ROLL | ImuFlags::ROLL_NEGATIVE)
            );
            if model_fresh == 0 {
                prop_assert_eq!(imu.light_flags(), 0);
            }
        }
    }

    #[test]
    fn charge_tracker_tracks_refloat_and_hw_charge_full_dwell_and_resets(
        steps in prop::collection::vec(
            (
                prop::option::of(prop_oneof![Just(None), arb_refloat_state().prop_map(Some)]),
                any::<bool>(),
                any::<bool>(),
                0u16..=4_000u16,
            ),
            1..=50,
        ),
    ) {
        let mut tracker = ChargeTracker::new();
        let mut model_dwell = 0u16;
        let mut model_state = ChargeState::None;

        for (tel_kind, charger_present, is_full_soc, dt_ms) in steps {
            let tel = tel_kind.map(|src| {
                let source = match src {
                    None => Source::Vesc,
                    Some(state) => Source::Refloat {
                        state,
                        handtest: false,
                        brightness: None,
                    },
                };
                telemetry_with(source, 600).display_sample()
            });
            let refloat_charging = matches!(
                tel_kind,
                Some(Some(RefloatState::Charging))
            );
            let out = tracker.update(tel.as_ref(), charger_present, is_full_soc, dt_ms);

            if !refloat_charging && !charger_present {
                model_dwell = 0;
                model_state = ChargeState::None;
            } else {
                if is_full_soc {
                    if model_dwell < FULL_CHARGE_DWELL_MS {
                        model_dwell = model_dwell.saturating_add(dt_ms);
                    }
                    if model_dwell >= FULL_CHARGE_DWELL_MS {
                        model_state = ChargeState::Full;
                    } else if model_state != ChargeState::Full {
                        model_state = ChargeState::Charging;
                    }
                } else {
                    model_dwell = 0;
                    if model_state != ChargeState::Full {
                        model_state = ChargeState::Charging;
                    }
                }
            }
            prop_assert_eq!(out, model_state);
            prop_assert_eq!(tracker.state(), model_state);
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
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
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
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
    assert!(!input.locked());
    assert!(!tracker.allows_enter_ota());

    // Active Refloat sample carrying RefloatState::Disabled reports locked=true.
    let locked_payload = disabled_refloat_sample_payload();
    let evidence = poll_refloat(&mut tracker, &locked_payload);
    let sample = tracker.fresh_current().expect("active disabled sample");
    assert!(is_disabled_refloat(sample));
    let expected_parked = sample.is_stationary_for_menu() && sample.pads.is_clear();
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
    assert_eq!(input.access(), TelemetryAccess::Unsafe);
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
fn charge_tracker_full_dwell_exact_boundary() {
    let mut tracker = ChargeTracker::new();
    assert_eq!(
        tracker.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(tracker.update(None, true, true, 999), ChargeState::Charging);
    assert_eq!(tracker.update(None, true, true, 1), ChargeState::Full);
}

#[test]
fn voltage_drop_watch_ratchets_up_while_dozing_and_triggers_after_unplug() {
    let mut watch = super::VoltageDropWatch::new();
    // Settle at 58.0 V and enter Dozing.
    watch.observe(580, false);
    watch.observe(580, true);
    assert!(!watch.has_dropped());

    // Plug in and charge up to 63.0 V while remaining in Dozing.
    for _ in 0..400 {
        watch.observe(630, true);
        assert!(!watch.has_dropped());
    }

    // Unplug: settling 0.4 V below the charged 63.0 V peak must trip has_dropped()
    // even though 62.6 V is still 4.6 V above the original 58.0 V doze entry voltage.
    for _ in 0..400 {
        watch.observe(626, true);
    }
    assert!(watch.has_dropped());
}

/// Live 10 Hz PintV full-charger trace (`62.5..=63.0 V` with ~1 s top-up pulses every 5.0 s).
const LIVE_PINTV_FULL_CHARGER_TRACE_DV: [u16; 150] = [
    629, 629, 629, 630, 628, 627, 626, 626, 626, 626, 626, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 626, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 625, 629, 629, 629, 629, 629, 629, 630, 630, 629, 627, 627, 626, 626, 626,
    626, 625, 625, 626, 626, 626, 626, 626, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 625, 625, 625, 625, 625, 627, 628, 629, 629, 629, 630, 630, 630, 630, 628,
    627, 626, 626, 626, 626, 626, 626, 626, 626, 626, 626, 626, 626, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 628, 629, 629, 629, 630, 630, 630, 630, 630, 628, 627, 626, 626,
];

#[test]
fn voltage_drop_watch_survives_live_pintv_cv_to_pulse_transition_all_phases() {
    for phase in 0..LIVE_PINTV_FULL_CHARGER_TRACE_DV.len() {
        let mut watch = super::VoltageDropWatch::new();
        // Finish CV charging at 63.0 V while already dozing.
        for _ in 0..100 {
            watch.observe(630, true);
            assert!(!watch.has_dropped());
        }
        // Transition into the live 5 s top-up pulse trace at every phase.
        let mut charger_rises = 0u32;
        for round in 0..4 {
            for offset in 0..LIVE_PINTV_FULL_CHARGER_TRACE_DV.len() {
                let dv = LIVE_PINTV_FULL_CHARGER_TRACE_DV
                    [(phase + offset) % LIVE_PINTV_FULL_CHARGER_TRACE_DV.len()];
                if watch.observe(dv, true) {
                    charger_rises += 1;
                }
                assert!(
                    !watch.has_dropped(),
                    "live PintV CV->pulse trace tripped has_dropped() at phase={phase} round={round} offset={offset}"
                );
            }
        }
        assert!(
            charger_rises >= 10,
            "expected repeated charger-pulse detections at phase={phase}, got {charger_rises}"
        );
    }
}

#[test]
fn voltage_drop_watch_unplug_after_pulsing_and_single_glitch_rejection() {
    let mut watch = super::VoltageDropWatch::new();
    for &dv in LIVE_PINTV_FULL_CHARGER_TRACE_DV
        .iter()
        .cycle()
        .take(LIVE_PINTV_FULL_CHARGER_TRACE_DV.len() * 2)
    {
        let _ = watch.observe(dv, true);
        assert!(!watch.has_dropped());
    }

    // Unplugging stops the 5 s pulses; steady drain below the re-anchored ~62.6 V
    // average must confirm drop even if a single-sample +0.4 V ADC glitch occurs.
    for step in 0..220 {
        let dv = if step == 100 { 629 } else { 622 };
        assert!(
            !watch.observe(dv, true),
            "single-sample ADC glitch must not register as a charger pulse"
        );
    }
    assert!(watch.has_dropped());
}

#[test]
fn full_charge_latches_through_soc_dips_but_unplug_resets_both_timers() {
    let mut tracker = ChargeTracker::new();
    assert_eq!(tracker.update(None, true, true, 2_000), ChargeState::Full);
    for _ in 0..59 {
        assert_eq!(tracker.update(None, true, false, 60_000), ChargeState::Full);
    }
    assert!(!tracker.take_full_reminder());
    assert_eq!(tracker.update(None, true, false, 60_000), ChargeState::Full);
    assert!(tracker.take_full_reminder());

    assert_eq!(tracker.update(None, true, true, 60_000), ChargeState::Full);
    assert_eq!(tracker.update(None, false, true, 20), ChargeState::None);
    assert_eq!(
        tracker.update(None, true, true, 1_999),
        ChargeState::Charging
    );
    assert_eq!(tracker.update(None, true, true, 1), ChargeState::Full);
    for _ in 0..59 {
        assert_eq!(tracker.update(None, true, true, 60_000), ChargeState::Full);
    }
    assert!(!tracker.take_full_reminder());
}

#[test]
fn charge_tracker_20ms_path_reminds_exactly_at_one_hour() {
    let mut tracker = ChargeTracker::new();
    for _ in 0..99 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Charging);
        assert!(!tracker.take_full_reminder());
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    assert!(!tracker.take_full_reminder());

    let ticks_per_hour = u32::from(super::FULL_CHARGE_REMINDER_SECS) * 50;
    for _ in 0..ticks_per_hour - 1 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
        assert!(!tracker.take_full_reminder());
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    assert!(tracker.take_full_reminder());
    assert!(!tracker.take_full_reminder());
}

#[test]
fn charge_tracker_host_update_handles_large_dt_ms_without_dropping_or_overflowing() {
    // dt_ms = 2_000 must credit 2 seconds per tick (1,800 ticks = 3,600 s).
    let mut two_sec = ChargeTracker::new();
    assert_eq!(
        two_sec.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(two_sec.update(None, true, true, 2_000), ChargeState::Full);
    for _ in 0..1_799 {
        assert_eq!(two_sec.update(None, true, true, 2_000), ChargeState::Full);
        assert!(!two_sec.take_full_reminder());
    }
    assert_eq!(two_sec.update(None, true, true, 2_000), ChargeState::Full);
    assert!(two_sec.take_full_reminder());
    assert!(!two_sec.take_full_reminder());

    // dt_ms = u16::MAX must neither wrap full_dwell_ms nor overflow full_remind_sub_ms.
    let mut max_dt = ChargeTracker::new();
    assert_eq!(
        max_dt.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(max_dt.update(None, true, true, u16::MAX), ChargeState::Full);
    // 55 * 65_535 = 3_604_425 ms >= 3_600_000 ms (first reminder fires on call 55).
    for _ in 0..54 {
        assert_eq!(max_dt.update(None, true, true, u16::MAX), ChargeState::Full);
        assert!(!max_dt.take_full_reminder());
    }
    assert_eq!(max_dt.update(None, true, true, u16::MAX), ChargeState::Full);
    assert!(max_dt.take_full_reminder());
}
