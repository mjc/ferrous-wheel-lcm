use super::machine::*;
use super::*;

#[test]
fn unicorn_stage0_cold_boot_boots_stage1_app_and_measures_stack() {
    let (stage0, stage1) = build_stage0_bins();
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let flash = build_flash_image(&stage0, &app_v1);

    let res = run_unicorn(&flash, EmuConfig::stage0_cold_boot());
    assert_stage1_running_cleanly(&res);
    assert_eq!(res.erase_count, 0, "cold boot must not erase flash");
    assert_eq!(res.halfword_writes, 0, "cold boot must not program flash");
    assert_eq!(res.recovery_requests, 0);
    assert!(res.wrpr_reads > 0);
    assert_eq!(res.eeprom_erases, 0);
    assert_eq!(res.eeprom_writes, 0);
    assert_eq!(res.eeprom, [0xffu8; EEPROM_BYTES]);

    println!(
        "[unicorn_stage0_cold_boot] binaries: stage0={} B, stage1={} B | Stage0: .ramcode={} B, stack={} B / {SRAM_BYTES} B (free={} B) | Stage1: stack={} B / {SRAM_BYTES} B (free={} B) | polls={}, iwdg_pets={}, adc_reads={}, ws2812_writes={}",
        stage0.len(),
        stage1.len(),
        res.ramcode_bytes,
        res.stage0_stack_bytes,
        SRAM_BYTES - res.ramcode_bytes - res.stage0_stack_bytes,
        res.stage1_stack_bytes,
        SRAM_BYTES - res.stage1_stack_bytes,
        res.refloat_polls,
        res.stage1_iwdg_pets,
        res.adc_reads,
        res.ws2812_writes,
    );
}

