use super::machine::*;
use super::*;
use lcm_core::{
    anim::Effect,
    prefs::{HeadlightPreset, PREFS_BYTES, Preferences},
};
use std::collections::HashSet;

#[test]
fn every_effect_drives_the_bar_and_fits_the_stack() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    for id in 0..Effect::COUNT {
        let effect = Effect::from_wire_id(id).unwrap();
        let prefs = Preferences {
            animations: [effect; 5],
            personal_color_hue: 87,
            ..Preferences::defaults()
        };
        let mut cfg = EmuConfig {
            decivolts: 800,
            ..EmuConfig::adv2_cold_boot()
        };
        cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
        let res = run_unicorn(&flash, cfg);
        assert_app_running_cleanly(&res);
        let (frames, tail) = res.grb.as_chunks::<30>();
        assert!(tail.is_empty(), "{effect:?} emitted partial WS2812 frame");
        assert!(
            frames.len() >= 100,
            "{effect:?} expected ~250 Hz idle-gated frames over ~600 ms (got {})",
            frames.len()
        );
        if effect == Effect::Off {
            assert!(
                res.grb.iter().all(|&b| b == 0),
                "Effect::Off must keep the bar dark"
            );
        } else {
            assert!(
                res.grb.iter().any(|&b| b != 0),
                "{effect:?} must drive non-zero WS2812 pixels"
            );
        }
        println!(
            "{effect:?}: stack={} B (free={} B), frames={}, crc16={}",
            res.app_stack_bytes,
            SRAM_BYTES - res.app_stack_bytes,
            frames.len(),
            vesc_protocol::crc16(&res.grb)
        );
        if let Some(instructions) = res.app_instructions {
            println!(
                "[LCM_COUNT_INSNS] {effect:?}: app_instructions={instructions}, frames={}",
                frames.len()
            );
        }
    }
}

#[test]
fn menu_walk_drives_the_bar_and_fits_the_stack() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let mut prefs = Preferences {
        headlight_preset: HeadlightPreset::Medium,
        personal_color_hue: 73,
        animations: [Effect::Solid; 5],
        ..Preferences::defaults()
    };
    prefs.set_flag(Preferences::FLAG_ACTIVE_LOW_CHG_SENSE, true);
    let mut cfg = EmuConfig {
        decivolts: 800,
        // Three clicks open settings, then mix rapid clicks and pauses.
        app_clicks: &[2, 4, 6, 8, 24, 26, 44],
        stop_after_refloat_polls: Some(54),
        max_insns: 200_000_000,
        ..EmuConfig::adv2_cold_boot()
    };
    cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
    let res = run_unicorn(&flash, cfg);
    assert_app_running_cleanly(&res);
    let (frames, tail) = res.grb.as_chunks::<30>();
    assert!(tail.is_empty());
    let distinct: HashSet<u16> = frames.iter().map(|f| vesc_protocol::crc16(f)).collect();
    println!(
        "slot walk: stack={} B (free={} B), frames={}, distinct_frames={}",
        res.app_stack_bytes,
        SRAM_BYTES - res.app_stack_bytes,
        frames.len(),
        distinct.len(),
    );
    for index in 0..4 {
        let mut marker = [0; 30];
        marker[index * 3..index * 3 + 3].copy_from_slice(&[200, 0, 200]); // GRB
        assert!(frames.contains(&marker), "missing setting {}", index + 1);
    }
}

#[test]
fn default_firmware_advertises_rgb1_on_its_first_poll() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    // The stream peer checks the identity before responding with ordinary telemetry.
    let cfg = EmuConfig {
        ride: Some(RideProbe {
            imu_ms: Some(4),
            level_after_ms: None,
            drop_fourth: false,
            parked_polls: None,
            missing_primary_poll: None,
        }),
        stream: Some(|_| Some(refloat_reply(800, false))),
        ..EmuConfig::cold_boot()
    };
    let res = run_unicorn(&flash, cfg);
    assert_app_running_cleanly(&res);
    assert_eq!(res.refloat_polls, 8);
}

