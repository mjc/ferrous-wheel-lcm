use super::*;

fn boot_test_prefs(boot: Effect, idle: Effect, ride: Effect) -> Preferences {
    let mut prefs = Preferences::defaults();
    prefs.status_brightness = Percent::MAX;
    prefs.personal_color_hue = 0;
    prefs.apply_animation(AnimSlot::Boot, boot);
    prefs.apply_animation(AnimSlot::Idle, idle);
    prefs.apply_animation(AnimSlot::Ride, ride);
    prefs
}

fn expected_comm_heartbeat(phase: u8) -> [[u8; 3]; BAR_PIXELS] {
    let level = 16 + lcm_core::anim::scale_u8(64, lcm_core::anim::tri_wave(phase));
    [[level, 0, level]; BAR_PIXELS]
}

#[test]
fn steady_doze_is_distinct_from_the_magenta_link_loss_heartbeat() {
    let mut board = Mock::default();
    let mut lighting = Lighting::new();
    let mut prefs = Preferences::defaults();
    prefs.personal_color_hue = 200;
    prefs.apply_bar_effect(Effect::Interference);
    let sample = safe_telemetry();
    lighting.observe_sample(&sample, None);
    let display = sample.display_sample();
    let mut marker = [[0; 3]; BAR_PIXELS];
    marker[4..6].fill([8; 3]);
    let parked = LightingFlags::default().with_parked_display(true);
    let fault = LightingFlags::default().with_comm_fault(true);
    for (telemetry, flags) in [
        (Some(&display), parked),
        (Some(&display), fault),
        (None, fault),
        (Some(&display), parked),
    ] {
        for phase in 0..=u8::MAX {
            let expected = if flags.comm_fault() {
                expected_comm_heartbeat(phase)
            } else {
                marker
            };
            lighting.render_pixels(
                &mut board,
                &LightingInput {
                    telemetry,
                    prefs: &prefs,
                    mode: IdleMode::Dozing,
                    active_slot: None,
                    charge_state: ChargeState::None,
                    flags: flags.with_advance_anim(true),
                    phase,
                    dt_ms: 8,
                },
            );
            assert_eq!(board.pixels, expected, "phase {phase}");
        }
    }
}

fn expected_solid_red(intensity: u8) -> [[u8; 3]; BAR_PIXELS] {
    let mut pixels = [[0; 3]; BAR_PIXELS];
    let mut anim = Animator::new();
    anim.render_effect(Effect::Solid, 0, intensity, &mut pixels);
    pixels
}

fn fault_frame(fault: u8) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[..3].copy_from_slice(&refloat_protocol::LCM_POLL_HEADER);
    payload[3] = LcmFlags {
        state: lcm_core::RefloatState::FaultStartup,
        footpad: FootpadState::None,
        handtest: false,
    }
    .encode();
    payload[4] = fault;
    let v = 600i16.to_be_bytes();
    payload[10] = v[0];
    payload[11] = v[1];
    frame(&payload)
}

fn charging_frame(decivolts: u16) -> [u8; 24] {
    refloat_frame(
        lcm_core::RefloatState::Charging,
        FootpadState::None,
        0,
        decivolts,
        None,
        &[],
    )
}

#[test]
fn boot_animation_is_one_shot_and_does_not_repeat_at_tick_257() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let boot_pixels = expected_solid_red(255);

    // Tick 1: first eligible parked frame plays Boot (4,000 ms = 53 ticks at 76 ms).
    step_continue(&mut app, &mut p);
    assert_eq!(app.tick, 1);
    assert_eq!(p.pixels, boot_pixels);

    // Advance past 4,000 ms boot duration + ~750 ms fade-to-black.
    for _ in 2..=95 {
        step_continue(&mut app, &mut p);
    }
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);

    // Advance through tick 256 -> tick 257 (wrapped u8 tick == 1).
    for _ in 96..=257 {
        step_continue(&mut app, &mut p);
    }
    assert_eq!(app.tick, 1);
    assert_eq!(
        p.pixels, [[0; 3]; BAR_PIXELS],
        "Boot animation must not repeat when u8 tick wraps back to 1 at tick 257"
    );
}

