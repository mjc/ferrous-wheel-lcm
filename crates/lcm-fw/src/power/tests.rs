use super::*;
use lcm_core::{Decivolts, FootpadState, Motion, RefloatState, Source};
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
    input_centiamps: 0,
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
            input_centiamps: -101,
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
fn update_isolates_bench_missing_evidence_from_production() {
    // Production rejects Missing evidence and requires re-release.
    let mut prod = Shutdown::default();
    assert!(!prod.update::<false>(false, ShutdownEvidence::Missing));
    for _ in 0..30 {
        assert!(!prod.update::<false>(true, ShutdownEvidence::Parked));
    }
    assert!(!prod.update::<false>(true, ShutdownEvidence::Missing));
    for _ in 0..40 {
        assert!(!prod.update::<false>(true, ShutdownEvidence::Parked));
    }

    // Bench allows Missing evidence, but still requires release and 31 samples.
    let mut bench = Shutdown::default();
    for _ in 0..40 {
        assert!(!bench.update::<true>(true, ShutdownEvidence::Missing));
    }
    assert!(!bench.update::<true>(false, ShutdownEvidence::Missing));
    for _ in 0..30 {
        assert!(!bench.update::<true>(true, ShutdownEvidence::Missing));
    }
    assert!(bench.update::<true>(true, ShutdownEvidence::Missing));

    // Unsafe evidence always disarms both production and bench until release.
    for is_bench in [false, true] {
        let mut guard = Shutdown::default();
        if is_bench {
            guard.update::<true>(false, ShutdownEvidence::Parked);
            for _ in 0..30 {
                assert!(!guard.update::<true>(true, ShutdownEvidence::Parked));
            }
            assert!(!guard.update::<true>(true, ShutdownEvidence::Unsafe));
            for _ in 0..40 {
                assert!(!guard.update::<true>(true, ShutdownEvidence::Parked));
            }
        } else {
            guard.update::<false>(false, ShutdownEvidence::Parked);
            for _ in 0..30 {
                assert!(!guard.update::<false>(true, ShutdownEvidence::Parked));
            }
            assert!(!guard.update::<false>(true, ShutdownEvidence::Unsafe));
            for _ in 0..40 {
                assert!(!guard.update::<false>(true, ShutdownEvidence::Parked));
            }
        }
    }
}

#[test]
fn idle_timer_transitions_through_all_tiers_on_parked_evidence() {
    let mut timer = IdleTimer::new();
    assert_eq!(timer.mode(), IdleMode::Active);
    assert_eq!(timer.ticks(), 0);

    for expected_tick in 1..IDLE_DEFAULT_AT {
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::Active
        );
        assert_eq!(timer.ticks(), expected_tick);
    }
    assert_eq!(
        timer.update(false, ShutdownEvidence::Parked),
        IdleMode::Default
    );
    assert_eq!(timer.ticks(), IDLE_DEFAULT_AT);

    for _ in (IDLE_DEFAULT_AT + 1)..IDLE_DOZING_AT {
        assert_eq!(
            timer.update(false, ShutdownEvidence::Parked),
            IdleMode::Default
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
    for target in [IDLE_DEFAULT_AT, IDLE_DOZING_AT, IDLE_SHUTDOWN_AT] {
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

    // Unsafe evidence (riding, footpads, charging, handtest, VESC fallback) resets to Active.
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