#[test]
fn unicorn_stage0_watchdog_crash_recovers_and_allows_downgrade() {
    let (stage0, stage1) = build_stage0_bins();
    let app_v5 =
        package_stage0_app(ImageVersion::try_new(5).unwrap(), &stage1).expect("package v5");
    let app_v2 =
        package_stage0_app(ImageVersion::try_new(2).unwrap(), &stage1).expect("package v2");
    let flash_v5 = build_flash_image(&stage0, &app_v5);

    // Run 1: IWDGRSTF with valid v5 and NO bridge -> brief recovery poll, then boot v5 (NEVER drop PA2!).
    let mut cfg_no_bridge = EmuConfig::stage0_cold_boot();
    cfg_no_bridge.reset_csr = rcc::CSR_IWDGRSTF;
    cfg_no_bridge.hold_ms = 0;
    cfg_no_bridge.allow_flash_writes = true;
    let res1 = run_unicorn(&flash_v5, cfg_no_bridge);
    assert_stage1_running_cleanly(&res1);
    assert_eq!(res1.ignored_recovery_polls, 20);
    assert_eq!(res1.erase_count, 0);
    assert_eq!(res1.halfword_writes, 0);
    assert_eq!(
        verify_app(res1.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(5).unwrap())
    );

    // Run 1b: IWDGRSTF with NO valid app and NO bridge -> full recovery window, then safe power_off().
    let mut flash_blank = [0xffu8; FLASH_SIZE];
    flash_blank[..stage0.len()].copy_from_slice(&stage0);
    let mut cfg_blank = EmuConfig::stage0_cold_boot();
    cfg_blank.reset_csr = rcc::CSR_IWDGRSTF;
    cfg_blank.hold_ms = 0;
    cfg_blank.allow_flash_writes = true;
    let res1b = run_unicorn(&flash_blank, cfg_blank);
    assert_eq!(res1b.stop_reason, Some(StopReason::PowerOff));
    assert!(!res1b.stage1_entered);
    assert!(!res1b.iwdg_enabled);
    assert!(res1b.power_off_seen);
    assert!(res1b.power_off_iwdg_pets >= 3);
    assert_eq!(res1b.ignored_recovery_polls, 600);

    // Run 2: IWDGRSTF with Stage0Sender serving v2 (downgrade v5 -> v2).
    let mut cfg_downgrade = EmuConfig::stage0_cold_boot();
    cfg_downgrade.reset_csr = rcc::CSR_IWDGRSTF;
    cfg_downgrade.hold_ms = 0;
    cfg_downgrade.allow_flash_writes = true;
    cfg_downgrade.sender_image = Some(app_v2);
    let res2 = run_unicorn(&flash_v5, cfg_downgrade);
    assert_stage1_running_cleanly(&res2);
    assert_eq!(res2.erase_count, usize::from(BODY_PAGES) + 2);
    assert_eq!(
        res2.halfword_writes,
        (usize::from(BODY_PAGES) + 2) * HALFWORDS_PER_PAGE
    );
    assert_eq!(res2.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(res2.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(&res2.flash[..stage0.len()], stage0.as_slice());

    println!(
        "[unicorn_stage0_watchdog_downgrade] v5->v2 recovery: .ramcode={} B, recovery_stack={} B / {SRAM_BYTES} B (free={} B), stage1_stack={} B / {SRAM_BYTES} B | erases={}, halfwords={}, confirms={:?}",
        res2.ramcode_bytes,
        res2.stage0_stack_bytes,
        SRAM_BYTES - res2.ramcode_bytes - res2.stage0_stack_bytes,
        res2.stage1_stack_bytes,
        res2.erase_count,
        res2.halfword_writes,
        res2.confirms,
    );
}

#[test]
fn unicorn_stage0_4s_hold_and_enter_ota_soft_reset_upgrade() {
    let (stage0, stage1) = build_stage0_bins();
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let app_v2 =
        package_stage0_app(ImageVersion::try_new(2).unwrap(), &stage1).expect("package v2");
    let app_v3 =
        package_stage0_app(ImageVersion::try_new(3).unwrap(), &stage1).expect("package v3");
    let flash_v1 = build_flash_image(&stage0, &app_v1);

    // Run 1: Cold boot with 4,000 ms button hold -> upgrades v1 -> v2, commits & boots v2.
    let mut cfg_hold = EmuConfig::stage0_cold_boot();
    cfg_hold.hold_ms = 4_000;
    cfg_hold.allow_flash_writes = true;
    cfg_hold.sender_image = Some(app_v2);
    let res1 = run_unicorn(&flash_v1, cfg_hold);
    assert_stage1_running_cleanly(&res1);
    assert_eq!(res1.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(res1.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );

    // Run 2a: Boot Stage 1 (v2), receive parked Refloat telemetry on poll 1, then ENTER_OTA_FRAME on poll 2.
    let mut cfg_enter_ota = EmuConfig::stage0_cold_boot();
    cfg_enter_ota.stop_after_refloat_polls = None;
    cfg_enter_ota.inject_enter_ota_at_poll = Some(2);
    let res2a = run_unicorn(&res1.flash, cfg_enter_ota);
    assert_eq!(res2a.stop_reason, Some(StopReason::SysResetReq));
    assert!(res2a.stage1_entered);
    assert_eq!(res2a.refloat_polls, 2);
    assert_eq!(res2a.erase_count, 0);
    assert_eq!(res2a.halfword_writes, 0);

    // Run 2b: Reboot Stage 0 with RCC_CSR.SFTRSTF set -> brief poll downloads v3, commits & boots v3.
    let mut cfg_soft_reset = EmuConfig::stage0_cold_boot();
    cfg_soft_reset.reset_csr = rcc::CSR_SFTRSTF;
    cfg_soft_reset.hold_ms = 0;
    cfg_soft_reset.allow_flash_writes = true;
    cfg_soft_reset.sender_image = Some(app_v3);
    let res2b = run_unicorn(&res2a.flash, cfg_soft_reset);
    assert_stage1_running_cleanly(&res2b);
    assert_eq!(res2b.confirms, vec![3, 3, 3]);
    assert_eq!(
        verify_app(res2b.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(3).unwrap())
    );

    println!(
        "[unicorn_stage0_4s_hold_and_enter_ota] hold v1->v2 stack={} B, soft-reset v2->v3 stack={} B, stage1_stack={} B | confirms={:?}",
        res1.stage0_stack_bytes, res2b.stage0_stack_bytes, res2b.stage1_stack_bytes, res2b.confirms
    );
}

#[test]
fn unicorn_stage0_interrupted_update_every_erase_program_and_manifest_boundary() {
    let (stage0, stage1) = build_stage0_bins();
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let app_v2 =
        package_stage0_app(ImageVersion::try_new(2).unwrap(), &stage1).expect("package v2");
    let flash_v1 = build_flash_image(&stage0, &app_v1);
    let commit_replace = usize::from(BODY_PAGES) + 1; // 112 (manifest commit after 111 body pages)

    // Collect every Unicorn power-cut boundary:
    // - Manifest invalidation page erase + mid-program halfword 16 (replace 0)
    // - ALL 111 body page erases (pages 0..111 => replace 1..=111)
    // - Representative body page mid-program halfwords (pages 0, 1, 2, 15, 55, 109, 110)
    // - Manifest commit page erase + halfword 10 (after manifest fields) + halfword 62 & 63 (before trailing CRC-16 at offset 126)
    let mut cuts = vec![
        FlashCut::Erase { replace: 0 },
        FlashCut::Program {
            replace: 0,
            halfwords: 16,
        },
    ];
    for page in 0..usize::from(BODY_PAGES) {
        cuts.push(FlashCut::Erase { replace: page + 1 });
    }
    let last_body = usize::from(BODY_PAGES) - 1;
    for page in [0usize, 1, 2, 15, 55, last_body - 1, last_body] {
        cuts.push(FlashCut::Program {
            replace: page + 1,
            halfwords: 16,
        });
    }
    cuts.extend([
        FlashCut::Erase {
            replace: commit_replace,
        },
        FlashCut::Program {
            replace: commit_replace,
            halfwords: 10,
        },
        FlashCut::Program {
            replace: commit_replace,
            halfwords: 62,
        },
        FlashCut::Program {
            replace: commit_replace,
            halfwords: HALFWORDS_PER_PAGE - 1,
        },
    ]);

    let key_recovery_cuts = [
        FlashCut::Erase { replace: 0 },
        FlashCut::Program {
            replace: 1,
            halfwords: 16,
        },
        FlashCut::Program {
            replace: 56,
            halfwords: 16,
        },
        FlashCut::Program {
            replace: usize::from(BODY_PAGES),
            halfwords: 16,
        },
        FlashCut::Program {
            replace: commit_replace,
            halfwords: HALFWORDS_PER_PAGE - 1,
        },
    ];
    let mut saved_torn_images: Vec<(FlashCut, [u8; FLASH_SIZE])> = Vec::new();
    let manifest_off = STAGE0_SIZE + APP_BODY_SIZE;

    for &cut in &cuts {
        let mut cfg = EmuConfig::stage0_cold_boot();
        cfg.reset_csr = rcc::CSR_SFTRSTF;
        cfg.hold_ms = 0;
        cfg.allow_flash_writes = true;
        cfg.sender_image = Some(app_v2);
        cfg.cut = Some(cut);
        cfg.stop_after_refloat_polls = None;
        let res = run_unicorn(&flash_v1, cfg);
        assert!(res.cut_hit, "Unicorn power cut was not reached: {cut:?}");
        assert_eq!(res.stop_reason, Some(StopReason::PowerCut));
        assert!(!res.stage1_entered);
        assert_eq!(&res.flash[..stage0.len()], stage0.as_slice());

        let slot: &[u8; APP_SLOT_SIZE] = res.flash[STAGE0_SIZE..].try_into().unwrap();
        assert_eq!(
            verify_app(slot),
            None,
            "torn flash erroneously verified after Unicorn cut {cut:?}"
        );

        // Verify exact byte-level manifest commit boundary state before CRC-16 halfword.
        if cut
            == (FlashCut::Program {
                replace: commit_replace,
                halfwords: 10,
            })
        {
            assert_eq!(
                &res.flash[manifest_off..manifest_off + 20],
                &app_v2[APP_BODY_SIZE..APP_BODY_SIZE + 20],
                "manifest fields must be written at halfword 10 cut"
            );
            assert_eq!(
                &res.flash[manifest_off + PAGE_SIZE - 2..manifest_off + PAGE_SIZE],
                &[0xff, 0xff],
                "trailing CRC-16 must remain erased at halfword 10 cut"
            );
        } else if cut
            == (FlashCut::Program {
                replace: commit_replace,
                halfwords: HALFWORDS_PER_PAGE - 1,
            })
        {
            assert_eq!(
                &res.flash[manifest_off..manifest_off + PAGE_SIZE - 2],
                &app_v2[APP_BODY_SIZE..APP_BODY_SIZE + PAGE_SIZE - 2],
                "all 63 preceding halfwords must be written right before trailing CRC-16"
            );
            assert_eq!(
                &res.flash[manifest_off + PAGE_SIZE - 2..manifest_off + PAGE_SIZE],
                &[0xff, 0xff],
                "trailing CRC-16 at offset 126 must remain erased before halfword 64"
            );
        }

        if key_recovery_cuts.contains(&cut) {
            saved_torn_images.push((cut, res.flash));
        }
    }

    assert_eq!(saved_torn_images.len(), key_recovery_cuts.len());

    // Cold-boot Stage 0 on each key torn flash with a normal 1 ms button press (NO 4 s hold!).
    for (cut, torn_flash) in &saved_torn_images {
        let mut cfg_recover = EmuConfig::stage0_cold_boot();
        cfg_recover.reset_csr = 0;
        cfg_recover.hold_ms = 1;
        cfg_recover.allow_flash_writes = true;
        cfg_recover.sender_image = Some(app_v2);
        let recovered = run_unicorn(torn_flash, cfg_recover);
        assert_stage1_running_cleanly(&recovered);
        assert_eq!(
            recovered.confirms,
            vec![2, 2, 2],
            "automatic torn-flash recovery failed for {cut:?}"
        );
        assert_eq!(
            verify_app(recovered.flash[STAGE0_SIZE..].try_into().unwrap()),
            Some(ImageVersion::try_new(2).unwrap()),
            "recovered image failed verification for {cut:?}"
        );
    }

    println!(
        "[unicorn_stage0_torn_cuts] verified {} Unicorn Cortex-M0 power cuts (all verify_app == None) + {} cold-boot 1ms auto-recoveries to v2",
        cuts.len(),
        saved_torn_images.len(),
    );
}

#[test]
fn unicorn_stage0_adv2_bench_ota_blank_flash_and_re_ota_without_refloat() {
    let (stage0, stage1) = build_adv2_bench_stage0_bins();
    let flash = build_flash_image(&stage0, &[0xff; APP_SLOT_SIZE]);
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let app_v2 =
        package_stage0_app(ImageVersion::try_new(2).unwrap(), &stage1).expect("package v2");
    let mut cfg_v1 = EmuConfig::stage0_cold_boot();
    cfg_v1.reset_csr = rcc::CSR_SFTRSTF;
    cfg_v1.hold_ms = 0;
    cfg_v1.allow_flash_writes = true;
    cfg_v1.sender_image = Some(app_v1);
    let res_v1 = run_unicorn(&flash, cfg_v1);
    assert_stage1_running_cleanly(&res_v1);
    assert_eq!(res_v1.confirms, vec![1, 1, 1]);
    assert_eq!(
        verify_app(res_v1.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(1).unwrap())
    );

    // Step 2: Bridge-only ESC (no Refloat telemetry ever received!) sends ENTER_OTA_FRAME on poll 1.
    let mut cfg_enter = EmuConfig::stage0_cold_boot();
    cfg_enter.hold_ms = 0;
    cfg_enter.stop_after_refloat_polls = None;
    cfg_enter.inject_enter_ota_at_poll = Some(1);
    let res_enter = run_unicorn(&res_v1.flash, cfg_enter);
    assert_eq!(res_enter.stop_reason, Some(StopReason::SysResetReq));
    assert!(res_enter.stage1_entered);
    assert_eq!(res_enter.refloat_polls, 1);

    // Step 3: SYSRESETREQ into bench-ota Stage 0 -> upgrades v1 -> v2 cleanly.
    let mut cfg_v2 = EmuConfig::stage0_cold_boot();
    cfg_v2.reset_csr = rcc::CSR_SFTRSTF;
    cfg_v2.hold_ms = 0;
    cfg_v2.allow_flash_writes = true;
    cfg_v2.sender_image = Some(app_v2);
    let res_v2 = run_unicorn(&res_enter.flash, cfg_v2);
    assert_stage1_running_cleanly(&res_v2);
    assert_eq!(res_v2.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(res_v2.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );
}
