use super::*;

#[test]
fn continuous_button_hold_reaches_shutdown_when_parked_and_never_while_riding() {
    // Production build with fresh parked Refloat stream reaches Shutdown at 31 held samples.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.button = true;
    let mut shut_down = false;
    for _ in 0..40 {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shut_down = true;
            break;
        }
    }
    assert!(
        shut_down,
        "continuous 31-tick button hold while parked must shut down"
    );

    // Production build with riding telemetry must never shut down on hold.
    p.button = false;
    p.reply = Some(riding_frame(30));
    let mut riding_app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    for _ in 0..40 {
        assert_eq!(
            riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }

    // Bench build with missing telemetry (bridge mode) shuts down on 31-tick hold.
    p.button = false;
    p.reply = None;
    let mut bench_app = App::<lcm_core::PintV, true>::new(&mut p);
    let _ = bench_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    let mut bench_shut_down = false;
    for _ in 0..40 {
        if bench_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            bench_shut_down = true;
            break;
        }
    }
    assert!(
        bench_shut_down,
        "bench-ota hold with missing telemetry must shut down"
    );
}

#[test]
fn stale_parked_telemetry_never_triggers_idle_shutdown_and_expires_display() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert!(app.telemetry.current().is_some());

    // Drop UART replies completely: idle timer must NEVER reach Shutdown and cache clears.
    p.reply = None;
    for _ in 0..crate::power::IDLE_OFF_AT + 10 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    assert!(app.telemetry.current().is_none());
    assert!(app.idle.mode() < IdleMode::ShuttingDown);
}

#[test]
fn idle_timeout_tracks_all_tiers_and_can_be_disabled() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let mut saw_default = false;
    let mut saw_dozing = false;
    let mut saw_shutting_down = false;
    let mut saw_shutdown = false;
    let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
    for _ in 0..max_ticks {
        let step = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        match app.idle.mode() {
            IdleMode::Active => {}
            IdleMode::Parked => saw_default = true,
            IdleMode::Dozing => saw_dozing = true,
            IdleMode::ShuttingDown => {
                saw_shutting_down = true;
                assert_eq!(step, AppAction::Continue);
            }
            IdleMode::Off => {
                assert_eq!(step, AppAction::Shutdown);
                // Frame 7936 is an IMU slot, so warning starts on 7937.
                // A further fourteen frames include the full warning interval.
                assert_eq!(p.pets, 7951);
                saw_shutdown = true;
                break;
            }
        }
    }
    assert!(
        saw_default && saw_dozing && saw_shutting_down && saw_shutdown,
        "idle timer must traverse all tiers and return Shutdown"
    );

    let mut no_timeout = App::<lcm_core::PintV, false>::new(&mut p);
    no_timeout.store.prefs.idle_timeout_enabled = false;
    for _ in 0..max_ticks {
        assert_eq!(
            no_timeout.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert_eq!(no_timeout.idle.mode(), IdleMode::Active);
    }
}

#[test]
fn framed_remote_shutdown_is_blocked_while_riding() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::Running,
            FootpadState::None,
            30,
            600,
            None,
            &[9],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
}

#[test]
fn parked_idle_timer_reaches_off_and_returns_shutdown() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let mut shutdown_step = None;
    let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
    for step_idx in 0..max_ticks {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shutdown_step = Some(step_idx);
            break;
        }
    }
    assert!(shutdown_step.is_some());
}

#[test]
fn scheduled_imu_tick_does_not_complete_button_shutdown_hold() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    // Arm shutdown hold with a released tick (tick 1).
    p.button = false;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    // Hold button across 30 non-IMU parked ticks (ticks 2..=35 has 4 IMU ticks: 8,16,24,32 -> 30 non-IMU ticks).
    p.button = true;
    let mut parked_samples = 0u8;
    while parked_samples < 30 {
        let next_tick = app.tick.wrapping_add(1);
        let is_imu = next_tick & 7 == 0;
        p.reply = if is_imu { None } else { Some(parked_frame()) };
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        if !is_imu {
            parked_samples += 1;
        }
    }
    // Force the very next tick to be an IMU tick with missing reply: must NOT complete the 31st hold!
    app.tick = 7;
    p.reply = None;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    // Releasing the button ON an IMU tick must cancel the 30-sample hold immediately,
    // so pressing again on the very next parked tick does NOT shut down.
    app.tick = 7;
    p.button = false;
    p.reply = None;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.button = true;
    p.reply = Some(parked_frame());
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );

    // Pressing the button ON an IMU tick during ShuttingDown must immediately cancel idle shutdown.
    let mut idle_app = App::<lcm_core::PintV, false>::new(&mut p);
    p.button = false;
    p.reply = Some(parked_frame());
    while idle_app.idle.mode() != IdleMode::ShuttingDown {
        let _ = idle_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    idle_app.tick = 7;
    p.button = true;
    p.reply = None;
    assert_eq!(
        idle_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert_eq!(idle_app.idle.mode(), IdleMode::Active);
}
