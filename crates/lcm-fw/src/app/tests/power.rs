use super::*;

fn motor_fault_frame(code: u8) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] = lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f;
    payload[4] = code;
    payload[10..12].copy_from_slice(&600i16.to_be_bytes());
    frame(&payload)
}

fn tick_continue(app: &mut App, p: &mut Mock, ticks: usize) {
    for _ in 0..ticks {
        assert_eq!(
            app.tick_1ms(p, Some(crate::uart::UartIdle::simulated())),
            AppAction::Continue
        );
    }
}

fn observe_telemetry(app: &mut App, p: &mut Mock, frame: &[u8; 24]) -> AppAction {
    let kind = loop {
        let kind = app.next_poll_request().kind();
        if kind == PollKind::Telemetry {
            break kind;
        }
    };
    app.observe_frame(kind, Some(&frame[..usize::from(frame[1]) + 5]), p)
}

#[test]
fn sub_debounce_bounce_does_not_reset_a_held_shutdown() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let parked = parked_frame();

    tick_continue(&mut app, &mut p, 6);
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &parked),
        AppAction::Continue
    );
    p.button = true;
    tick_continue(&mut app, &mut p, 5);
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &parked),
        AppAction::Continue
    );
    let hold_before_bounce = app.shutdown.hold_step();
    assert!(hold_before_bounce > 0);

    p.button = false;
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &parked),
        AppAction::Continue
    );
    assert_eq!(app.shutdown.hold_step(), hold_before_bounce + 1);
    p.button = true;
    tick_continue(&mut app, &mut p, 5);
}

#[test]
fn boot_release_and_fault_reply_do_not_cut_power_before_debounce() {
    let mut p = Mock {
        button: true,
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    tick_continue(&mut app, &mut p, 10);

    p.button = false;
    let fault = motor_fault_frame(3);
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &fault),
        AppAction::Continue
    );
    assert!(
        app.telemetry.current().is_some(),
        "fault frame was not accepted"
    );
    assert!(app.telemetry.fresh_input().fault());
    assert_eq!(
        app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
        AppAction::Continue
    );
}

#[test]
fn debounced_new_press_still_kills_immediately_on_motor_fault() {
    let mut p = Mock {
        button: true,
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    tick_continue(&mut app, &mut p, 10);

    p.button = false;
    tick_continue(&mut app, &mut p, usize::from(crate::input::DEBOUNCE_MS));
    let fault = motor_fault_frame(3);
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &fault),
        AppAction::Continue
    );

    p.button = true;
    tick_continue(&mut app, &mut p, usize::from(crate::input::DEBOUNCE_MS) - 1);
    assert_eq!(
        app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
        AppAction::Shutdown
    );
}

#[test]
fn debounced_hold_still_shuts_down_after_31_parked_samples() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let parked = parked_frame();

    tick_continue(&mut app, &mut p, 6);
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &parked),
        AppAction::Continue
    );
    p.button = true;
    tick_continue(&mut app, &mut p, usize::from(crate::input::DEBOUNCE_MS));
    let pets_after_debounce = p.pets;
    for _ in 0..30 {
        assert_eq!(
            observe_telemetry(&mut app, &mut p, &parked),
            AppAction::Continue
        );
        tick_continue(
            &mut app,
            &mut p,
            usize::try_from(crate::power::IDLE_TICK_MS).unwrap(),
        );
    }
    assert_eq!(
        p.pets,
        pets_after_debounce + 30 * crate::power::IDLE_TICK_MS
    );
    assert_eq!(
        observe_telemetry(&mut app, &mut p, &parked),
        AppAction::Shutdown
    );
}

#[test]
fn shutdown_countdown_accelerates_until_power_off() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let input = app.telemetry.fresh_input();
    let mut ticks = Vec::new();

    for step in 0..=30 {
        let pressed = step != 0;
        assert!(!app.shutdown.update(pressed, ShutdownEvidence::Parked));
        assert_eq!(app.shutdown.hold_step(), step);

        // Sample the buzzer throughout the hold step, including the gaps between ticks.
        p.buzz_seen = false;
        for _ in 0..8 {
            app.step_buzzer(&mut p, input, IdleMode::Active, false, pressed);
        }
        if p.buzz_seen {
            ticks.push(step);
        }
    }

    assert_eq!(ticks, [4, 9, 14, 18, 22, 25, 28, 29, 30]);
    assert!(app.shutdown.update(true, ShutdownEvidence::Parked));
}

