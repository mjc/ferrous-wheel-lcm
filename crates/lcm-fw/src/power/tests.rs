extern crate std;

use super::*;
use lcm_core::{CentiampCurrent, Decivolts, FootpadState, Motion, RefloatState, Source, Telemetry};
use proptest::prelude::*;

const IDLE: Telemetry = Telemetry {
    source: Source::Refloat {
        state: RefloatState::FaultStartup,
        handtest: false,
        brightness: None,
    },
    motion: Motion::Parked { pitch: 0 },
    pads: FootpadState::None,
    fault: None,
    erpm: 0,
    input_current: CentiampCurrent::ZERO,
    decivolts: const { Decivolts::try_new(600).unwrap() },
};

fn evidence_strategy() -> impl Strategy<Value = ShutdownEvidence> {
    prop_oneof![
        Just(ShutdownEvidence::Parked),
        Just(ShutdownEvidence::Unsafe),
        Just(ShutdownEvidence::Missing),
    ]
}

fn initial_idle_ticks_strategy() -> impl Strategy<Value = u16> {
    prop_oneof![
        2 => Just(0u16),
        2 => (IDLE_PARKED_AT - 1)..=(IDLE_PARKED_AT + 1),
        2 => (IDLE_DOZING_AT - 1)..=(IDLE_DOZING_AT + 1),
        3 => (IDLE_SHUTDOWN_AT - 2)..=(IDLE_SHUTDOWN_AT + 1),
        3 => (IDLE_OFF_AT - 2)..=IDLE_OFF_AT,
        2 => 0u16..=IDLE_OFF_AT,
    ]
}

#[derive(Clone, Copy, Debug)]
enum IdleOp {
    Update {
        pressed: bool,
        evidence: ShutdownEvidence,
    },
    ImuSlot {
        pressed: bool,
        last_fresh_parked: bool,
    },
    PauseForConfig,
}

fn idle_op_strategy() -> impl Strategy<Value = IdleOp> {
    prop_oneof![
        4 => (any::<bool>(), evidence_strategy())
            .prop_map(|(pressed, evidence)| IdleOp::Update { pressed, evidence }),
        4 => (any::<bool>(), any::<bool>())
            .prop_map(|(pressed, last_fresh_parked)| IdleOp::ImuSlot { pressed, last_fresh_parked }),
        1 => Just(IdleOp::PauseForConfig),
    ]
}

fn model_idle_mode(ticks: u16) -> IdleMode {
    if ticks < IDLE_PARKED_AT {
        IdleMode::Active
    } else if ticks < IDLE_DOZING_AT {
        IdleMode::Parked
    } else if ticks < IDLE_SHUTDOWN_AT {
        IdleMode::Dozing
    } else if ticks < IDLE_OFF_AT {
        IdleMode::ShuttingDown
    } else {
        IdleMode::Off
    }
}

#[derive(Clone, Copy, Debug)]
enum ShutdownOp {
    Update {
        pressed: bool,
        evidence: ShutdownEvidence,
    },
    ObserveButtonWithoutPoll {
        pressed: bool,
    },
    ImmediateFaultKill {
        pressed: bool,
        fault_active: bool,
    },
}

fn shutdown_op_strategy() -> impl Strategy<Value = ShutdownOp> {
    prop_oneof![
        6 => (any::<bool>(), evidence_strategy())
            .prop_map(|(pressed, evidence)| ShutdownOp::Update { pressed, evidence }),
        2 => any::<bool>()
            .prop_map(|pressed| ShutdownOp::ObserveButtonWithoutPoll { pressed }),
        2 => (any::<bool>(), any::<bool>())
            .prop_map(|(pressed, fault_active)| ShutdownOp::ImmediateFaultKill { pressed, fault_active }),
    ]
}

#[derive(Clone, Copy, Debug)]
enum ExtOp {
    Trigger,
    Tick(u16),
}

fn ext_dt_strategy() -> impl Strategy<Value = u16> {
    prop_oneof![
        1 => Just(0u16),
        3 => 1u16..=50,
        2 => (EXTERNAL_SHUTDOWN_WAIT_MS - 2)..=(EXTERNAL_SHUTDOWN_WAIT_MS + 2),
        1 => any::<u16>(),
    ]
}

fn ext_op_strategy() -> impl Strategy<Value = ExtOp> {
    prop_oneof![
        2 => Just(ExtOp::Trigger),
        5 => ext_dt_strategy().prop_map(ExtOp::Tick),
    ]
}