#[test]
fn refloat_disabled_lock_breathes_bar_and_alarms_on_footpad_touch() {
    fn locked_reply(pad: FootpadState) -> Vec<u8> {
        let flags = LcmFlags {
            state: RefloatState::Disabled,
            footpad: pad,
            handtest: false,
        };
        let brightness = LcmBrightness::parse([90, 15, 50]).expect("valid brightness");
        let sample = LcmSample::try_new(
            flags,
            0,
            0,
            0,
            0,
            Decivolts::try_new(800).expect("valid voltage"),
            LcmExtension::Lighting {
                brightness,
                relay: Relay::EMPTY,
            },
        )
        .expect("valid sample");
        let reply = LcmPollReply::Active(sample);
        let mut out = vec![0u8; reply.encoded_frame_len()];
        let written = encode_lcm_poll_reply_frame_into(&reply, &mut out).expect("encode reply");
        assert_eq!(written, out.len());
        out
    }

    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    // Mute normal tones and turn status LEDs off so the test proves Lock overrides both.
    let mut prefs = Preferences::defaults();
    prefs.apply_sound_enabled(false);
    prefs.set_flag(Preferences::FLAG_STATUS_LEDS, false);

    let mut clear_cfg = EmuConfig {
        decivolts: 800,
        ride: Some(RideProbe {
            imu_ms: None,
            level_after_ms: None,
            drop_fourth: false,
            parked_polls: None,
            missing_primary_poll: None,
        }),
        stream: Some(|_| Some(locked_reply(FootpadState::None))),
        ..EmuConfig::adv2_cold_boot()
    };
    clear_cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
    let clear_res = run_unicorn(&flash, clear_cfg);
    assert_eq!(clear_res.stop_reason, Some(StopReason::RefloatPollsReached));
    assert_eq!(clear_res.ws2812_during_uart, 0);
    assert_eq!(
        clear_res.app_buzzer_on_writes, 0,
        "locked board with clear pads must stay silent"
    );
    let (frames, tail) = clear_res.grb.as_chunks::<30>();
    assert!(tail.is_empty(), "emitted partial WS2812 frame");
    assert!(
        frames.len() >= 100,
        "expected continuous WS2812 frames while locked"
    );
    assert!(
        frames.iter().any(|f| f.iter().any(|&b| b != 0)),
        "locked board must render breathing bar even when status LEDs are off"
    );
    // Effect::Breathe at hue 0 / LOCK_BREATHE_INTENSITY (96) renders uniform red (GRB: [0, R, 0]).
    let distinct: HashSet<[u8; 30]> = frames
        .iter()
        .copied()
        .filter(|f| f.iter().any(|&b| b != 0))
        .collect();
    assert!(
        distinct.len() > 1,
        "locked breathing indicator must animate over time"
    );
    for frame in &distinct {
        let pixels = frame.as_chunks::<3>().0;
        let first = pixels[0];
        assert_eq!(first[0], 0);
        assert_eq!(first[2], 0);
        assert!(
            first[1] > 0 && first[1] <= 96,
            "lock breathe red intensity out of range (1..=96): {first:?}"
        );
        assert!(pixels.iter().all(|&p| p == first));
    }

    let mut touch_cfg = EmuConfig {
        decivolts: 800,
        ride: Some(RideProbe {
            imu_ms: None,
            level_after_ms: None,
            drop_fourth: false,
            parked_polls: None,
            missing_primary_poll: None,
        }),
        stream: Some(|_| Some(locked_reply(FootpadState::Left))),
        ..EmuConfig::adv2_cold_boot()
    };
    touch_cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
    let touch_res = run_unicorn(&flash, touch_cfg);
    assert_eq!(touch_res.stop_reason, Some(StopReason::RefloatPollsReached));
    assert_eq!(touch_res.ws2812_during_uart, 0);
    assert!(
        touch_res.app_buzzer_on_writes > 0,
        "footpad touch while locked must drive PA3 buzzer even when muted"
    );
}

#[test]
fn unrelated_uart_frames_do_not_displace_telemetry() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    // A CRC-valid COMM_PRINT followed by the start of a frame whose terminator is missing.
    const PREFIX: &[u8] = &[2, 2, 21, 120, 3, 25, 3, 2, 1, 4, 64, 132];
    let res = run_unicorn(
        &flash,
        EmuConfig {
            app_reply_prefix: PREFIX,
            app_reply_delay_ms: 4,
            ..EmuConfig::cold_boot()
        },
    );
    assert_app_running_cleanly(&res);
    assert_eq!(res.refloat_polls, 8);
    assert_eq!(res.other_vesc_frames, 1, "only the scheduled battery poll");
    assert!(res.poll_periods_ms.iter().all(|&dt| dt == 76));
}