#[test]
fn boot_animation_waits_for_first_telemetry_and_skips_when_riding_or_overridden() {
    // First telemetry frame missed -> plays Boot once when parked telemetry arrives on tick 2.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let boot_pixels = expected_solid_red(255);

    // Let the boot-disarmed button reach its released state before the first
    // telemetry frame; otherwise raw and debounced release can disagree.
    step_continue(&mut app, &mut p);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
    assert_eq!(p.lights, Headlight::OFF);

    p.reply = Some(parked_frame());
    step_continue(&mut app, &mut p);
    assert_eq!(
        p.pixels, boot_pixels,
        "Boot should play on the first eligible parked telemetry frame after a missed tick 1"
    );

    for _ in 0..95 {
        step_continue(&mut app, &mut p);
    }
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);

    // First telemetry is riding -> must NOT show Boot late when parked later.
    let mut ride_p = Mock::default();
    let mut ride_app = App::new(&mut ride_p);
    ride_app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    step_continue(&mut ride_app, &mut ride_p);
    ride_p.reply = Some(riding_frame(20));
    step_continue(&mut ride_app, &mut ride_p);
    assert_eq!(ride_p.pixels, [[0; 3]; BAR_PIXELS]);
    ride_p.reply = Some(parked_frame());
    step_continue(&mut ride_app, &mut ride_p);
    assert_eq!(
        ride_p.pixels, [[0; 3]; BAR_PIXELS],
        "Boot must not show late after riding"
    );

    // First telemetry is a higher-priority condition -> must NOT show Boot late once cleared.
    for (name, initial_frame, status_leds_enabled, low_soc) in [
        ("charging", charging_frame(600), true, false),
        ("critical_battery", parked_frame(), true, true),
        (
            "locked",
            refloat_frame(
                lcm_core::RefloatState::Disabled,
                FootpadState::None,
                0,
                600,
                None,
                &[],
            ),
            true,
            false,
        ),
        ("fault", fault_frame(3), true, false),
        (
            "footpad",
            refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::Left,
                0,
                600,
                None,
                &[],
            ),
            true,
            false,
        ),
        ("status_leds_off", parked_frame(), false, false),
    ] {
        let mut hp = Mock::default();
        let mut happ = App::new(&mut hp);
        happ.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
        // A green Boot color distinguishes the one-shot animation from the
        // fixed red fault overlay that may have hidden it on the first frame.
        happ.store.prefs.personal_color_hue = 96;
        happ.store
            .prefs
            .apply_status_leds_enabled(status_leds_enabled);
        if low_soc {
            happ.lighting.observe_battery(Percent::try_new(3).unwrap());
        }
        step_continue(&mut happ, &mut hp);
        hp.reply = Some(initial_frame);
        for _ in 0..8 {
            step_continue(&mut happ, &mut hp);
            if happ.telemetry.current().is_some() {
                break;
            }
        }
        if name == "fault" {
            assert!(happ.telemetry.live().is_some_and(|r| r.fault()));
            assert_eq!(&hp.pixels[..3], &[[255, 0, 0]; 3]);
            assert_eq!(&hp.pixels[3..], &[[0; 3]; BAR_PIXELS - 3]);
        }

        happ.store.prefs.apply_status_leds_enabled(true);
        if low_soc {
            happ.lighting.observe_battery(Percent::try_new(80).unwrap());
        }
        hp.reply = Some(parked_frame());
        step_continue(&mut happ, &mut hp);
        let mut expected_boot = [[0; 3]; BAR_PIXELS];
        Animator::new().render_effect(Effect::Solid, 96, 255, &mut expected_boot);
        assert_ne!(
            hp.pixels, expected_boot,
            "Boot must not show late after {name}"
        );
        // After the ~750 ms fade-to-black completes, Off renders completely dark.
        for _ in 0..40 {
            step_continue(&mut happ, &mut hp);
        }
        assert_eq!(
            hp.pixels, [[0; 3]; BAR_PIXELS],
            "Off must fade cleanly to black after {name}"
        );
    }
}

fn arb_setting_slot() -> impl Strategy<Value = SettingSlot> {
    prop::sample::select(
        &[
            SettingSlot::Brightness,
            SettingSlot::BarLook,
            SettingSlot::DutyAlarm,
            SettingSlot::IdleTimeout,
        ][..],
    )
}