#[test]
fn shutdown_warning_tone_fires_once_per_period_under_tick_1ms() {
    let period_ms = usize::from(super::SHUTDOWN_WARN_PERIOD_MS);
    let sample_ms = period_ms * 2;
    let parked = parked_frame();
    let ext_shutdown = frame(&[vesc_protocol::comm::COMM_CUSTOM_APP_DATA, 202, 0, 1]);

    for (name, use_external) in [("idle_shutdown", false), ("external_shutdown", true)] {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.boot_batt_announced = true;
        // Let the boot-disarmed button finish debouncing before entering shutdown warning.
        tick_continue(&mut app, &mut p, usize::from(crate::input::DEBOUNCE_MS));
        // Align phase/dividers so the warning starts cleanly at ms = 0.
        assert_eq!(
            observe_telemetry(&mut app, &mut p, &parked),
            AppAction::Continue
        );
        app.buzz_div = Divider::fire_first();
        app.ws_div = Divider::new();
        app.anim_div = Divider::new();
        app.phase_div = Divider::new();
        app.phase = 0;

        if use_external {
            let kind = app.next_poll_request().kind();
            assert_eq!(
                app.observe_frame(
                    kind,
                    Some(&ext_shutdown[..usize::from(ext_shutdown[1]) + 5]),
                    &mut p
                ),
                AppAction::Continue
            );
        } else {
            while app.idle.mode() != IdleMode::ShuttingDown {
                let _ = app.idle.update(false, ShutdownEvidence::Parked);
            }
        }

        let mut buzz_trace = Vec::with_capacity(sample_ms);
        let mut led_trace = Vec::with_capacity(sample_ms);
        for _ in 0..sample_ms {
            assert_eq!(
                app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
                AppAction::Continue
            );
            buzz_trace.push(p.buzz);
            led_trace.push(p.led);
        }

        // ToneId::Shutdown (0xF0F0, 320 ms at 20 ms/bit) must play ONCE per 400 ms period:
        // 80 ms ON, 80 ms OFF, 80 ms ON, 160 ms OFF (80 ms tail + 80 ms inter-period gap).
        for (ms, &on) in buzz_trace.iter().enumerate() {
            let offset = ms % period_ms;
            let expected_on = offset < 80 || (160..240).contains(&offset);
            assert_eq!(
                on, expected_on,
                "{name}: buzzer mismatch at ms={ms} (offset={offset})"
            );
        }

        // Status LED blinks on phase & 16 == 0 (16 * 24 ms = 384 ms ON, 384 ms OFF).
        // With 0-indexed ms, the 24th tick is ms=23 and the 384th tick is ms=383.
        assert!(led_trace[0], "{name}: LED should start ON");
        assert!(
            led_trace[382],
            "{name}: LED should still be ON before 384th tick"
        );
        assert!(!led_trace[383], "{name}: LED should turn OFF on 384th tick");
        assert!(
            !led_trace[766],
            "{name}: LED should still be OFF before 768th tick"
        );
        assert!(
            led_trace[767],
            "{name}: LED should turn back ON on 768th tick"
        );
    }
}

