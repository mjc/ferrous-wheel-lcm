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
    let path = compile_one(&root, &cache, "lcm-app", &["--features", "imu-probe"], None);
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
                drop_fourth: case == "lost",
                parked_polls: (case == "parked").then_some((7, 14)),
                missing_primary_poll: (case == "stale").then_some(7),
            }),
            decivolts: 800,
            app_reply_delay_ms: 3,
            stop_after_refloat_polls: Some(if matches!(case, "parked" | "stale") {
                20
            } else {
                36
            }),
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
        if case == "parked" {
            let parked_start = t.refloat[6];
            let riding_again = t.refloat[13];
            assert!(
                t.imu
                    .iter()
                    .all(|&at| at < parked_start || at >= riding_again),
                "IMU requests during parked polls 7..13: {:?}",
                t.imu
            );
            let resumed: Vec<_> = t
                .imu
                .iter()
                .copied()
                .filter(|&at| at >= riding_again)
                .collect();
            assert!(
                !resumed.is_empty(),
                "fast IMU polling did not resume after parking"
            );
            assert!(
                max_gap(&resumed) <= 32,
                "fast IMU polling did not resume: {resumed:?}"
            );
            continue;
        }
        if case == "stale" {
            let missing = t.refloat[6];
            let fresh_again = t.refloat[7];
            assert!(
                t.imu.iter().all(|&at| at < missing || at >= fresh_again),
                "IMU requests during missing primary telemetry: {:?}",
                t.imu
            );
            let resumed: Vec<_> = t
                .imu
                .iter()
                .copied()
                .filter(|&at| at >= fresh_again)
                .collect();
            assert!(
                !resumed.is_empty(),
                "fast IMU polling did not resume after stale telemetry"
            );
            assert!(
                max_gap(&resumed) <= 32,
                "fast IMU polling did not resume: {resumed:?}"
            );
            continue;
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
                assert_eq!(t.received.len(), 153);
                assert_eq!(t.imu.len(), t.received.len());
                assert!(max_gap(&t.received) <= 32);
                assert!(max_gap(&t.leds) <= 12);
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
}
