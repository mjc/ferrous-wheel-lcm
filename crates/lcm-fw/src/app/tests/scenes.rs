use super::*;

fn boot_test_prefs(boot: Effect, idle: Effect, ride: Effect) -> Preferences {
    let mut prefs = Preferences::defaults();
    prefs.status_brightness = Percent::MAX;
    prefs.personal_color_hue = 0;
    prefs.set_animation(AnimSlot::Boot, boot);
    prefs.set_animation(AnimSlot::Idle, idle);
    prefs.set_animation(AnimSlot::Ride, ride);
    prefs
}

fn expected_solid_red(intensity: u8) -> [[u8; 3]; BAR_PIXELS] {
    let mut pixels = [[0; 3]; BAR_PIXELS];
    let mut anim = Animator::new();
    anim.render_effect(Effect::Solid, 0, intensity, &mut pixels);
    pixels
}

fn fault_frame(fault: u8) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] = lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f;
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

    // Tick 1: first eligible parked frame plays Boot for four seconds.
    step_continue(&mut app, &mut p);
    assert_eq!(app.tick, 1);
    assert_eq!(p.pixels, boot_pixels);

    // At 52 polls (3,952 ms), step the production clock to the exact
    // boundary. The next pixel refresh must be the first fade frame.
    for _ in 2..=52 {
        step_continue(&mut app, &mut p);
    }
    for _ in 52 * crate::power::IDLE_TICK_MS..4_000 {
        assert_eq!(
            app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
            AppAction::Continue
        );
    }
    assert_eq!(p.pixels, boot_pixels);
    assert_eq!(
        app.tick_1ms(&mut p, Some(crate::uart::UartIdle::simulated())),
        AppAction::Continue
    );
    let mut first_fade = boot_pixels;
    lcm_core::anim::decay_pixels(&mut first_fade);
    assert_eq!(p.pixels, first_fade);

    for _ in 53..=95 {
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
            .set_flag(Preferences::FLAG_STATUS_LEDS, status_leds_enabled);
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
            assert!(happ.telemetry.fresh_input().fault());
            assert_eq!(&hp.pixels[..3], &[[255, 0, 0]; 3]);
            assert_eq!(&hp.pixels[3..], &[[0; 3]; BAR_PIXELS - 3]);
        }

        happ.store
            .prefs
            .set_flag(Preferences::FLAG_STATUS_LEDS, true);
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
        use super::super::lighting::{LIGHT_COMM_FAULT, LIGHT_EXT_SHUTDOWN, LIGHT_MENU_MARKER, LIGHT_SAFE};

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

        let flags = LIGHT_SAFE
            | if ext_shutdown { LIGHT_EXT_SHUTDOWN } else { 0 }
            | if comm_fault { LIGHT_COMM_FAULT } else { 0 }
            | if menu_marker { LIGHT_MENU_MARKER } else { 0 };
        let dt_ms = 20u16;
        lighting.render_pixels(
            &crate::uart::UartIdle::simulated(),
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
                let level = 16 + lcm_core::anim::scale_u8(64, lcm_core::anim::tri_wave(phase));
                prop_assert_eq!(p.pixels, [[level, 0, level]; BAR_PIXELS]);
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
                        let count = usize::from(lcm_core::anim::ceil_div_by_10(
                            prefs.headlight_preset.percent().get(),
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
            let st_int = scale_percent(prefs.status_brightness.get()).max(128);
            anim.render_handtest_idle(pads, phase, st_int, &mut expected);
            prop_assert_eq!(p.pixels, expected);
        } else if comm_fault {
            let level = 16 + lcm_core::anim::scale_u8(64, lcm_core::anim::tri_wave(phase));
            prop_assert_eq!(p.pixels, [[level, 0, level]; BAR_PIXELS]);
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
        app.store.prefs.set_flag(Preferences::FLAG_STATUS_LEDS, status_leds_on);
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

        app.store.prefs.set_flag(Preferences::FLAG_STATUS_LEDS, true);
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

#[cfg(feature = "imu-probe")]
#[test]
fn local_ride_polls_require_a_fresh_sample_and_an_enabled_bar() {
    use crate::app::bar_poll::BarPoll;
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
    assert!(app.bar_poll().is_none());
    let kind = app.next_poll_request().kind();
    app.observe_frame(kind, Some(&riding_frame(35)[..17]), &mut p);
    assert!(matches!(app.bar_poll(), Some(BarPoll::Ride(_))));
    app.store.prefs.set_animation(AnimSlot::Ride, Effect::Off);
    assert!(app.bar_poll().is_none());
    app.store.prefs.set_animation(AnimSlot::Ride, Effect::Solid);
    app.store
        .prefs
        .set_flag(Preferences::FLAG_STATUS_LEDS, false);
    assert!(app.bar_poll().is_none());
    app.store
        .prefs
        .set_flag(Preferences::FLAG_STATUS_LEDS, true);
    assert!(matches!(app.bar_poll(), Some(BarPoll::Ride(_))));
    let kind = app.next_poll_request().kind();
    app.observe_frame(kind, None, &mut p);
    assert!(app.telemetry.current_ref().is_some());
    assert!(app.bar_poll().is_none());
    let kind = app.next_poll_request().kind();
    app.observe_frame(kind, Some(&parked_frame()[..17]), &mut p);
    assert!(app.bar_poll().is_none());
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
        let mut out = std::vec![0; body.len()+5];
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
    fn overlay_advances_the_local_effect_while_visible_stream_frames_pause_it() {
        let mut p = Mock::default();
        let mut lighting = Lighting::new();
        let sample = safe_telemetry();
        lighting.observe_sample(&sample, None);
        let display = sample.display_sample();
        let prefs = boot_test_prefs(Effect::Off, Effect::Rainbow, Effect::Rainbow);
        let mut input = LightingInput {
            telemetry: Some(&display),
            prefs: &prefs,
            mode: IdleMode::Active,
            active_slot: None,
            charge_state: ChargeState::None,
            flags: LIGHT_SAFE | LIGHT_ADVANCE_ANIM,
            phase: 0,
            dt_ms: 4_000,
        };
        let idle = crate::uart::UartIdle::simulated();
        lighting.render_pixels(&idle, &mut p, &input);
        input.dt_ms = 4;

        let frame = packet(1, [99; 30]);
        lighting.stream.observe(Some(&frame[2..frame.len() - 3]));
        lighting.render_pixels(&idle, &mut p, &input);
        assert_eq!(p.pixels, [[99; 3]; BAR_PIXELS]);

        input.flags |= LIGHT_COMM_FAULT;
        lighting.render_pixels(&idle, &mut p, &input);
        assert_eq!(p.pixels, [[16, 0, 16]; BAR_PIXELS]);

        // Reveal the local phase without advancing again.
        lighting.stream.clear();
        input.flags = LIGHT_SAFE;
        lighting.render_pixels(&idle, &mut p, &input);
        let mut expected = [[0; 3]; BAR_PIXELS];
        Animator::new().render_effect_paced(Effect::Rainbow, 0, 255, true, &mut expected);
        assert_eq!(p.pixels, expected);
    }

    #[test]
    fn stream_owns_polls_until_expiry_but_never_overrides_a_disabled_bar() {
        use crate::app::bar_poll::BarPoll;
        let mut p = Mock::default();
        let mut app = App::new(&mut p);
        app.store.prefs = boot_test_prefs(Effect::Off, Effect::Solid, Effect::Solid);
        let kind = app.next_poll_request().kind();
        app.observe_frame(kind, Some(&packet(7, [35; 30])), &mut p);
        assert!(matches!(app.bar_poll(), Some(BarPoll::Pixels(_))));
        app.store
            .prefs
            .set_flag(Preferences::FLAG_STATUS_LEDS, false);
        assert!(app.bar_poll().is_none());
        app.store
            .prefs
            .set_flag(Preferences::FLAG_STATUS_LEDS, true);
        render(&mut app, &mut p, 119);
        assert!(matches!(app.bar_poll(), Some(BarPoll::Pixels(_))));
        render(&mut app, &mut p, 1);
        #[cfg(feature = "imu-probe")]
        assert!(matches!(app.bar_poll(), Some(BarPoll::Ride(_))));
        #[cfg(not(feature = "imu-probe"))]
        assert!(app.bar_poll().is_none());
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
        app.store.prefs.set_animation(AnimSlot::Doze, Effect::Solid);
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
            assert!(lcm_core::decode_rgb_relay(&bad).is_none());
        }
        for n in 0..body.len() {
            assert!(lcm_core::decode_rgb_relay(&body[..n]).is_none());
        }
        body.push(0);
        assert!(lcm_core::decode_rgb_relay(&body).is_none());
        let mut bad_crc = packet(3, [200; 30]);
        bad_crc[30] ^= 1;
        app.observe_frame(PollKind::Pixels, Some(&bad_crc), &mut p);
        render(&mut app, &mut p, 8);
        assert_ne!(p.pixels, [[42; 3]; 10]);
        assert_ne!(p.pixels, [[200; 3]; 10]);
    }
}
