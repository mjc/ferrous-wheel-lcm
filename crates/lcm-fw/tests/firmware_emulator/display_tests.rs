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