#[test]
fn continuous_button_hold_reaches_shutdown_when_parked_and_never_while_riding() {
    // Production build with fresh parked Refloat stream reaches Shutdown at 31 held samples.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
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
    let mut riding_app = App::new(&mut p);
    let _ = riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    for _ in 0..40 {
        assert_eq!(
            riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
}

#[test]
fn stale_parked_telemetry_never_triggers_idle_shutdown_and_expires_display() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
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

fn parked_at_dv(dv: u16) -> [u8; 24] {
    refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        dv,
        None,
        &[],
    )
}

#[test]
fn idle_timeout_tracks_all_tiers_and_can_be_disabled() {
    let mut p = Mock {
        reply: Some(parked_at_dv(580)),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut saw_default = false;
    let mut saw_dozing = false;
    let mut saw_shutting_down = false;
    let mut saw_shutdown = false;
    let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
    for _ in 0..max_ticks {
        if app.idle.mode() >= IdleMode::Dozing {
            p.reply = Some(parked_at_dv(576));
        }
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
                // Frame 7936 is a slow slot, so warning starts on 7937 and runs the
                // full warning interval before Off.
                assert_eq!(
                    p.pets,
                    u32::from(crate::power::IDLE_OFF_AT) * crate::power::IDLE_TICK_MS
                );
                saw_shutdown = true;
                break;
            }
        }
    }
    assert!(
        saw_default && saw_dozing && saw_shutting_down && saw_shutdown,
        "idle timer must traverse all tiers and return Shutdown"
    );

    let mut no_timeout = App::new(&mut p);
    no_timeout
        .store
        .prefs
        .set_flag(Preferences::FLAG_IDLE_TIMEOUT, false);
    for _ in 0..max_ticks {
        assert_eq!(
            no_timeout.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert_eq!(no_timeout.idle.mode(), IdleMode::Active);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn framed_remote_shutdown_is_blocked_while_riding(
        duty in 1i8..=100i8,
        pads in arb_footpad(),
        relay in prop::collection::vec(any::<u8>(), 0..=4usize),
        decivolts in 400u16..=900u16,
    ) {
        let mut p = Mock {
            reply: Some(refloat_frame(
                lcm_core::RefloatState::Running,
                pads,
                duty,
                decivolts,
                None,
                &relay,
            )),
            ..Mock::default()
        };
        let mut app = App::new(&mut p);
        prop_assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
}

#[test]
fn parked_idle_timer_reaches_off_and_returns_shutdown() {
    let mut p = Mock {
        reply: Some(parked_at_dv(580)),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    let mut shutdown_step = None;
    let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
    for step_idx in 0..max_ticks {
        if app.idle.mode() >= IdleMode::Dozing {
            p.reply = Some(parked_at_dv(576));
        }
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shutdown_step = Some(step_idx);
            break;
        }
    }
    assert!(shutdown_step.is_some());
}

#[test]
fn flat_voltage_holds_dozing_without_charge_sense_pin() {
    // PintV on a charger has no PD2 pull-up (active_low_charge_sense = false) and
    // bridge sends FaultStartup: pack voltage holds steady with switching ripple.
    let mut p = Mock {
        reply: Some(parked_at_dv(626)),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.boot_batt_announced = true;
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    // Alternate 62.5..62.7 V ripple (matching live PintV charger CV behavior: 62.68 <-> 62.52 V)
    // and verify Shutdown is never triggered.
    for tick in 0..usize::from(crate::power::IDLE_OFF_AT) * 2 {
        let dv = if tick < usize::from(crate::power::IDLE_DOZING_AT) + 20 {
            627
        } else if tick & 1 == 0 {
            625
        } else {
            626
        };
        p.reply = Some(parked_at_dv(dv));
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert!(app.idle.mode() <= IdleMode::Dozing);
    }
    assert_eq!(app.idle.mode(), IdleMode::Dozing);
    assert!(
        !p.buzz_seen,
        "flat/rippling charger voltage must never chirp shutdown"
    );

    // Once unplugged and pack voltage drops >= 0.4 V below doze reference, it shuts down cleanly.
    p.reply = Some(parked_at_dv(622));
    let mut shutdown = false;
    for _ in 0..250 {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shutdown = true;
            break;
        }
    }
    assert!(shutdown);
}

#[test]
fn pintv_cv_to_5s_charger_pulses_stays_dozing_and_resets_countdown_until_unplugged() {
    // Live PintV full-charger pattern: 63.0 V CV -> 5 s period pulses (62.5 V base,
    // ~0.9 s at 62.9..63.0 V, ~0.6 s decay back to 62.5 V).
    const PULSE_CYCLE_DV: [u16; 50] = [
        629, 629, 629, 629, 629, 629, 630, 630, 629, 627, 627, 626, 626, 626, 626, 625, 625, 625,
        625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
        625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    ];
    let mut p = Mock {
        reply: Some(parked_at_dv(630)),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.boot_batt_announced = true;
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });

    // Sit at 63.0 V CV past IDLE_SHUTDOWN_AT so the timer reaches IDLE_SHUTDOWN_AT - 1.
    for _ in 0..usize::from(crate::power::IDLE_SHUTDOWN_AT) + 40 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    assert_eq!(app.idle.mode(), IdleMode::Dozing);

    // Transition directly from 63.0 V CV into the 5 s pulse cycle (starting in the
    // 62.5 V trough): must stay Dozing, reset its dozing countdown, and never chirp.
    for tick in 0..usize::from(crate::power::IDLE_OFF_AT) {
        let dv = PULSE_CYCLE_DV[(tick + 15) % PULSE_CYCLE_DV.len()];
        p.reply = Some(parked_at_dv(dv));
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert_eq!(app.idle.mode(), IdleMode::Dozing);
    }
    assert!(
        !p.buzz_seen,
        "CV->pulse transition must never trigger shutdown chirps"
    );
    assert!(
        app.idle.ticks() < crate::power::IDLE_DOZING_AT + 120,
        "charger pulses must keep resetting the dozing countdown (ticks={})",
        app.idle.ticks()
    );

    // Unplugging stops the pulses and drains past 0.3 V below the re-anchored ~62.6 V
    // average: after one fresh dozing period, idle auto-shutdown completes cleanly.
    p.reply = Some(parked_at_dv(622));
    let mut shutdown = false;
    for _ in 0..usize::from(crate::power::IDLE_OFF_AT) {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shutdown = true;
            break;
        }
    }
    assert!(shutdown, "unplugging after pulsing must still shut down");
}

#[test]
fn charging_inhibits_idle_shutdown_even_with_parked_telemetry() {
    let mut p = Mock {
        reply: Some(parked_at_dv(580)),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    for _ in 0..usize::from(crate::power::IDLE_OFF_AT) + 50 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert_eq!(app.charge.state(), ChargeState::Charging);
        assert_eq!(app.idle.mode(), IdleMode::Active);
    }

    // Also verify unplugging clears ChargeState and allows normal idle shutoff again.
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: true,
    });
    let mut shutdown = false;
    for _ in 0..usize::from(crate::power::IDLE_OFF_AT) * 2 {
        if app.idle.mode() >= IdleMode::Dozing {
            p.reply = Some(parked_at_dv(576));
        }
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shutdown = true;
            break;
        }
    }
    assert!(shutdown);
}

