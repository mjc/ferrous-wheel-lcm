use super::*;
use lcm_core::{CentiampCurrent, Decivolts, FootpadState, Motion, RefloatState, Source};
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

#[test]
fn requires_release_and_full_hold() {
    let mut guard = Shutdown::default();
    for _ in 0..40 {
        assert!(!guard.sample(true, Some(&IDLE)))
    }
    assert!(!guard.sample(false, Some(&IDLE)));
    for _ in 0..30 {
        assert!(!guard.sample(true, Some(&IDLE)))
    }
    assert!(guard.sample(true, Some(&IDLE)));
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
        guard.sample(false, None);
        for _ in 0..30 {
            assert!(!guard.sample(true, Some(&IDLE)))
        }
        assert!(!guard.sample(true, bad.as_ref()), "{bad:?}");
        for _ in 0..40 {
            assert!(!guard.sample(true, Some(&IDLE)))
        }
    }
}

#[test]
fn update_allows_missing_and_blocks_unsafe_until_release() {
    // Missing (no Refloat/FOB or stationary VESC fallback) allows manual hold after release.
    let mut missing = Shutdown::default();
    for _ in 0..40 {
        assert!(!missing.update(true, ShutdownEvidence::Missing));
    }
    assert!(!missing.update(false, ShutdownEvidence::Missing));
    for _ in 0..30 {
        assert!(!missing.update(true, ShutdownEvidence::Missing));
    }
    assert!(missing.update(true, ShutdownEvidence::Missing));

    // Unsafe evidence (including missing while riding guard is blocked) disarms until release.
    let mut guard = Shutdown::default();
    guard.update(false, ShutdownEvidence::Parked);
    for _ in 0..30 {
        assert!(!guard.update(true, ShutdownEvidence::Parked));
    }
    assert!(!guard.update(true, ShutdownEvidence::Unsafe));
    for _ in 0..40 {
        assert!(!guard.update(true, ShutdownEvidence::Parked));
    }
}

#[test]
fn idle_timer_transitions_through_all_tiers_on_parked_evidence() {
    let mut timer = IdleTimer::new();
    assert_eq!(timer.mode(), IdleMode::Active);
    assert_eq!(timer.ticks(), 0);

    for expected_tick in 1..IDLE_PARKED_AT {
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::Active
        );
        assert_eq!(timer.ticks(), expected_tick);
    }
    assert_eq!(
        timer.update(false, ShutdownEvidence::Parked),
        IdleMode::Parked
    );
    assert_eq!(timer.ticks(), IDLE_PARKED_AT);

    for _ in (IDLE_PARKED_AT + 1)..IDLE_DOZING_AT {
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::Parked
        );
    }
    assert_eq!(
        timer.update(false, ShutdownEvidence::Parked),
        IdleMode::Dozing
    );

    for _ in (IDLE_DOZING_AT + 1)..IDLE_SHUTDOWN_AT {
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::Dozing
        );
    }
    assert_eq!(
        timer.update(false, ShutdownEvidence::Parked),
        IdleMode::ShuttingDown
    );

    for _ in (IDLE_SHUTDOWN_AT + 1)..IDLE_OFF_AT {
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::ShuttingDown
        );
    }
    assert_eq!(timer.update(false, ShutdownEvidence::Parked), IdleMode::Off);
    // Stays Off on continued parked samples without wrapping u16.
    assert_eq!(timer.update(false, ShutdownEvidence::Parked), IdleMode::Off);
}