#[derive(Clone, Copy, Debug)]
enum CommOp {
    Reply,
    Miss,
    MissBurst(u8),
}

fn comm_op_strategy() -> impl Strategy<Value = CommOp> {
    prop_oneof![
        2 => Just(CommOp::Reply),
        4 => Just(CommOp::Miss),
        1 => (1u8..=140).prop_map(CommOp::MissBurst),
    ]
}

#[test]
fn requires_release_and_full_hold() {
    let mut guard = Shutdown::default();
    for _ in 0..40 {
        assert!(!guard.update(true, ShutdownEvidence::Parked))
    }
    assert!(!guard.update(false, ShutdownEvidence::Parked));
    for _ in 0..30 {
        assert!(!guard.update(true, ShutdownEvidence::Parked))
    }
    assert!(guard.update(true, ShutdownEvidence::Parked));
}

#[test]
fn unsafe_or_missing_sample_cancels_until_released() {
    for bad in [
        None,
        Some(Telemetry {
            source: Source::Refloat {
                state: RefloatState::Running,
                handtest: false,
                brightness: None,
            },
            ..IDLE
        }),
        Some(Telemetry {
            source: Source::Refloat {
                state: RefloatState::Charging,
                handtest: false,
                brightness: None,
            },
            ..IDLE
        }),
        Some(Telemetry {
            source: Source::Vesc,
            ..IDLE
        }),
        Some(Telemetry { erpm: -11, ..IDLE }),
        Some(Telemetry {
            pads: FootpadState::Left,
            ..IDLE
        }),
        Some(Telemetry {
            input_current: CentiampCurrent::from_centiamps(-101),
            ..IDLE
        }),
        Some(Telemetry {
            source: Source::Refloat {
                state: RefloatState::FaultStartup,
                handtest: true,
                brightness: None,
            },
            ..IDLE
        }),
        Some(Telemetry {
            motion: Motion::Riding {
                duty: 1,
                inverted: false,
            },
            ..IDLE
        }),
    ] {
        let mut guard = Shutdown::default();
        guard.update(false, ShutdownEvidence::Missing);
        for _ in 0..30 {
            assert!(!guard.update(true, ShutdownEvidence::Parked))
        }
        let ev = if bad
            .as_ref()
            .is_some_and(|t| t.is_stationary_for_menu() && t.pads.is_clear())
        {
            ShutdownEvidence::Parked
        } else {
            ShutdownEvidence::Unsafe
        };
        assert!(!guard.update(true, ev), "{bad:?}");
        for _ in 0..40 {
            assert!(!guard.update(true, ShutdownEvidence::Parked))
        }
    }
}

#[test]
fn idle_tier_durations_match_76ms_slot_targets() {
    assert_eq!(IDLE_TICK_MS, 76);

    let active_ms = u32::from(IDLE_ACTIVE_TICKS) * IDLE_TICK_MS;
    let parked_ms = u32::from(IDLE_PARKED_TICKS) * IDLE_TICK_MS;
    let dozing_ms = u32::from(IDLE_DOZING_TICKS) * IDLE_TICK_MS;
    let warn_ms = u32::from(IDLE_SHUTDOWN_WARN_TICKS) * IDLE_TICK_MS;

    assert!((4_000..=4_100).contains(&active_ms), "active={active_ms}ms");
    assert!(
        (119_500..=120_500).contains(&parked_ms),
        "parked={parked_ms}ms"
    );
    assert!(
        (478_000..=481_000).contains(&dozing_ms),
        "dozing={dozing_ms}ms"
    );
    assert!(
        (1_000..=1_200).contains(&warn_ms),
        "warn must be >= 1s, got {warn_ms}ms"
    );
}