fn arb_charge_state() -> impl Strategy<Value = super::super::charge::ChargeState> {
    use super::super::charge::ChargeState;
    prop::sample::select(&[ChargeState::None, ChargeState::Charging, ChargeState::Full][..])
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn lighting_overlay_precedence_matrix(
        has_telemetry in any::<bool>(),
        ext_shutdown in any::<bool>(),
        mode in prop::sample::select(&[IdleMode::Active, IdleMode::Parked, IdleMode::Dozing, IdleMode::ShuttingDown][..]),
        active_slot in prop::option::of(arb_setting_slot()),
        menu_marker in any::<bool>(),
        toggle_flash in prop::option::of(any::<bool>()),
        handtest in any::<bool>(),
        comm_fault in any::<bool>(),
        fault_code in prop::option::of(1u8..=15u8),
        charge_state in arb_charge_state(),
        soc_pct in prop::option::of(0u8..=100u8),
        pads in arb_footpad(),
        phase in any::<u8>(),
        prefs in arb_prefs(),
    ) {
        let mut p = Mock::default();
        let mut lighting = Lighting::new();
        if let Some(pct) = soc_pct {
            lighting.observe_battery(Percent::try_new(pct).unwrap());
        }
        let mut t = safe_telemetry();
        t.source = Source::Refloat {
            state: lcm_core::RefloatState::FaultStartup,
            handtest,
            brightness: None,
        };
        t.pads = pads;
        t.fault = fault_code.and_then(NonZeroU8::new);
        if has_telemetry {
            lighting.observe_sample(&t, None);
        }
        if let Some(en) = toggle_flash {
            lighting.trigger_toggle_flash(en);
        }

        let flags = LightingFlags::default()
            .with_parked_display(true)
            .with_external_shutdown(ext_shutdown)
            .with_comm_fault(comm_fault)
            .with_menu_marker(menu_marker);
        let dt_ms = 20u16;
        lighting.render_pixels(
            &mut p,
            &LightingInput {
                telemetry: has_telemetry.then_some(&t.display_sample()),
                prefs: &prefs,
                mode,
                active_slot,
                charge_state,
                flags,
                phase,
                dt_ms,
            },
        );

        if !has_telemetry {
            if ext_shutdown {
                let end = usize::from(10 - lcm_core::anim::rem_by_10(phase >> 3));
                prop_assert_eq!(&p.pixels[..end], &[[255, 0, 0]; BAR_PIXELS][..end]);
                prop_assert_eq!(&p.pixels[end..], &[[0; 3]; BAR_PIXELS][end..]);
            } else if comm_fault {
                prop_assert_eq!(p.pixels, expected_comm_heartbeat(phase));
            } else {
                prop_assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
            }
            return Ok(());
        }

        if ext_shutdown {
            let end = usize::from(10 - lcm_core::anim::rem_by_10(phase >> 3));
            prop_assert_eq!(&p.pixels[..end], &[[255, 0, 0]; BAR_PIXELS][..end]);
            prop_assert_eq!(&p.pixels[end..], &[[0; 3]; BAR_PIXELS][end..]);
        } else if mode == IdleMode::ShuttingDown && phase & 16 == 0 {
            prop_assert_eq!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);
        } else if let Some(slot) = active_slot {
            if menu_marker {
                let idx = usize::from(slot.number() - 1);
                prop_assert_eq!(p.pixels[idx], [0, 200, 200]);
            } else {
                match slot {
                    SettingSlot::Brightness => {
                        let count = usize::from(lcm_core::anim::pixels_for_percent(
                            prefs.headlight_preset.percent(),
                        ));
                        prop_assert_eq!(&p.pixels[..count], &[[200; 3]; BAR_PIXELS][..count]);
                        prop_assert_eq!(&p.pixels[count..], &[[0; 3]; BAR_PIXELS][count..]);
                    }
                    SettingSlot::DutyAlarm => {
                        let count = usize::from(7 + prefs.duty_alert_pct.stop_index());
                        prop_assert_eq!(&p.pixels[..count], &[[255, 0, 0]; BAR_PIXELS][..count]);
                        prop_assert_eq!(&p.pixels[count..], &[[0; 3]; BAR_PIXELS][count..]);
                    }
                    SettingSlot::IdleTimeout => {
                        let rgb = if prefs.idle_timeout_enabled() {
                            [0, 200, 0]
                        } else {
                            [200, 0, 0]
                        };
                        prop_assert_eq!(p.pixels, [rgb; BAR_PIXELS]);
                    }
                    SettingSlot::BarLook => {}
                }
            }
        } else if let Some(enabled) = toggle_flash {
            let intensity = vesc_math::scale_ratio_floor::<255, 500, 500>(u32::from(500 - dt_ms))
                .to_le_bytes()[0];
            let rgb = if enabled { [0, intensity, 0] } else { [intensity, 0, 0] };
            prop_assert_eq!(p.pixels, [rgb; BAR_PIXELS]);
        } else if handtest {
            let mut expected = [[0; 3]; BAR_PIXELS];
            let mut anim = Animator::new();
            let st_int = lcm_core::anim::scale_pct_to_u8(prefs.status_brightness).max(128);
            anim.render_handtest_idle(pads, phase, st_int, &mut expected);
            prop_assert_eq!(p.pixels, expected);
        } else if comm_fault {
            prop_assert_eq!(p.pixels, expected_comm_heartbeat(phase));
        } else if let Some(code) = fault_code {
            let count = usize::from(code.min(10));
            let blink = if (phase >> 5) & 1 == 0 { 255 } else { 63 };
            prop_assert_eq!(&p.pixels[..count], &[[blink, 0, 0]; BAR_PIXELS][..count]);
            prop_assert_eq!(&p.pixels[count..], &[[0; 3]; BAR_PIXELS][count..]);
        }
    }

    #[test]
    fn boot_animation_never_replays_after_completion_or_override(
        override_kind in 0u8..7u8,
        extra_ticks in 1u8..=40u8,
    ) {
        let (initial_frame, status_leds_on, low_soc) = match override_kind {
            0 => (riding_frame(20), true, false),
            1 => (charging_frame(600), true, false),
            2 => (parked_frame(), true, true),
            3 => (
                refloat_frame(lcm_core::RefloatState::Disabled, FootpadState::None, 0, 600, None, &[]),
                true,
                false,
            ),
            4 => (fault_frame(3), true, false),
            5 => (
                refloat_frame(lcm_core::RefloatState::FaultStartup, FootpadState::Left, 0, 600, None, &[]),
                true,
                false,
            ),
            _ => (parked_frame(), false, false),
        };
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
        app.store.prefs.personal_color_hue = 96;
        app.store.prefs.apply_status_leds_enabled(status_leds_on);
        if low_soc {
            app.lighting.observe_battery(Percent::try_new(3).unwrap());
        }
        step_continue(&mut app, &mut p);
        p.reply = Some(initial_frame);
        let mut boot_pixels = [[0; 3]; BAR_PIXELS];
        Animator::new().render_effect(Effect::Solid, 96, 255, &mut boot_pixels);
        for _ in 0..8 {
            step_continue(&mut app, &mut p);
            if app.telemetry.current().is_some() {
                break;
            }
        }

        app.store.prefs.apply_status_leds_enabled(true);
        if low_soc {
            app.lighting.observe_battery(Percent::try_new(80).unwrap());
        }
        p.reply = Some(parked_frame());
        for _ in 0..extra_ticks {
            step_continue(&mut app, &mut p);
            prop_assert_ne!(
                p.pixels,
                boot_pixels,
                "Boot must not replay after override kind {}",
                override_kind
            );
        }
    }
}

