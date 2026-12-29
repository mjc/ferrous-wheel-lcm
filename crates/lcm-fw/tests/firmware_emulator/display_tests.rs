use super::machine::*;
use super::*;
use lcm_core::{
    anim::Effect,
    prefs::{HeadlightPreset, PREFS_BYTES, Preferences},
};

#[test]
fn every_effect_drives_the_bar_and_fits_the_stack() {
    let (bootloader, app) = build_adv2_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &app).unwrap();
    let flash = build_flash_image(&bootloader, &image);
    // CRCs of eight complete GRB frames per effect, captured on ADV2 before
    // optimizing the renderer. Effect::Battery exercises the normal display.
    const FRAMES: [u16; Effect::COUNT as usize] = [
        0, 1405, 39063, 32478, 50285, 47388, 17221, 57760, 1405, 1068, 43078, 27275, 26517, 32478,
    ];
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
        println!("{effect:?} stack {} B", res.app_stack_bytes);
        assert_eq!(res.grb.len(), 8 * 30);
        assert_eq!(
            vesc_protocol::crc16(&res.grb),
            FRAMES[usize::from(id)],
            "{effect:?}"
        );
    }
}

#[test]
fn menu_walk_drives_the_bar_and_fits_the_stack() {
    let (bootloader, app) = build_adv2_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &app).unwrap();
    let flash = build_flash_image(&bootloader, &image);
    let prefs = Preferences {
        headlight_preset: HeadlightPreset::Medium,
        personal_color_hue: 73,
        animations: [Effect::Solid; 5],
        ..Preferences::defaults()
    };
    let mut cfg = EmuConfig {
        decivolts: 800,
        app_clicks: &[2, 4, 6, 8, 16, 23, 30, 37, 44, 51, 58, 65, 72],
        stop_after_refloat_polls: Some(80),
        ..EmuConfig::adv2_cold_boot()
    };
    cfg.eeprom[..PREFS_BYTES].copy_from_slice(&prefs.encode());
    let res = run_unicorn(&flash, cfg);
    assert_app_running_cleanly(&res);
    println!("menu stack {} B", res.app_stack_bytes);
    // Four clicks enter the menu, then nine singles advance through all ten
    // categories. Compare the first complete GRB frame for each category.
    let (frames, tail) = res.grb.as_chunks::<30>();
    assert!(tail.is_empty());
    assert_eq!(frames.len(), 90);
    assert_eq!(
        [15, 24, 32, 40, 48, 56, 64, 72, 80, 88]
            .map(|tick: usize| vesc_protocol::crc16(&frames[tick - 1])),
        [
            22843, 16623, 25362, 49803, 10832, 11162, 55301, 13643, 46455, 22185
        ]
    );
    assert_eq!(res.eeprom_writes, 0);
}

#[test]
fn uart_reply_and_imu_timeout_share_the_same_frame_period() {
    let (bootloader, app) = build_adv2_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &app).unwrap();
    let flash = build_flash_image(&bootloader, &image);
    // Seven immediate Refloat replies and one unanswered IMU request.
    let res = run_unicorn(&flash, EmuConfig::adv2_cold_boot());
    assert_app_running_cleanly(&res);
    assert_eq!(res.periods_ms, [76; 8]);
}