#[test]
fn real_cadence_seven_polls_plus_one_imu_tracks_76ms_targets() {
    for phase in 0u32..8 {
        let mut timer = IdleTimer::new();
        let mut first_parked = None;
        let mut first_dozing = None;
        let mut first_warn = None;
        let mut first_off = None;

        for slot in 1u32..=9_000 {
            let is_imu = (slot + phase) & 7 == 0;
            let mode = if is_imu {
                timer.observe_imu_slot(false, true)
            } else {
                timer.update(false, ShutdownEvidence::Parked)
            };
            match mode {
                IdleMode::Active => {}
                IdleMode::Parked => {
                    first_parked.get_or_insert(slot);
                }
                IdleMode::Dozing => {
                    first_dozing.get_or_insert(slot);
                }
                IdleMode::ShuttingDown => {
                    if first_warn.is_none() {
                        assert!(
                            !is_imu,
                            "phase {phase}: IMU slot {slot} must not start warning"
                        );
                        first_warn = Some(slot);
                    }
                }
                IdleMode::Off => {
                    assert!(
                        !is_imu,
                        "phase {phase}: IMU slot {slot} must not finish shutdown"
                    );
                    first_off = Some(slot);
                    break;
                }
            }
        }

        let parked_slot = first_parked.expect("reached Parked");
        let dozing_slot = first_dozing.expect("reached Dozing");
        let warn_slot = first_warn.expect("reached ShuttingDown");
        let off_slot = first_off.expect("reached Off");

        let active_ms = parked_slot * IDLE_TICK_MS;
        let parked_ms = (dozing_slot - parked_slot) * IDLE_TICK_MS;
        let dozing_ms = (warn_slot - dozing_slot) * IDLE_TICK_MS;
        let warn_ms = (off_slot - warn_slot) * IDLE_TICK_MS;

        assert!(
            (4_000..=4_200).contains(&active_ms),
            "phase {phase}: active={active_ms}ms"
        );
        assert!(
            (119_500..=120_500).contains(&parked_ms),
            "phase {phase}: parked={parked_ms}ms"
        );
        assert!(
            (478_000..=481_000).contains(&dozing_ms),
            "phase {phase}: dozing={dozing_ms}ms"
        );
        assert!(
            (1_000..=1_200).contains(&warn_ms),
            "phase {phase}: warn={warn_ms}ms"
        );
    }
}

#[test]
fn imu_slot_never_starts_warning_or_issues_off_even_with_fresh_parked() {
    // At the exact boundary before ShuttingDown, IMU slots hold in Dozing.
    let mut before_warn = IdleTimer::new();
    for _ in 0..(IDLE_SHUTDOWN_AT - 1) {
        before_warn.update(false, ShutdownEvidence::Parked);
    }
    assert_eq!(before_warn.mode(), IdleMode::Dozing);
    for _ in 0..16 {
        assert_eq!(before_warn.observe_imu_slot(false, true), IdleMode::Dozing);
        assert_eq!(before_warn.ticks(), IDLE_SHUTDOWN_AT - 1);
    }

    // A fresh parked poll then starts the warning.
    assert_eq!(
        before_warn.update(false, ShutdownEvidence::Parked),
        IdleMode::ShuttingDown
    );
    assert_eq!(before_warn.ticks(), IDLE_SHUTDOWN_AT);

    // Inside ShuttingDown, IMU slots advance elapsed warning time but hold at IDLE_OFF_AT - 1.
    for _ in 0..(IDLE_SHUTDOWN_WARN_TICKS * 2) {
        assert_eq!(
            before_warn.observe_imu_slot(false, true),
            IdleMode::ShuttingDown
        );
    }
    assert_eq!(before_warn.ticks(), IDLE_OFF_AT - 1);

    // Only a fresh parked poll can transition to Off.
    assert_eq!(
        before_warn.update(false, ShutdownEvidence::Parked),
        IdleMode::Off
    );
    assert_eq!(before_warn.ticks(), IDLE_OFF_AT);

    // Even if somehow already Off, an IMU slot must never return Off.
    assert_eq!(
        before_warn.observe_imu_slot(false, true),
        IdleMode::ShuttingDown
    );
    assert_eq!(before_warn.ticks(), IDLE_OFF_AT - 1);
    assert_eq!(
        before_warn.update(false, ShutdownEvidence::Parked),
        IdleMode::Off
    );
    assert_eq!(before_warn.observe_imu_slot(false, false), IdleMode::Dozing);
    assert_eq!(before_warn.ticks(), IDLE_SHUTDOWN_AT - 1);
}

#[test]
fn exact_idle_thresholds_are_preserved() {
    assert_eq!(IDLE_TICK_MS, 76);
    assert_eq!(IDLE_ACTIVE_TICKS, 53);
    assert_eq!(IDLE_PARKED_TICKS, 1_579);
    assert_eq!(IDLE_DOZING_TICKS, 6_304);
    assert_eq!(IDLE_SHUTDOWN_WARN_TICKS, 14);
    assert_eq!(IDLE_PARKED_AT, 53);
    assert_eq!(IDLE_DOZING_AT, 1_632);
    assert_eq!(IDLE_SHUTDOWN_AT, 7_936);
    assert_eq!(IDLE_OFF_AT, 7_950);
    assert_eq!(SHUTDOWN_HOLD_SAMPLES, 31);
}