#[test]
fn full_charge_reminds_once_per_hour_and_resets_when_unplugged() {
    let mut charge = ChargeTracker::new();
    // 2 s dwell enters Full without firing a reminder.
    for _ in 0..99 {
        assert_eq!(charge.update_20ms(None, true, true), ChargeState::Charging);
        assert!(!charge.take_full_reminder());
    }
    assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
    assert!(!charge.take_full_reminder());

    // Silent through 59:59.980, fires once at exactly 1 hour (3,600,000 ms).
    let ticks_per_hour = u32::from(crate::app::charge::FULL_CHARGE_REMINDER_SECS) * 50;
    for _ in 0..ticks_per_hour - 1 {
        assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
        assert!(!charge.take_full_reminder());
    }
    assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
    assert!(charge.take_full_reminder());
    assert!(!charge.take_full_reminder());

    // Fires once more at 2 hours.
    for _ in 0..ticks_per_hour - 1 {
        assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
        assert!(!charge.take_full_reminder());
    }
    assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
    assert!(charge.take_full_reminder());

    // Unplugging resets the reminder timer completely.
    for _ in 0..10 {
        assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
    }
    assert_eq!(charge.update_20ms(None, false, true), ChargeState::None);
    assert!(!charge.take_full_reminder());
    for _ in 0..100 {
        let _ = charge.update_20ms(None, true, true);
    }
    assert_eq!(charge.state(), ChargeState::Full);
    assert!(!charge.take_full_reminder());
}