fn vesc_selective_motion_frame(
    decivolts: u16,
    battery_permille: u16,
    erpm: i32,
    input_centiamps: i32,
    duty_permille: i16,
) -> [u8; 25] {
    let mut payload = [0u8; 20];
    payload[0] = vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE;
    payload[1..5].copy_from_slice(&lcm_core::VALUES_SETUP_SELECTIVE_MASK.to_be_bytes());
    payload[5..9].copy_from_slice(&input_centiamps.to_be_bytes());
    payload[9..11].copy_from_slice(&duty_permille.to_be_bytes());
    payload[11..15].copy_from_slice(&erpm.to_be_bytes());
    payload[15..17].copy_from_slice(&i16::try_from(decivolts).unwrap().to_be_bytes());
    payload[17..19].copy_from_slice(&i16::try_from(battery_permille).unwrap().to_be_bytes());
    let mut out = [0u8; 25];
    out[2..22].copy_from_slice(&payload);
    assert!(seal_short_frame(&mut out));
    out
}

fn tick_render_frame(app: &mut App, p: &mut Mock) {
    for _ in 0..8 {
        assert_eq!(
            app.tick_1ms(p, Some(crate::uart::UartIdle::simulated())),
            AppAction::Continue
        );
    }
}

fn next_telemetry_kind(app: &mut App) -> PollKind {
    loop {
        let kind = app.next_poll_request().kind();
        if kind == PollKind::Telemetry {
            return kind;
        }
    }
}