#[test]
fn external_shutdown_is_niche_packed_to_two_bytes() {
    assert_eq!(core::mem::size_of::<ExternalShutdown>(), 2);
}

#[test]
fn external_shutdown_waits_four_seconds_then_recovers() {
    assert_eq!(EXTERNAL_SHUTDOWN_WAIT_MS, 4_000);

    let mut ext = ExternalShutdown::new();
    assert_eq!(ext, ExternalShutdown::default());
    ext.trigger();
    assert!(ext.tick_ms(1_500));
    ext.trigger();
    assert!(ext.tick_ms(2_499));
    assert!(ext.is_active());
    assert!(!ext.tick_ms(1));
    assert_eq!(ext, ExternalShutdown::new());
}

#[test]
fn comm_health_is_packed_into_one_byte() {
    assert_eq!(core::mem::size_of::<CommHealth>(), 1);
    assert_eq!(CommHealth::MAX_MISSES, 127);
}

#[test]
fn comm_health_faults_only_after_alive_and_five_misses() {
    assert_eq!(COMM_TIMEOUT_MISSES, 5);

    let mut health = CommHealth::new();
    assert_eq!(health, CommHealth::default());
    assert!(!health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // Silent-boot misses never raise a fault.
    for expected in 1..=10 {
        health.record_miss();
        assert!(!health.vesc_ever_alive());
        assert_eq!(health.consecutive_misses(), expected);
        assert!(!health.comm_timeout_fault());
    }

    // First reply transitions Silent -> Alive and clears misses.
    health.record_reply();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // Repeated replies remain Alive with 0 misses and no fault.
    health.record_reply();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // Exact threshold edge: 4 misses do not fault, 5th miss faults.
    for expected in 1..COMM_TIMEOUT_MISSES {
        health.record_miss();
        assert!(health.vesc_ever_alive());
        assert_eq!(health.consecutive_misses(), expected);
        assert!(!health.comm_timeout_fault());
    }
    assert_eq!(health.consecutive_misses(), 4);
    assert!(!health.comm_timeout_fault());

    health.record_miss();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 5);
    assert!(health.comm_timeout_fault());

    // Reply clears fault and resets miss counter while keeping alive sticky.
    health.record_reply();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // A reply before the threshold resets the count and prevents faulting.
    for _ in 0..(COMM_TIMEOUT_MISSES - 1) {
        health.record_miss();
    }
    assert!(!health.comm_timeout_fault());
    health.record_reply();
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // Subsequent 4-vs-5 miss cycle faults again on the 5th consecutive miss.
    for _ in 0..(COMM_TIMEOUT_MISSES - 1) {
        health.record_miss();
        assert!(!health.comm_timeout_fault());
    }
    health.record_miss();
    assert!(health.comm_timeout_fault());
}

#[test]
fn comm_health_silent_boot_saturates_at_127_without_faulting() {
    let mut health = CommHealth::new();

    for expected in 1..=CommHealth::MAX_MISSES {
        health.record_miss();
        assert!(!health.vesc_ever_alive());
        assert_eq!(health.consecutive_misses(), expected);
        assert!(!health.comm_timeout_fault());
    }

    // Further misses past 127 (including past 255) must saturate without flipping ALIVE_BIT.
    for _ in 0..300 {
        health.record_miss();
        assert!(!health.vesc_ever_alive());
        assert_eq!(health.consecutive_misses(), CommHealth::MAX_MISSES);
        assert!(!health.comm_timeout_fault());
    }

    // First reply from saturated silence transitions cleanly to Alive with 0 misses.
    health.record_reply();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());
}