#[test]
fn stale_full_soc_clears_full_charge_latch_while_charger_remains_present() {
    let mut charge = ChargeTracker::new();
    for _ in 0..99 {
        assert_eq!(charge.update_20ms(None, true, true), ChargeState::Charging);
    }
    assert_eq!(charge.update_20ms(None, true, true), ChargeState::Full);
    assert!(!charge.take_full_reminder());

    charge.expire_full_soc();
    assert_eq!(charge.state(), ChargeState::Charging);
    assert!(!charge.take_full_reminder());
}

#[test]
fn missing_battery_polls_expire_full_charge_in_the_app() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        battery_permille: Some(990),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store
        .prefs
        .set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });

    // Repeated valid slow-slot samples hold >=99% through the full-charge dwell.
    for _ in 0..48 {
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(app.charge.state(), ChargeState::Full);
    assert!(app.lighting.battery_soc().is_full());

    // Four missed Refloat battery opportunities (and 66 polls) clear SoC and the full latch.
    p.battery_permille = None;
    for _ in 0..super::BATTERY_SOC_STALE_POLLS {
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(app.lighting.battery_soc().percent(), None);
    assert_eq!(app.charge.state(), ChargeState::Charging);
    assert!(!app.lighting.battery_soc().is_full());
}

#[test]
fn full_charge_reminder_is_taken_after_the_pending_tone_clears() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    app.boot_batt_announced = true;
    app.store
        .prefs
        .set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    app.lighting.observe_battery(Percent::MAX);

    let ticks_per_hour = u32::from(crate::app::charge::FULL_CHARGE_REMINDER_SECS) * 50;
    for _ in 0..100 + ticks_per_hour - 1 {
        let _ = app.charge.update_20ms(None, true, true);
    }
    assert_eq!(app.charge.state(), ChargeState::Full);

    // Trigger the 20 ms reminder check on a tick where buzzer does not run and pending_tone is full.
    app.pending_tone = Some(ToneId::Nack);
    app.headlight_div = Divider::fire_first();
    app.buzz_div = Divider::new();
    assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    assert_eq!(app.pending_tone, Some(ToneId::Nack));

    // Call 9 consumes Nack; call 20 runs headlight_div with pending_tone cleared and fires Ack.
    for _ in 0..20 {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    assert_eq!(app.pending_tone, Some(ToneId::Ack));
    assert!(!app.charge.take_full_reminder());

    // App::step uses the same short-circuit ordering when pending_tone is occupied.
    let mut step_p = Mock::default();
    let mut step_app = App::new(&mut step_p);
    step_app.boot_batt_announced = true;
    step_app
        .store
        .prefs
        .set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    step_app.observe_adc(AdcState {
        footpads: FootpadState::None,
        pd2_high: false,
    });
    step_app.lighting.observe_battery(Percent::MAX);
    for _ in 0..100 + ticks_per_hour - 1 {
        let _ = step_app.charge.update_20ms(None, true, true);
    }
    step_app.pending_tone = Some(ToneId::Nack);
    for _ in 0..10 {
        assert_eq!(step_app.tick_1ms(&mut step_p, None), AppAction::Continue);
    }
    // Reoccupy the pending slot immediately before the next 20 ms charge update.
    step_app.pending_tone = Some(ToneId::Nack);
    for _ in 0..10 {
        assert_eq!(step_app.tick_1ms(&mut step_p, None), AppAction::Continue);
    }
    assert_eq!(step_app.pending_tone, None);
    assert!(!step_app.charge.take_full_reminder());
}

#[test]
fn one_ms_button_glitch_does_not_reset_shutdown_hold_until_debounced_release() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    let parked = parked_frame();
    let len = usize::from(parked[1]) + SHORT_FRAME_OVERHEAD;
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&parked[..len]), &mut p),
        AppAction::Continue
    );

    // Arm button and shutdown with a debounced release, then press for DEBOUNCE_MS.
    p.button = false;
    for _ in 0..crate::input::DEBOUNCE_MS {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    p.button = true;
    for _ in 0..crate::input::DEBOUNCE_MS {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }

    // Advance shutdown hold to step 30 (one parked sample short of shutdown).
    for _ in 0..30 {
        assert_eq!(
            app.observe_frame(PollKind::Telemetry, Some(&parked[..len]), &mut p),
            AppAction::Continue
        );
    }
    assert_eq!(app.shutdown.hold_step(), 30);

    // Contact bounces shorter than DEBOUNCE_MS (1 ms and 4 ms) must not reset the hold.
    for bounce_ms in [1u8, crate::input::DEBOUNCE_MS - 1] {
        p.button = false;
        for _ in 0..bounce_ms {
            assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
        }
        p.button = true;
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
        assert_eq!(app.shutdown.hold_step(), 30);
    }

    // A full debounced release cancels the hold immediately.
    p.button = false;
    for _ in 0..crate::input::DEBOUNCE_MS {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    assert_eq!(app.shutdown.hold_step(), 0);
    p.button = true;
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&parked[..len]), &mut p),
        AppAction::Continue
    );

    // Rebuild to step 30, glitch for 1 ms, and confirm the next parked sample shuts down.
    p.button = false;
    for _ in 0..crate::input::DEBOUNCE_MS {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    p.button = true;
    for _ in 0..crate::input::DEBOUNCE_MS {
        assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    }
    for _ in 0..30 {
        assert_eq!(
            app.observe_frame(PollKind::Telemetry, Some(&parked[..len]), &mut p),
            AppAction::Continue
        );
    }
    p.button = false;
    assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    p.button = true;
    assert_eq!(app.tick_1ms(&mut p, None), AppAction::Continue);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, Some(&parked[..len]), &mut p),
        AppAction::Shutdown
    );
}