#[test]
fn idle_timer_aborts_on_button_or_unsafe_and_holds_safe_on_missing() {
    // Button press resets from every tier including ShuttingDown.
    for target in [IDLE_PARKED_AT, IDLE_DOZING_AT, IDLE_SHUTDOWN_AT] {
        let mut timer = IdleTimer::new();
        for _ in 0..target {
            timer.update(false, ShutdownEvidence::Parked);
        }
        assert_eq!(
            timer.update(true, ShutdownEvidence::Parked),
            IdleMode::Active
        );
        assert_eq!(timer.ticks(), 0);
    }

    // Unsafe evidence (riding, footpads, charging, handtest, moving VESC) resets to Active.
    let mut timer = IdleTimer::new();
    for _ in 0..IDLE_SHUTDOWN_AT {
        timer.update(false, ShutdownEvidence::Parked);
    }
    assert_eq!(timer.mode(), IdleMode::ShuttingDown);
    assert_eq!(
        timer.update(false, ShutdownEvidence::Unsafe),
        IdleMode::Active
    );
    assert_eq!(timer.ticks(), 0);

    // Missing evidence never advances from Dozing.
    for _ in 0..IDLE_DOZING_AT {
        timer.update(false, ShutdownEvidence::Parked);
    }
    assert_eq!(timer.mode(), IdleMode::Dozing);
    assert_eq!(
        timer.update(false, ShutdownEvidence::Missing),
        IdleMode::Dozing
    );
    assert_eq!(timer.ticks(), IDLE_DOZING_AT);

    // Missing evidence during ShuttingDown clamps below ShuttingDown so Off cannot fire.
    let mut warn = IdleTimer::new();
    for _ in 0..(IDLE_OFF_AT - 1) {
        warn.update(false, ShutdownEvidence::Parked);
    }
    assert_eq!(warn.mode(), IdleMode::ShuttingDown);
    assert_eq!(
        warn.update(false, ShutdownEvidence::Missing),
        IdleMode::Dozing
    );
    assert_eq!(warn.ticks(), IDLE_SHUTDOWN_AT - 1);
    assert_eq!(
        warn.update(false, ShutdownEvidence::Missing),
        IdleMode::Dozing
    );
    // Resuming parked telemetry plays the full warning window again before Off.
    assert_eq!(
        warn.update(false, ShutdownEvidence::Parked),
        IdleMode::ShuttingDown
    );
    for _ in 1..IDLE_SHUTDOWN_WARN_TICKS {
        assert_eq!(
            warn.update(false, ShutdownEvidence::Parked),
            IdleMode::ShuttingDown
        );
    }
    assert_eq!(warn.update(false, ShutdownEvidence::Parked), IdleMode::Off);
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
fn imu_slot_with_missing_or_stale_telemetry_is_conservative() {
    // Missing/stale/non-parked evidence never advances in Active, Parked, or Dozing.
    for target in [0, IDLE_PARKED_AT, IDLE_DOZING_AT, IDLE_SHUTDOWN_AT - 1] {
        let mut timer = IdleTimer::new();
        for _ in 0..target {
            timer.update(false, ShutdownEvidence::Parked);
        }
        let before = timer.mode();
        for _ in 0..16 {
            assert_eq!(timer.observe_imu_slot(false, false), before);
            assert_eq!(timer.ticks(), target);
        }
    }

    // Missing/stale evidence during ShuttingDown cancels the warning and clamps to Dozing.
    for target in [IDLE_SHUTDOWN_AT, IDLE_OFF_AT - 1] {
        let mut timer = IdleTimer::new();
        for _ in 0..target {
            timer.update(false, ShutdownEvidence::Parked);
        }
        assert_eq!(timer.mode(), IdleMode::ShuttingDown);
        assert_eq!(timer.observe_imu_slot(false, false), IdleMode::Dozing);
        assert_eq!(timer.ticks(), IDLE_SHUTDOWN_AT - 1);

        // Resuming fresh parked polls requires the full warning window again.
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::ShuttingDown
        );
        for _ in 1..IDLE_SHUTDOWN_WARN_TICKS {
            assert_eq!(
                timer.update(false, ShutdownEvidence::Parked),
                IdleMode::ShuttingDown
            );
        }
        assert_eq!(timer.update(false, ShutdownEvidence::Parked), IdleMode::Off);
    }

    // Simulated missed poll followed immediately by an IMU slot never advances or warns.
    let mut timer = IdleTimer::new();
    for _ in 0..(IDLE_SHUTDOWN_AT - 1) {
        timer.update(false, ShutdownEvidence::Parked);
    }
    assert_eq!(
        timer.update(false, ShutdownEvidence::Missing),
        IdleMode::Dozing
    );
    assert_eq!(timer.observe_imu_slot(false, false), IdleMode::Dozing);
    assert_eq!(timer.ticks(), IDLE_SHUTDOWN_AT - 1);
}