#[test]
fn generic_vesc_fallback_shows_parked_battery_gauge_only_when_stationary_and_clear() {
    // Exact reproduction: 55% selective battery, 60 V, 0 ERPM, 0 duty, 0 current.
    let mut refloat_p = Mock {
        reply: Some(parked_frame()),
        battery_permille: Some(550),
        ..Mock::default()
    };
    let mut refloat_app = App::new(&mut refloat_p);
    refloat_app.store.prefs = boot_test_prefs(Effect::Battery, Effect::Battery, Effect::Rainbow);
    for _ in 0..8 {
        step_continue(&mut refloat_app, &mut refloat_p);
    }
    let refloat_pixels = refloat_p.pixels;

    let mut parked_sample = safe_telemetry();
    parked_sample.decivolts = lcm_core::Decivolts::try_new(600).unwrap();
    let mut expected_battery = [[0; 3]; BAR_PIXELS];
    status_bar_with_options(
        Percent::try_new(55).unwrap(),
        &parked_sample,
        255,
        refloat_app.store.prefs.duty_alert_pct.get(),
        None,
        &mut expected_battery,
    );
    assert_eq!(refloat_pixels, expected_battery);

    // Put a second app into generic VESC fallback using the same 55% / 60 V / 0 ERPM / 0 duty reply.
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Battery, Effect::Battery, Effect::Rainbow);
    let disabled = frame(&refloat_protocol::LCM_POLL_HEADER);
    let disabled_len = usize::from(disabled[1]) + SHORT_FRAME_OVERHEAD;
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&disabled[..disabled_len]), &mut p),
        AppAction::Continue
    );
    let vesc_parked = vesc_selective_motion_frame(600, 550, 0, 0, 0);
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_parked), &mut p),
        AppAction::Continue
    );
    tick_render_frame(&mut app, &mut p);
    assert_eq!(app.telemetry.current().unwrap().source, Source::Vesc);
    assert!(
        app.telemetry
            .live()
            .is_some_and(super::super::telemetry::Reading::allows_parked_display)
    );
    assert!(
        !app.telemetry
            .live()
            .is_some_and(super::super::telemetry::Reading::allows_parked_actions),
        "generic VESC must not authorize Refloat-only parked actions / idle auto-shutdown"
    );
    assert_eq!(
        p.pixels, refloat_pixels,
        "parked generic VESC fallback must match Refloat 55% battery gauge instead of Rainbow"
    );

    // Confirm a generic VESC sample never advances the idle timer toward shutdown.
    let idle_before = app.idle.ticks();
    assert_eq!(app.idle.mode(), IdleMode::Active);
    for _ in 0..10 {
        let kind = app.next_poll_request().kind();
        let reply = if kind == PollKind::Telemetry {
            Some(vesc_parked.as_slice())
        } else {
            None
        };
        assert_eq!(app.observe_frame(kind, reply, &mut p), AppAction::Continue);
    }
    assert_eq!(app.idle.ticks(), idle_before);
    assert_eq!(app.idle.mode(), IdleMode::Active);

    // An active local ADC footpad disables parked display, blocks OTA, and renders footpad feedback.
    app.observe_adc(AdcState {
        footpads: FootpadState::Left,
        pd2_high: false,
    });
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_parked), &mut p),
        AppAction::Continue
    );
    assert!(
        !app.telemetry
            .live()
            .is_some_and(super::super::telemetry::Reading::allows_parked_display)
    );
    assert!(!app.telemetry.allows_enter_ota());
    tick_render_frame(&mut app, &mut p);
    assert_ne!(p.pixels, expected_battery);

    // Clearing pads restores parked battery gauge.
    app.observe_adc(AdcState::default());
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&vesc_parked), &mut p),
        AppAction::Continue
    );
    tick_render_frame(&mut app, &mut p);
    assert!(
        app.telemetry
            .live()
            .is_some_and(super::super::telemetry::Reading::allows_parked_display)
    );
    assert_eq!(p.pixels, expected_battery);

    // Nonzero speed (both inside and above PARKED_MAX_ERPM) and nonzero current
    // disable parked display and select AnimSlot::Ride (Rainbow).
    for (erpm, current_ca, duty_pm, blocks_fault_kill) in
        [(50, 0, 0, false), (150, 0, 200, true), (0, 150, 200, true)]
    {
        let vesc_moving = vesc_selective_motion_frame(600, 550, erpm, current_ca, duty_pm);
        let kind = next_telemetry_kind(&mut app);
        assert_eq!(
            app.observe_frame(kind, Some(&vesc_moving), &mut p),
            AppAction::Continue
        );
        assert!(
            !app.telemetry
                .live()
                .is_some_and(super::super::telemetry::Reading::allows_parked_display),
            "erpm={erpm} current_ca={current_ca} must disable parked display"
        );
        assert!(!app.telemetry.allows_enter_ota());
        assert_eq!(app.telemetry.allows_fault_kill(), !blocks_fault_kill);
        tick_render_frame(&mut app, &mut p);
        assert_ne!(
            p.pixels, expected_battery,
            "moving VESC (erpm={erpm} current_ca={current_ca}) must render Ride effect, not parked battery"
        );

        // Return to parked restores the battery gauge.
        let kind = next_telemetry_kind(&mut app);
        assert_eq!(
            app.observe_frame(kind, Some(&vesc_parked), &mut p),
            AppAction::Continue
        );
        tick_render_frame(&mut app, &mut p);
        assert_eq!(p.pixels, expected_battery);
    }

    // Stale VESC disables parked display immediately while malformed/out-of-range selective battery
    // never fabricates a percentage; once SoC expires, Effect::Battery renders dark.
    let kind = next_telemetry_kind(&mut app);
    assert_eq!(app.observe_frame(kind, None, &mut p), AppAction::Continue);
    assert!(!app.telemetry.is_fresh());
    assert!(
        !app.telemetry
            .live()
            .is_some_and(super::super::telemetry::Reading::allows_parked_display)
    );

    let mut no_soc_app = App::new(&mut p);
    no_soc_app.store.prefs = boot_test_prefs(Effect::Battery, Effect::Battery, Effect::Rainbow);
    let kind = no_soc_app.next_poll_request().kind();
    let _ = no_soc_app.observe_frame(kind, Some(&disabled[..disabled_len]), &mut p);
    let vesc_bad_soc = vesc_selective_motion_frame(600, 1001, 0, 0, 0);
    let kind = no_soc_app.next_poll_request().kind();
    assert_eq!(
        no_soc_app.observe_frame(kind, Some(&vesc_bad_soc), &mut p),
        AppAction::Continue
    );
    tick_render_frame(&mut no_soc_app, &mut p);
    assert!(
        no_soc_app
            .telemetry
            .live()
            .is_some_and(super::super::telemetry::Reading::allows_parked_display)
    );
    assert_eq!(no_soc_app.lighting.battery_soc().percent(), None);
    assert_eq!(
        p.pixels, [[0; 3]; BAR_PIXELS],
        "missing/out-of-range battery SoC must render dark instead of fabricating a percentage"
    );

    // Malformed payload does not refresh telemetry or fabricate SoC.
    let kind = no_soc_app.next_poll_request().kind();
    assert_eq!(
        no_soc_app.observe_frame(kind, Some(&[0x02, 0x01, 0xff]), &mut p),
        AppAction::Continue
    );
    assert!(!no_soc_app.telemetry.is_fresh());
    assert_eq!(no_soc_app.lighting.battery_soc().percent(), None);
}