#[test]
fn scheduled_imu_tick_does_not_complete_button_shutdown_hold() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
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
    let mut idle_app = App::new(&mut p);
    p.button = false;
    p.reply = Some(parked_at_dv(580));
    while idle_app.idle.mode() != IdleMode::ShuttingDown {
        if idle_app.idle.mode() >= IdleMode::Dozing {
            p.reply = Some(parked_at_dv(576));
        }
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

#[derive(Default)]
struct WideMock {
    reply: Option<Vec<u8>>,
    button: bool,
    storage: Option<[u8; hk32f030m::EEPROM_SIZE]>,
}

impl Platform for WideMock {
    fn pet_watchdog(&mut self) {}
    fn exchange_uart_frame(&mut self, _tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        let frame = self.reply.as_ref()?;
        let len = frame.len();
        rx[..len].copy_from_slice(frame);
        Some(len)
    }
    fn set_headlights(&mut self, _level: Headlight) {}
    fn set_buzzer(&mut self, _active: bool) {}
    fn set_status_led(&mut self, _on: bool) {}
    fn delay_ms(&mut self, _ms: u32) {}
    fn show_pixels(&mut self, _pixels: &[[u8; 3]; 10]) {}
    type WriteError = ();
    fn read_eeprom_into<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        dst: &mut [u8; N],
    ) -> bool {
        let Some(storage) = self.storage.as_ref() else {
            return false;
        };
        dst.copy_from_slice(&storage[region.range()]);
        true
    }
    fn write_eeprom<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        data: &[u8; N],
    ) -> Result<(), Self::WriteError> {
        self.storage.get_or_insert([0xff; hk32f030m::EEPROM_SIZE])[region.range()]
            .copy_from_slice(data);
        Ok(())
    }
    fn button_pressed(&self) -> bool {
        self.button
    }
}