#[test]
fn comm_health_alive_saturates_at_127_and_recovers_on_reply() {
    let mut health = CommHealth::new();
    health.record_reply();

    for expected in 1..=CommHealth::MAX_MISSES {
        health.record_miss();
        assert!(health.vesc_ever_alive());
        assert_eq!(health.consecutive_misses(), expected);
        assert_eq!(health.comm_timeout_fault(), expected >= COMM_TIMEOUT_MISSES);
    }

    // Further misses past 127 (including past 255) must saturate without wrapping state.
    for _ in 0..300 {
        health.record_miss();
        assert!(health.vesc_ever_alive());
        assert_eq!(health.consecutive_misses(), CommHealth::MAX_MISSES);
        assert!(health.comm_timeout_fault());
    }

    // Recovery on reply clears the fault and resets misses while staying Alive.
    health.record_reply();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // Exact 4-vs-5 edge still holds after recovering from saturation.
    for _ in 0..(COMM_TIMEOUT_MISSES - 1) {
        health.record_miss();
    }
    assert_eq!(health.consecutive_misses(), 4);
    assert!(!health.comm_timeout_fault());
    health.record_miss();
    assert_eq!(health.consecutive_misses(), 5);
    assert!(health.comm_timeout_fault());
}

proptest! {
    #[test]
    fn idle_timer_state_machine_matches_reference_model(
        start_ticks in initial_idle_ticks_strategy(),
        ops in prop::collection::vec(idle_op_strategy(), 0..=64),
    ) {
        let mut timer = IdleTimer::new();
        for _ in 0..start_ticks {
            timer.update(false, ShutdownEvidence::Parked);
        }
        let mut model_ticks = start_ticks;
        prop_assert_eq!(timer.ticks(), model_ticks);
        prop_assert_eq!(timer.mode(), model_idle_mode(model_ticks));

        for op in ops {
            let prev_ticks = model_ticks;
            let prev_mode = model_idle_mode(prev_ticks);
            match op {
                IdleOp::Update { pressed, evidence } => {
                    if pressed || evidence == ShutdownEvidence::Unsafe {
                        model_ticks = 0;
                    } else if evidence == ShutdownEvidence::Parked {
                        model_ticks = model_ticks.saturating_add(1).min(IDLE_OFF_AT);
                    } else if model_ticks >= IDLE_SHUTDOWN_AT {
                        model_ticks = IDLE_SHUTDOWN_AT - 1;
                    }
                    let got = timer.update(pressed, evidence);
                    let expected = model_idle_mode(model_ticks);
                    prop_assert_eq!(got, expected);
                    if pressed || evidence == ShutdownEvidence::Unsafe {
                        prop_assert_eq!(got, IdleMode::Active);
                    }
                    if evidence == ShutdownEvidence::Missing && !pressed {
                        prop_assert!(model_ticks <= prev_ticks);
                        prop_assert!(got < IdleMode::ShuttingDown);
                    }
                    if got == IdleMode::Off && prev_mode != IdleMode::Off {
                        prop_assert!(!pressed && evidence == ShutdownEvidence::Parked);
                        prop_assert_eq!(prev_ticks, IDLE_OFF_AT - 1);
                    }
                }
                IdleOp::ImuSlot { pressed, last_fresh_parked } => {
                    if pressed {
                        model_ticks = 0;
                    } else if !last_fresh_parked {
                        if model_ticks >= IDLE_SHUTDOWN_AT {
                            model_ticks = IDLE_SHUTDOWN_AT - 1;
                        }
                    } else {
                        let limit = if prev_ticks < IDLE_SHUTDOWN_AT {
                            IDLE_SHUTDOWN_AT - 1
                        } else {
                            IDLE_OFF_AT - 1
                        };
                        model_ticks = (prev_ticks + 1).min(limit);
                    }
                    let got = timer.observe_imu_slot(pressed, last_fresh_parked);
                    let expected = model_idle_mode(model_ticks);
                    prop_assert_eq!(got, expected);
                    // Safety invariants: IMU slots never issue Off or initiate warning.
                    prop_assert_ne!(got, IdleMode::Off);
                    if prev_mode < IdleMode::ShuttingDown {
                        prop_assert!(got < IdleMode::ShuttingDown);
                    }
                    if pressed {
                        prop_assert_eq!(got, IdleMode::Active);
                    } else if !last_fresh_parked {
                        prop_assert!(model_ticks <= prev_ticks);
                        prop_assert!(got < IdleMode::ShuttingDown);
                    }
                }
                IdleOp::PauseForConfig => {
                    model_ticks = 0;
                    timer.pause_for_config();
                    prop_assert_eq!(timer.mode(), IdleMode::Active);
                }
            }
            prop_assert_eq!(timer.ticks(), model_ticks);
            prop_assert_eq!(timer.mode(), model_idle_mode(model_ticks));
            prop_assert!(timer.ticks() <= IDLE_OFF_AT);
        }
    }

    #[test]
    fn shutdown_guard_state_machine_matches_reference_model(
        ops in prop::collection::vec(shutdown_op_strategy(), 0..=80),
    ) {
        let mut guard = Shutdown::default();
        let mut armed = false;
        let mut count = 0u8;

        for op in ops {
            let (actual, expected) = match op {
                ShutdownOp::Update { pressed, evidence } => {
                    let parked = evidence != ShutdownEvidence::Unsafe;
                    let prev_armed = armed;
                    let exp = if !pressed {
                        armed = true;
                        count = 0;
                        false
                    } else if !parked {
                        armed = false;
                        count = 0;
                        false
                    } else if !armed {
                        false
                    } else if count >= SHUTDOWN_HOLD_SAMPLES - 1 {
                        true
                    } else {
                        count += 1;
                        false
                    };
                    let act = guard.update(pressed, evidence);
                    if act {
                        prop_assert!(prev_armed && pressed && parked);
                    }
                    (act, exp)
                }
                ShutdownOp::ObserveButtonWithoutPoll { pressed } => {
                    if !pressed {
                        armed = true;
                        count = 0;
                    }
                    guard.observe_button_without_poll(pressed);
                    (false, false)
                }
                ShutdownOp::ImmediateFaultKill { pressed, fault_active } => {
                    let exp = if !pressed {
                        armed = true;
                        count = 0;
                        false
                    } else {
                        armed && fault_active
                    };
                    let act = guard.immediate_fault_kill(pressed, fault_active);
                    if act {
                        prop_assert!(armed && pressed && fault_active);
                    }
                    (act, exp)
                }
            };
            prop_assert_eq!(actual, expected);
            prop_assert_eq!(guard.hold_step(), count);
            prop_assert!(guard.hold_step() < SHUTDOWN_HOLD_SAMPLES);
        }
    }

    #[test]
    fn external_shutdown_state_machine_matches_reference_model(
        ops in prop::collection::vec(ext_op_strategy(), 0..=64),
    ) {
        let mut ext = ExternalShutdown::new();
        let mut elapsed: Option<u16> = None;

        for op in ops {
            match op {
                ExtOp::Trigger => {
                    let before = elapsed;
                    ext.trigger();
                    if elapsed.is_none() {
                        elapsed = Some(0);
                    } else {
                        // Idempotent while active: deadline never resets.
                        prop_assert_eq!(elapsed, before);
                    }
                }
                ExtOp::Tick(dt_ms) => {
                    let expected = match elapsed {
                        None => false,
                        Some(e) => {
                            let next = e.saturating_add(dt_ms);
                            if next >= EXTERNAL_SHUTDOWN_WAIT_MS {
                                elapsed = None;
                                false
                            } else {
                                elapsed = Some(next);
                                true
                            }
                        }
                    };
                    prop_assert_eq!(ext.tick_ms(dt_ms), expected);
                }
            }
            prop_assert_eq!(ext.is_active(), elapsed.is_some());
            if let Some(e) = elapsed {
                prop_assert!(e < EXTERNAL_SHUTDOWN_WAIT_MS);
            } else {
                prop_assert_eq!(ext, ExternalShutdown::new());
            }
        }
    }

    #[test]
    fn comm_health_state_machine_matches_reference_model(
        ops in prop::collection::vec(comm_op_strategy(), 0..=64),
    ) {
        let mut health = CommHealth::new();
        let mut ever_alive = false;
        let mut misses = 0u8;

        for op in ops {
            match op {
                CommOp::Reply => {
                    health.record_reply();
                    ever_alive = true;
                    misses = 0;
                }
                CommOp::Miss => {
                    health.record_miss();
                    misses = misses.saturating_add(1).min(CommHealth::MAX_MISSES);
                }
                CommOp::MissBurst(count) => {
                    for _ in 0..count {
                        health.record_miss();
                    }
                    misses = misses.saturating_add(count).min(CommHealth::MAX_MISSES);
                }
            }
            prop_assert_eq!(health.vesc_ever_alive(), ever_alive);
            prop_assert_eq!(health.consecutive_misses(), misses);
            prop_assert_eq!(
                health.comm_timeout_fault(),
                ever_alive && misses >= COMM_TIMEOUT_MISSES
            );
        }
    }
}