#[test]
fn uart_reply_and_imu_timeout_share_the_same_frame_period() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    // Refloat replies, cmd 51 battery reply, and unanswered IMU request all share exact 76 ms period.
    let res = run_unicorn(&flash, EmuConfig::adv2_cold_boot());
    assert_app_running_cleanly(&res);
    assert!(
        res.poll_periods_ms.len() >= 8 && res.poll_periods_ms.iter().all(|&dt| dt == 76),
        "expected exact 76 ms poll periods across Refloat, cmd 51, and IMU timeout (got {:?})",
        res.poll_periods_ms
    );
    assert!(
        res.periods_ms.len() >= 500,
        "1 kHz watchdog loop should pet >= 500 times over 8 polls (got {})",
        res.periods_ms.len()
    );
    assert!(
        res.periods_ms.iter().all(|&dt| dt <= 1),
        "1 kHz IWDG pets must never stall across UART timeouts (max={:?})",
        res.periods_ms.iter().max()
    );
    let (frames, tail) = res.grb.as_chunks::<30>();
    assert!(tail.is_empty(), "emitted partial WS2812 frame");
    assert!(
        frames.len() >= 100,
        "expected ~250 Hz idle-gated WS2812 frames over 8 polls (got {})",
        frames.len()
    );
}

#[test]
#[ignore = "linked ARM IMU throughput experiment"]
fn ride_imu_50() {
    let bins = build_firmware();
    let root = target_root();
    let cache =
        target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref()).join("lcm-shim-emu-cache");
    let feature = if cfg!(feature = "mercury") {
        "mercury"
    } else {
        "imu-probe"
    };
    let path = compile_one(&root, &cache, "lcm-app", &["--features", feature], None);
    let app = fs::read(path).unwrap();
    println!("baseline={} probe={}", bins.app.len(), app.len());
    let max_gap = |xs: &[u32]| xs.windows(2).map(|w| w[1] - w[0]).max().unwrap_or_default();
    // 40 normal intervals include two regular IMU slots and three battery slots.
    let expected: Vec<_> = (0..=40)
        .filter(|i| !matches!(i, 15 | 31))
        .map(|i| i * 76)
        .collect();
    for (case, delay) in [
        ("baseline", Some(3)),
        ("fast", Some(3)),
        ("fast", Some(6)),
        ("fast", Some(8)),
        ("slow", Some(12)),
        ("slow", Some(25)),
        ("silent", None),
        ("lost", Some(3)),
        ("off", Some(3)),
        ("parked", Some(3)),
        ("stale", Some(3)),
    ] {
        let binary = if case == "baseline" { &bins.app } else { &app };
        let image = package_app(ImageVersion::try_new(1).unwrap(), binary).unwrap();
        let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
        let mut cfg = EmuConfig {
            ride: Some(RideProbe {
                imu_ms: delay,
                level_after_ms: None,
                drop_fourth: case == "lost",
                parked_polls: (case == "parked").then_some((7, 14)),
                missing_primary_poll: (case == "stale").then_some(7),
            }),
            decivolts: 800,
            app_reply_delay_ms: 3,
            stop_after_refloat_polls: Some(36),
            max_insns: 200_000_000,
            ..EmuConfig::cold_boot()
        };
        if case == "off" {
            let mut prefs = Preferences::defaults();
            prefs.apply_bar_effect(Effect::Off);
            cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
        }
        let res = run_unicorn(&flash, cfg);
        if case == "off" {
            // The normal boot helper requires PA1 to illuminate.
            assert_eq!(res.stop_reason, Some(StopReason::RefloatPollsReached));
            assert_eq!(res.app_led_on_writes, 0);
            assert_eq!(res.ws2812_during_uart, 0);
            assert!(!res.grb.is_empty());
        } else {
            assert_app_running_cleanly(&res);
        }
        let t = &res.trace;
        let times: Vec<_> = t.primary.iter().map(|ms| ms - t.primary[0]).collect();
        let elapsed = times.last().copied().unwrap();
        let hz = f64::from(u32::try_from(t.received.len()).unwrap()) * 1000.0 / f64::from(elapsed);
        println!(
            "{case} delay={delay:?} stack={} elapsed={elapsed} requests={} replies={} rate={hz:.2} max_gap={} frames={} max_led_gap={} watchdog={} overlap={}",
            res.app_stack_bytes,
            t.imu.len(),
            t.received.len(),
            max_gap(&t.received),
            t.leds.len(),
            max_gap(&t.leds),
            res.periods_ms.iter().max().unwrap(),
            res.ws2812_during_uart
        );
        assert!(res.periods_ms.iter().all(|&dt| dt <= 1));
        assert_eq!(res.grb.len(), t.leds.len() * 30);
        #[cfg(feature = "mercury")]
        if matches!(case, "lost" | "silent" | "slow") {
            // A later ordinary IMU poll must not revive a disarmed stream.
            let frames = res.grb.as_chunks::<30>().0;
            for (&ms, frame) in t.leds.iter().zip(frames) {
                if ms > t.primary[0] + 200 {
                    assert!(
                        frame.as_chunks::<3>().0.iter().all(|p| *p == [0, 0, 6]),
                        "{case} {ms} ms: {frame:?}"
                    );
                }
            }
        }
        assert_eq!(times.len(), expected.len());
        if case == "lost" {
            // The first timeout can extend one interval. No subsequent probe
            // may run and shift another primary exchange.
            println!("interval spanning timeout: {} ms", times[1]);
            assert!(times[1] <= 91);
            assert!(
                times
                    .windows(2)
                    .skip(1)
                    .zip(expected.windows(2).skip(1))
                    .all(|(a, b)| a[1] - a[0] == b[1] - b[0])
            );
            assert_eq!(t.imu.len(), 6);
            assert_eq!(t.received.len(), 5);
            continue;
        }
        assert_eq!(times, expected);
        match case {
            "fast" => {
                // The 8 ms case crosses a sampling deadline while a reply is
                // outstanding. Keep that pending request, even across clock wraps.
                #[cfg(feature = "mercury")]
                for (&ms, frame) in t.leds.iter().zip(res.grb.as_chunks::<30>().0) {
                    // The controller alternates ±0.2 rad every 400 ms. Check
                    // the settled pool on the actual wire, after each reversal.
                    if ms % 400 >= 300 && ms > t.primary[0] + 300 {
                        let red = |i: usize| frame[i * 3 + 1];
                        assert!(red(0) == 0 && red(9) == 0, "{ms} ms: {frame:?}");
                        let (low, high) = if ms % 800 < 400 { (7, 2) } else { (2, 7) };
                        assert!(red(low) > 0 && red(high) == 0, "{ms} ms: {frame:?}");
                    }
                }
                assert_eq!(t.received.len(), 153);
                assert_eq!(t.imu.len(), t.received.len());
                assert!(max_gap(&t.received) <= 32);
                assert!(max_gap(&t.leds) <= 12);
            }
            "parked" | "stale" => {
                // The battery slot between Refloat polls 7 and 8 must not
                // restore eligibility. Neither interval includes a regular IMU poll.
                let pause = t.refloat[6];
                let resume = t.refloat[if case == "parked" { 13 } else { 7 }];
                let (before, rest) = t.imu.split_at(t.imu.partition_point(|&at| at < pause));
                assert!(before.len() > 1 && max_gap(before) <= 32);
                assert!(rest.len() > 1 && max_gap(rest) <= 32);
                assert!(
                    (resume..=resume + 32).contains(&rest[0]),
                    "{case}: {rest:?}"
                );
            }
            "off" => {
                assert!(res.grb.iter().all(|&b| b == 0));
                assert_eq!(t.imu.len(), 2);
            }
            "baseline" => assert_eq!(t.imu.len(), 2),
            _ => {
                assert_eq!(t.imu.len(), 3);
                assert!(max_gap(&t.leds) <= 36);
            }
        }
    }
    #[cfg(feature = "mercury")]
    check_mercury_reminder(bins, &app);
}