fn vesc_values_frame(erpm: i32, input_centiamps: i32) -> Vec<u8> {
    let mut payload = [0u8; 54];
    payload[0] = vesc_protocol::comm::COMM_GET_VALUES;
    payload[9..13].copy_from_slice(&input_centiamps.to_be_bytes());
    payload[23..27].copy_from_slice(&erpm.to_be_bytes());
    payload[27..29].copy_from_slice(&600i16.to_be_bytes());
    let mut out = std::vec![0u8; payload.len() + SHORT_FRAME_OVERHEAD];
    out[2..2 + payload.len()].copy_from_slice(&payload);
    assert!(seal_short_frame(&mut out));
    out
}

#[test]
fn production_allows_manual_shutdown_when_no_refloat_or_vesc_responds() {
    let mut p = WideMock::default();
    let mut app = App::new(&mut p);
    // Holding from boot without releasing must not shut down.
    p.button = true;
    for _ in 0..45 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    // Releasing and holding for 31 non-IMU polls shuts down even in production.
    p.button = false;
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
        "production build with no Refloat/FOB reply must shut down on hold"
    );
}

#[test]
fn production_allows_manual_shutdown_on_stationary_vesc_fallback_and_blocks_motion() {
    let disabled = frame(&refloat_protocol::LCM_POLL_HEADER);
    let disabled_len = usize::from(disabled[1]) + 5;
    let mut p = WideMock {
        reply: Some(disabled[..disabled_len].to_vec()),
        ..WideMock::default()
    };
    let mut app = App::new(&mut p);
    // Refloat reports Disabled -> Link transitions to COMM_GET_VALUES fallback.
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(vesc_values_frame(0, 0));
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    // Stationary VESC fallback must not auto-shut-down via IdleTimer.
    for _ in 0..50 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert_eq!(app.idle.mode(), IdleMode::Active);
    }
    // A single dropped VESC packet mid-hold must not cancel manual shutdown.
    p.button = true;
    let mut shut_down = false;
    for i in 0..45 {
        p.reply = if i == 10 {
            None
        } else {
            Some(vesc_values_frame(0, 0))
        };
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shut_down = true;
            break;
        }
    }
    assert!(
        shut_down,
        "stationary VESC fallback must allow manual hold shutdown"
    );

    // Moving VESC fallback must block manual shutdown even on a continuous hold.
    let mut moving_app = App::new(&mut p);
    p.button = false;
    p.reply = Some(disabled[..disabled_len].to_vec());
    let _ = moving_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.reply = Some(vesc_values_frame(200, 0));
    let _ = moving_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    for _ in 0..45 {
        assert_eq!(
            moving_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
}

#[test]
fn missing_telemetry_after_riding_still_blocks_manual_shutdown_until_stationary() {
    let riding = riding_frame(30);
    let riding_len = usize::from(riding[1]) + 5;
    let mut p = WideMock {
        reply: Some(riding[..riding_len].to_vec()),
        ..WideMock::default()
    };
    let mut app = App::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    // Drop replies after riding: manual shutdown must stay blocked (mid-ride glitch guard).
    p.button = false;
    p.reply = None;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.button = true;
    for _ in 0..45 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    // Once stationary VESC fallback confirms the wheel stopped, release + hold shuts down.
    p.button = false;
    p.reply = Some(vesc_values_frame(0, 0));
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.button = true;
    let mut shut_down = false;
    for _ in 0..45 {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shut_down = true;
            break;
        }
    }
    assert!(
        shut_down,
        "stationary VESC fallback after riding must re-enable manual shutdown"
    );
}

#[derive(Clone, Copy, Debug)]
enum PowerFrame {
    Parked,
    Riding(i8),
    Charging,
    Pads(FootpadState),
    Missing,
    VescStill,
    VescMoving,
}