#[test]
fn imu_slot_button_press_resets_from_every_tier() {
    for target in [
        0,
        IDLE_PARKED_AT,
        IDLE_DOZING_AT,
        IDLE_SHUTDOWN_AT,
        IDLE_OFF_AT - 1,
        IDLE_OFF_AT,
    ] {
        for last_fresh_parked in [false, true] {
            let mut timer = IdleTimer::new();
            for _ in 0..target {
                timer.update(false, ShutdownEvidence::Parked);
            }
            assert_eq!(
                timer.observe_imu_slot(true, last_fresh_parked),
                IdleMode::Active
            );
            assert_eq!(timer.ticks(), 0);
        }
    }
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
fn idle_timer_pause_for_config_resets_from_every_tier() {
    for target in [
        0,
        IDLE_PARKED_AT,
        IDLE_DOZING_AT,
        IDLE_SHUTDOWN_AT,
        IDLE_OFF_AT - 1,
        IDLE_OFF_AT,
    ] {
        let mut timer = IdleTimer::new();
        for _ in 0..target {
            timer.update(false, ShutdownEvidence::Parked);
        }
        timer.pause_for_config();
        assert_eq!(timer.mode(), IdleMode::Active);
        assert_eq!(timer.ticks(), 0);
    }
}

#[test]
fn immediate_fault_kill_requires_release_and_active_fault() {
    // Boot-held button never triggers immediate fault kill even when fault is active.
    let mut boot_held = Shutdown::default();
    for _ in 0..10 {
        assert!(!boot_held.immediate_fault_kill(true, true));
    }
    // Releasing arms the guard; a fresh press with fault active triggers immediately.
    assert!(!boot_held.immediate_fault_kill(false, true));
    assert!(boot_held.immediate_fault_kill(true, true));

    // Armed guard does not kill when fault_active is false.
    let mut no_fault = Shutdown::default();
    assert!(!no_fault.immediate_fault_kill(false, false));
    assert!(!no_fault.immediate_fault_kill(true, false));
    // If a fault becomes active during a press made after prior release, it kills immediately.
    assert!(no_fault.immediate_fault_kill(true, true));

    // Unsafe cancel disarms the guard until the button is released again.
    let mut canceled = Shutdown::default();
    assert!(!canceled.update(false, ShutdownEvidence::Parked));
    assert!(!canceled.update(true, ShutdownEvidence::Unsafe));
    assert!(!canceled.immediate_fault_kill(true, true));
    assert!(!canceled.immediate_fault_kill(false, true));
    assert!(canceled.immediate_fault_kill(true, true));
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
    assert!(!ext.is_active());
    assert_eq!(ext.elapsed_ms(), 0);
    assert!(!ext.tick_ms(100));

    ext.trigger();
    assert!(ext.is_active());
    assert_eq!(ext.elapsed_ms(), 0);
    assert!(ext.tick_ms(0));
    assert_eq!(ext.elapsed_ms(), 0);

    assert!(ext.tick_ms(1_500));
    assert_eq!(ext.elapsed_ms(), 1_500);
    // Repeated trigger while already waiting does not reset the recovery deadline.
    ext.trigger();
    assert_eq!(ext.elapsed_ms(), 1_500);

    assert!(ext.tick_ms(2_499));
    assert!(ext.is_active());
    assert_eq!(ext.elapsed_ms(), 3_999);

    // At 4,000 ms, false-positive external shutdown recovers cleanly to Idle.
    assert!(!ext.tick_ms(1));
    assert_eq!(ext, ExternalShutdown::new());
    assert!(!ext.is_active());
    assert_eq!(ext.elapsed_ms(), 0);

    // Can re-trigger, cancel early, and saturate on large dt_ms.
    ext.trigger();
    assert!(ext.tick_ms(500));
    ext.cancel();
    assert_eq!(ext, ExternalShutdown::new());
    assert!(!ext.is_active());
    assert_eq!(ext.elapsed_ms(), 0);
    ext.trigger();
    assert!(!ext.tick_ms(u16::MAX));
    assert_eq!(ext, ExternalShutdown::new());
    assert!(!ext.is_active());
    assert_eq!(ext.elapsed_ms(), 0);
}

#[test]
fn comm_health_faults_only_after_alive_and_five_misses() {
    assert_eq!(COMM_TIMEOUT_MISSES, 5);

    let mut health = CommHealth::new();
    assert!(!health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert_eq!(health.silent_since_boot_ms(), 0);
    assert!(!health.comm_timeout_fault());

    // Never raises comm-timeout fault before the VESC has ever replied.
    for _ in 0..10 {
        health.record_miss();
    }
    assert_eq!(health.consecutive_misses(), 10);
    assert!(!health.comm_timeout_fault());

    // Tracks boot silence beyond 30 s and saturates cleanly.
    health.tick_ms(30_000);
    assert_eq!(health.silent_since_boot_ms(), 30_000);
    health.tick_ms(1);
    assert_eq!(health.silent_since_boot_ms(), 30_001);

    // First valid reply latches alive, clears misses, and freezes silent_since_boot_ms.
    health.record_reply();
    assert!(health.vesc_ever_alive());
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());
    health.tick_ms(5_000);
    assert_eq!(health.silent_since_boot_ms(), 30_001);

    // Fault raises only on the 5th consecutive miss.
    for expected in 1..COMM_TIMEOUT_MISSES {
        health.record_miss();
        assert_eq!(health.consecutive_misses(), expected);
        assert!(!health.comm_timeout_fault());
    }
    health.record_miss();
    assert_eq!(health.consecutive_misses(), COMM_TIMEOUT_MISSES);
    assert!(health.comm_timeout_fault());

    // Miss counter saturates at u8::MAX without wrapping the fault off.
    for _ in 0..300 {
        health.record_miss();
    }
    assert_eq!(health.consecutive_misses(), u8::MAX);
    assert!(health.comm_timeout_fault());

    // Any valid reply clears the fault immediately.
    health.record_reply();
    assert_eq!(health.consecutive_misses(), 0);
    assert!(!health.comm_timeout_fault());

    // Boot-silence counter saturates cleanly on u32::MAX.
    let mut silent = CommHealth::new();
    silent.tick_ms(u32::MAX - 10);
    silent.tick_ms(50);
    assert_eq!(silent.silent_since_boot_ms(), u32::MAX);
}