#[cfg(feature = "mercury")]
fn check_mercury_reminder(bins: &FirmwareBinaries, app: &[u8]) {
    // Carve past the two-minute mark, then level out without slowing down.
    let image = package_app(ImageVersion::try_new(1).unwrap(), app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let res = run_unicorn(
        &flash,
        EmuConfig {
            ride: Some(RideProbe {
                imu_ms: Some(3),
                level_after_ms: Some(121_000),
                drop_fourth: false,
                parked_polls: None,
                missing_primary_poll: None,
            }),
            decivolts: 800,
            app_reply_delay_ms: 3,
            stop_after_refloat_polls: Some(1480),
            max_insns: 8_000_000_000,
            ..EmuConfig::cold_boot()
        },
    );
    assert_app_running_cleanly(&res);
    let frames = res
        .trace
        .leds
        .iter()
        .copied()
        .zip(res.grb.as_chunks::<30>().0);
    let mut gauge = Vec::new();
    for (ms, frame) in frames {
        // The simulated pack reports 80%, eight white LEDs with two dark.
        if frame[..24].iter().all(|&x| x != 0) && frame[24..] == [0; 6] {
            gauge.push(ms);
        }
        if ms > 126_100 {
            assert!(frame[13] > 0 && frame[16] > 0 && frame[1] == 0);
        }
    }
    let start = *gauge.first().expect("no battery reminder");
    let end = *gauge.last().unwrap();
    println!(
        "Mercury battery reminder {start}..{end} ms, stack {} B",
        res.app_stack_bytes
    );
    assert!((122_980..=123_060).contains(&start));
    assert!((2_980..=3_010).contains(&(end - start)));
    assert!(gauge.windows(2).all(|w| w[1] - w[0] <= 12));
    assert!(res.trace.leds.last().unwrap() > &126_100);
}

#[cfg(feature = "pixel-stream")]
#[test]
#[ignore = "linked ARM Refloat RGB throughput experiment"]
fn pixel_stream_30() {
    let bins = build_firmware();
    let root = target_root();
    let cache =
        target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref()).join("lcm-stream-emu-cache");
    let feature = if cfg!(feature = "mercury") {
        "mercury,pixel-stream"
    } else {
        "pixel-stream"
    };
    let app = fs::read(compile_one(
        &root,
        &cache,
        "lcm-app",
        &["--features", feature],
        None,
    ))
    .unwrap();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let prefs = Preferences {
        status_brightness: lcm_core::Percent::MAX,
        animations: [Effect::Solid; 5],
        ..Preferences::defaults()
    };
    // Lose the last additional read before a primary poll in one run.
    for (delay, drop_third) in [(6, false), (10, false), (15, false), (6, true)] {
        let mut cfg = EmuConfig {
            ride: Some(RideProbe {
                imu_ms: Some(4),
                level_after_ms: None,
                drop_fourth: false,
                parked_polls: None,
                missing_primary_poll: drop_third.then_some(3),
            }),
            app_reply_delay_ms: delay,
            stop_after_refloat_polls: Some(110),
            max_insns: 200_000_000,
            stream: Some(|ms| {
                let frame = refloat_reply(800, true);
                let mut body = frame[2..frame.len() - 3].to_vec();
                let seq = (ms * 30 / 1000).to_le_bytes()[0];
                body.extend([b'R', b'G', b'B', 1, seq]);
                for i in 0..10 {
                    body.extend([seq, 200 + i, 71 + i]);
                }
                Some(vesc_packet(&body))
            }),
            ..EmuConfig::cold_boot()
        };
        cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
        let res = run_unicorn(&flash, cfg);
        assert_app_running_cleanly(&res);
        let start = res.trace.refloat[0];
        let end = res.trace.refloat.last().unwrap() - start;
        let mut shown = Vec::new();
        for (&ms, grb) in res.trace.leds.iter().zip(res.grb.as_chunks::<30>().0) {
            if grb[0] != 200 {
                continue;
            }
            let seq = grb[1];
            for (i, pixel) in (0_u8..).zip(grb.as_chunks::<3>().0) {
                assert_eq!(*pixel, [200 + i, seq, 71 + i]);
            }
            if shown.last().is_none_or(|&(_, prev)| seq != prev) {
                shown.push((ms - start, seq));
            }
        }
        let max_gap = shown.windows(2).map(|p| p[1].0 - p[0].0).max().unwrap();
        let fps = shown.len() as f64 * 1000.0 / f64::from(end);
        println!(
            "stream bytes={} RGB={delay}ms loss={drop_third} stack={} frames={} elapsed={end} fps={fps:.2} max_gap={max_gap}ms IMU polls={}",
            app.len(),
            res.app_stack_bytes,
            shown.len(),
            res.trace.imu.len()
        );
        assert!(fps > 29.0);
        assert!(max_gap <= 76);
        assert_eq!(res.ws2812_during_uart, 0);
        assert!(res.periods_ms.iter().all(|&dt| dt <= 1));
        if drop_third {
            assert_eq!(res.trace.refloat[3] - start, 76);
            assert_eq!(shown[0].1, 0);
            assert_eq!(shown[1].1, 2);
        }
        // Refloat and cmd 51 timestamps exclude IMU exchanges. Every 16th
        // primary tick must still be a regular IMU poll.
        let primary: Vec<_> = res
            .trace
            .primary
            .iter()
            .map(|ms| ms - start)
            .filter(|ms| ms % 76 == 0)
            .collect();
        assert!(
            primary
                .into_iter()
                .eq((0..=end / 76).filter(|i| i % 16 != 15).map(|i| i * 76))
        );
        // A live stream needs only the two scheduled orientation samples.
        assert!(
            res.trace
                .imu
                .iter()
                .map(|ms| ms - start)
                .eq([15 * 76, 31 * 76]),
            "unexpected IMU polls: {:?}",
            res.trace.imu
        );
        for ms in &res.trace.refloat {
            assert!(matches!((ms - start) % 76, 0 | 22 | 44));
        }
    }
    #[cfg(feature = "mercury")]
    check_stream_handoff(&flash, &prefs);
}