fn arb_power_frame() -> impl Strategy<Value = PowerFrame> {
    prop_oneof![
        2 => Just(PowerFrame::Parked),
        2 => (1i8..=90i8).prop_map(PowerFrame::Riding),
        1 => Just(PowerFrame::Charging),
        1 => prop::sample::select(&[FootpadState::Left, FootpadState::Right, FootpadState::Both][..])
            .prop_map(PowerFrame::Pads),
        2 => Just(PowerFrame::Missing),
        1 => Just(PowerFrame::VescStill),
        1 => Just(PowerFrame::VescMoving),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn manual_shutdown_hold_respects_sticky_riding_guard_across_sequences(
        steps in prop::collection::vec((any::<bool>(), arb_power_frame()), 1..=50),
    ) {
        let mut p = WideMock::default();
        let mut app = App::new(&mut p);
        let mut rx = [0; lcm_core::MAX_FRAME];
        let mut guard_blocked = false;

        for (pressed, pf) in steps {
            p.button = pressed;
            p.reply = match pf {
                PowerFrame::Parked => {
                    let f = parked_frame();
                    Some(f[..usize::from(f[1]) + 5].to_vec())
                }
                PowerFrame::Riding(d) => {
                    let f = riding_frame(d);
                    Some(f[..usize::from(f[1]) + 5].to_vec())
                }
                PowerFrame::Charging => {
                    let f = refloat_frame(lcm_core::RefloatState::Charging, FootpadState::None, 0, 600, None, &[]);
                    Some(f[..usize::from(f[1]) + 5].to_vec())
                }
                PowerFrame::Pads(pads) => {
                    let f = refloat_frame(lcm_core::RefloatState::FaultStartup, pads, 0, 600, None, &[]);
                    Some(f[..usize::from(f[1]) + 5].to_vec())
                }
                PowerFrame::Missing => None,
                PowerFrame::VescStill => Some(vesc_values_frame(0, 0)),
                PowerFrame::VescMoving => Some(vesc_values_frame(250, 0)),
            };
            let next_tick = app.tick.wrapping_add(1);
            let is_slow_slot = next_tick.is_multiple_of(SLOW_SLOT_PERIOD);
            let action = app.step(&mut p, &mut rx);
            if !is_slow_slot {
                match pf {
                    PowerFrame::Riding(_) | PowerFrame::Charging | PowerFrame::Pads(_) | PowerFrame::VescMoving => {
                        if app.telemetry.fresh_current().is_some() {
                            guard_blocked = true;
                        }
                    }
                    PowerFrame::Parked | PowerFrame::VescStill => {
                        if app.telemetry.fresh_current().is_some() && app.telemetry.allows_fault_kill() {
                            guard_blocked = false;
                        }
                    }
                    PowerFrame::Missing => {}
                }
            }
            if guard_blocked {
                prop_assert_ne!(
                    action,
                    AppAction::Shutdown,
                    "sticky riding guard must block shutdown for frame {:?}",
                    pf
                );
            }
            if action == AppAction::Shutdown {
                prop_assert!(app.telemetry.allows_fault_kill());
                break;
            }
        }
    }

    #[test]
    fn bms_heartbeat_and_external_shutdown_invariants(
        deltas in prop::collection::vec(0u16..=1_000u16, 1..=30),
        trigger_at in 0usize..30,
        has_telemetry in any::<bool>(),
    ) {
        let mut bms = super::super::bms::BmsState::new();
        let mut elapsed_hb: u32 = 0;
        let mut ext_remaining: Option<u32> = None;

        for (i, dt) in deltas.into_iter().enumerate() {
            if i == trigger_at {
                bms.trigger_external_shutdown();
                ext_remaining = Some(u32::from(crate::power::EXTERNAL_SHUTDOWN_WAIT_MS));
            }
            bms.tick_heartbeat_ms(dt);
            elapsed_hb = (elapsed_hb + u32::from(dt)) % 1_000;
            prop_assert_eq!(bms.status_led_steady(true, has_telemetry), elapsed_hb < 500);
            prop_assert_eq!(bms.status_led_steady(false, has_telemetry), has_telemetry);

            let active = bms.tick_external_shutdown_ms(dt);
            if let Some(rem) = ext_remaining.as_mut() {
                *rem = rem.saturating_sub(u32::from(dt));
                let expected = *rem > 0;
                prop_assert_eq!(active, expected);
                prop_assert_eq!(bms.is_external_shutdown_active(), expected);
                if !expected {
                    ext_remaining = None;
                }
            } else {
                prop_assert!(!active);
                prop_assert!(!bms.is_external_shutdown_active());
            }
        }
    }
}