#[cfg(feature = "pixel-stream")]
mod pixel_stream {
    use super::*;

    fn packet(seq: u8, pixels: [u8; 30]) -> Vec<u8> {
        packet_at_speed(seq, pixels, 0)
    }

    fn packet_at_speed(seq: u8, pixels: [u8; 30], erpm: i16) -> Vec<u8> {
        let mut body = Vec::from(&riding_frame(35)[2..14]);
        body[6..8].copy_from_slice(&erpm.to_be_bytes());
        body.extend([100, 100, 100, b'R', b'G', b'B', 1, seq]);
        body.extend(pixels);
        seal(&body)
    }

    fn seal(body: &[u8]) -> Vec<u8> {
        let mut out = std::vec![0; body.len() + SHORT_FRAME_OVERHEAD];
        out[2..2 + body.len()].copy_from_slice(body);
        assert!(seal_short_frame(&mut out));
        out
    }

    fn render(app: &mut App, p: &mut Mock, ticks: usize) {
        for _ in 0..ticks {
            assert_eq!(
                app.tick_1ms(p, Some(crate::uart::UartIdle::simulated())),
                AppAction::Continue
            );
        }
    }

    #[test]
    fn reversing_with_a_live_stream_swaps_lights_and_preserves_pixel_order() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        app.store.prefs.headlight_brightness = Percent::try_new(4).unwrap();
        let rgb = core::array::from_fn(|i| (i + 1) as u8);
        for (seq, (erpm, after_40ms, after_80ms)) in (0u8..).zip([
            (101_i16, 4, 4),
            (-100, 4, 4),
            (-101, 0, -4),
            (0, -4, -4),
            (100, -4, -4),
            (101, 0, 4),
        ]) {
            let request = app.next_poll_request();
            let frame = packet_at_speed(seq, rgb, erpm);
            app.observe_frame(request.kind(), Some(&frame), &mut p);
            for expected in [after_40ms, after_80ms] {
                render(&mut app, &mut p, 40);
                assert_eq!(p.lights.signed_percent(), expected, "at {erpm} ERPM");
                assert_eq!(p.pixels.as_flattened(), rgb);
            }
        }
    }

    #[test]
    fn arbitrary_rgb_expires_even_when_a_frozen_controller_keeps_replying() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let rgb = core::array::from_fn(|i| (i * 7 + 1) as u8);
        let frame = packet(255, rgb);
        for n in 0..4 {
            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&frame), &mut p);
            render(&mut app, &mut p, 41);
            assert_eq!(p.pixels.as_flattened() == rgb, n < 2);
        }
        let kind = app.next_poll_request().kind();
        app.observe_frame(kind, Some(&packet(0, [191; 30])), &mut p);
        render(&mut app, &mut p, 4);
        assert_eq!(p.pixels, [[191; 3]; 10]);
        let kind = app.next_poll_request().kind();
        app.observe_frame(kind, Some(&riding_frame(35)[..17]), &mut p);
        render(&mut app, &mut p, 4);
        assert_ne!(p.pixels, [[191; 3]; 10]);
    }

    #[test]
    fn primary_poll_clears_the_rgb_sequence_on_non_rgb_invalid_or_missing_reply() {
        let frame = packet(42, [73; 30]);
        let repeated = packet(42, [146; 30]);
        let body = &frame[2..frame.len() - 3];
        let non_rgb = seal(&body[..15]);
        let mut invalid = body.to_vec();
        invalid[10..12].fill(0);
        let invalid = seal(&invalid);

        for (interruption, fresh) in [
            (Some(non_rgb.as_slice()), true),
            (Some(invalid.as_slice()), false),
            (None, false),
        ] {
            let mut p = Mock::default();
            let mut app = App::new(&mut p);
            app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
            let kind = app.next_poll_request().kind();
            assert_eq!(kind, PollKind::Telemetry);
            app.observe_frame(kind, Some(&frame), &mut p);
            assert!(app.telemetry.is_fresh());
            assert!(app.lighting.stream.active());
            render(&mut app, &mut p, 4);
            assert_eq!(p.pixels, [[73; 3]; 10]);

            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, interruption, &mut p);
            assert_eq!(app.telemetry.is_fresh(), fresh);
            assert!(!app.lighting.stream.active());

            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&repeated), &mut p);
            assert!(app.telemetry.is_fresh());
            assert!(app.lighting.stream.active());
            render(&mut app, &mut p, 4);
            assert_eq!(p.pixels, [[146; 3]; 10]);
        }
    }

    #[test]
    fn stream_keeps_local_brightness_off_and_priority_scenes() {
        for (index, expected) in [(None, Some([126; 3])), (Some(4), None), (Some(5), None)] {
            let mut p = Mock::default();
            let mut app = App::new(&mut p);
            app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
            app.store.prefs.status_brightness = Percent::try_new(50).unwrap();
            app.store
                .prefs
                .apply_duty_alarm(lcm_core::prefs::DutyAlertThreshold::try_new(90).unwrap());
            let frame = packet(11, [255; 30]);
            let mut body = frame[2..frame.len() - 3].to_vec();
            if let Some(i) = index {
                body[i] = if i == 4 { 1 } else { 95 };
            }
            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&seal(&body)), &mut p);
            render(&mut app, &mut p, 8);
            if let Some(pixel) = expected {
                assert_eq!(p.pixels, [pixel; 10]);
            } else {
                assert_ne!(p.pixels, [[126; 3]; 10]);
            }
        }
        for off in [false, true] {
            let mut p = Mock::default();
            let mut app = App::new(&mut p);
            app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
            if off {
                app.store.prefs.apply_bar_effect(Effect::Off);
            } else {
                app.store.prefs.status_brightness = Percent::try_new(0).unwrap();
            }
            let kind = app.next_poll_request().kind();
            app.observe_frame(kind, Some(&packet(1, [255; 30])), &mut p);
            render(&mut app, &mut p, 20);
            assert_eq!(p.pixels, [[0; 3]; 10]);
        }
    }

    #[test]
    fn parked_stream_respects_startup_and_returns_to_the_local_idle_effect() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let mut body = Vec::from(&parked_frame()[2..14]);
        body.extend([100, 100, 100, b'R', b'G', b'B', 1, 0]);
        body.extend([72; 30]);
        for seq in 0..60 {
            let request = app.next_poll_request();
            if request.kind() == PollKind::Telemetry {
                body[19] = seq;
                app.observe_frame(request.kind(), Some(&seal(&body)), &mut p);
            } else {
                app.observe_frame(request.kind(), None, &mut p);
            }
            render(&mut app, &mut p, 76);
            if seq == 0 {
                assert_eq!(p.pixels, [[0; 3]; 10]);
            }
        }
        assert_eq!(p.pixels, [[72; 3]; 10]);
        let request = app.next_poll_request();
        app.observe_frame(request.kind(), Some(&parked_frame()[..17]), &mut p);
        render(&mut app, &mut p, 8);
        assert_eq!(p.pixels, expected_solid_red(255));
    }

    #[test]
    fn dozing_shows_fresh_pixels_then_falls_back_without_waking() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        app.store.prefs.apply_idle_timeout(true);
        app.store
            .prefs
            .apply_animation(AnimSlot::Doze, Effect::Solid);
        // Let the boot button debounce before advancing the parked timer.
        render(&mut app, &mut p, 10);
        for _ in 0..crate::power::IDLE_DOZING_AT {
            app.idle.update(false, ShutdownEvidence::Parked);
        }
        let mut body = Vec::from(&parked_frame()[2..14]);
        body.extend([100, 100, 100, b'R', b'G', b'B', 1, 42]);
        body.extend([0, 206, 243].repeat(BAR_PIXELS));
        let request = app.next_poll_request();
        app.observe_frame(request.kind(), Some(&seal(&body)), &mut p);
        render(&mut app, &mut p, 8);
        assert_eq!(app.idle.mode(), IdleMode::Dozing);
        assert_eq!(p.pixels, [[0, 206, 243]; BAR_PIXELS]);

        render(&mut app, &mut p, 120);
        assert_eq!(p.pixels, expected_solid_red(255));
        assert_eq!(app.idle.mode(), IdleMode::Dozing);
    }

    #[test]
    fn auxiliary_pixels_do_not_advance_or_replace_telemetry() {
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let request = app.next_poll_request();
        assert_eq!(&request.frame()[5..22], b"FWLCM_0_1_0+RGB1\0");
        app.observe_frame(request.kind(), Some(&packet(1, [255; 30])), &mut p);
        let before = app.telemetry.current();
        app.lighting.observe_battery(Percent::MAX);
        let frame = packet(2, [42; 30]);
        let mut body = frame[2..frame.len() - 3].to_vec();
        body[5] = 46;
        for _ in 0..70 {
            app.observe_frame(PollKind::Pixels, Some(&seal(&body)), &mut p);
        }
        render(&mut app, &mut p, 8);
        assert_eq!(p.pixels, [[42; 3]; 10]);
        assert_eq!(app.telemetry.current(), before);
        assert_eq!(app.lighting.battery_soc().percent(), Some(Percent::MAX));
        assert_eq!(app.tick, 1);
        for i in [2, 3, 12, 15, 18] {
            let mut bad = body.clone();
            bad[i] = 255;
            assert!(lcm_core::RgbRelay::decode(&bad).is_none());
        }
        for n in 0..body.len() {
            assert!(lcm_core::RgbRelay::decode(&body[..n]).is_none());
        }
        body.push(0);
        assert!(lcm_core::RgbRelay::decode(&body).is_none());
        let mut bad_crc = packet(3, [200; 30]);
        bad_crc[30] ^= 1;
        app.observe_frame(PollKind::Pixels, Some(&bad_crc), &mut p);
        render(&mut app, &mut p, 8);
        assert_ne!(p.pixels, [[42; 3]; 10]);
        assert_ne!(p.pixels, [[200; 3]; 10]);
    }
}