#[cfg(all(feature = "pixel-stream", feature = "mercury"))]
fn check_stream_handoff(flash: &[u8; FLASH_SIZE], prefs: &Preferences) {
    // Local Mercury first, then a stream that stops, freezes on restart,
    // and resumes. All transitions happen on a single continuous ride.
    let mut cfg = EmuConfig {
        ride: Some(RideProbe {
            imu_ms: Some(4),
            level_after_ms: None,
            drop_fourth: false,
            parked_polls: None,
            missing_primary_poll: None,
        }),
        app_reply_delay_ms: 6,
        stop_after_refloat_polls: Some(54),
        max_insns: 200_000_000,
        stream: Some(|ms| {
            let frame = refloat_reply(800, true);
            let seq = match ms {
                380..760 | 1596.. => (ms * 30 / 1000).to_le_bytes()[0],
                1216..1596 => 99,
                _ => return Some(frame),
            };
            let mut body = frame[2..frame.len() - 3].to_vec();
            body.extend([b'R', b'G', b'B', 1, seq]);
            body.extend([123; 30]);
            Some(vesc_packet(&body))
        }),
        ..EmuConfig::cold_boot()
    };
    cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
    let res = run_unicorn(flash, cfg);
    assert_app_running_cleanly(&res);
    let t = &res.trace;
    let start = t.refloat[0];
    let samples: Vec<_> = t.imu.iter().map(|ms| ms - start).collect();
    let end = t.refloat.last().unwrap() - start;
    assert!(end > 1800);
    for (from, to) in [(380, 760), (1216, 1336), (1596, end)] {
        assert!(
            samples
                .iter()
                .all(|&ms| !(from..to).contains(&ms) || ms % 1216 == 1140),
            "IMU during RGB {from}..{to}: {samples:?}"
        );
    }
    for (from, to) in [(0, 380), (760, 1140), (1342, 1596)] {
        let local: Vec<_> = samples
            .iter()
            .copied()
            .filter(|ms| (from..to).contains(ms))
            .collect();
        assert!(
            local.len() >= 10 && local[0] - from <= 32 && to - local.last().unwrap() <= 32,
            "lost local IMU: {samples:?}"
        );
        assert!(
            // One 20 ms period, the 10 ms reservation before a primary
            // poll, and up to 7 ms to finish its simulated 6 ms reply.
            local.windows(2).all(|p| p[1] - p[0] <= 37),
            "local {from}..{to}: {local:?}"
        );
    }
    let frames = t.leds.iter().zip(res.grb.as_chunks::<30>().0);
    // Check actual output after each handoff, allowing time to render.
    for (window, remote) in [
        (80..380, false),
        (400..760, true),
        (840..1140, false),
        (1236..1336, true),
        (1422..1596, false),
        (1616..end, true),
    ] {
        let mut seen = false;
        for (&ms, pixels) in frames
            .clone()
            .filter(|&(&ms, _)| window.contains(&(ms - start)))
        {
            seen = true;
            if remote {
                assert_eq!(pixels, &[123; 30], "at {} ms", ms - start);
            } else {
                // At least one silver pixel from the live Mercury pool.
                assert!(
                    pixels.as_chunks::<3>().0.contains(&[255; 3]),
                    "at {} ms",
                    ms - start
                );
            }
        }
        assert!(seen, "no LED frames in {window:?}");
    }
    assert_eq!(res.ws2812_during_uart, 0);
    assert!(res.periods_ms.iter().all(|&dt| dt <= 1));
}
