use super::machine::*;
use super::*;

#[test]
fn unicorn_stage0_one_shot_migration_from_legacy_slot_a() {
    let (stage0, stage1, migrator, _) = build_stage0_bins();
    let stage0_padded = pad_stage0(&stage0);
    let slot_a_off = (LEGACY_SLOT_A_BASE - ROM) as usize;
    assert!(
        slot_a_off + migrator.len() <= FLASH_SIZE,
        "migrator binary exceeds legacy Slot A"
    );

    // Seed legacy flash: distinct 0x55 sentinel in 0x0800_0000..0x0800_0800 and migrator at 0x0800_2000.
    let mut legacy_flash = [0xffu8; FLASH_SIZE];
    legacy_flash[..STAGE0_SIZE].fill(0x55);
    legacy_flash[slot_a_off..slot_a_off + migrator.len()].copy_from_slice(&migrator);

    // Step 1: Execute lcm-stage0-migrate from 0x0800_2000 with writable FLASH_WRPR = 0xFFFF_FFFF.
    let mig_res = run_unicorn(&legacy_flash, EmuConfig::migrator());
    assert_eq!(mig_res.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(mig_res.erase_count, STAGE0_SIZE / PAGE_SIZE);
    assert_eq!(
        mig_res.halfword_writes,
        (STAGE0_SIZE / PAGE_SIZE) * HALFWORDS_PER_PAGE
    );
    assert!(
        mig_res.migrator_iwdg_pets >= STAGE0_SIZE / PAGE_SIZE,
        "migrator must pet IWDG across Stage 0 pages"
    );
    assert_eq!(
        &mig_res.flash[..STAGE0_SIZE],
        &stage0_padded,
        "migrator must install byte-identical 0xff-padded lcm-stage0.bin into 0x0800_0000..0x0800_0800"
    );
    assert_eq!(
        &mig_res.flash[slot_a_off..slot_a_off + migrator.len()],
        migrator.as_slice(),
        "migrator must not corrupt its own image while executing"
    );

    // Step 2: Cold-boot newly installed Stage 0 from 0x0800_0000 -> auto-enters recovery and installs v1.
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let mut cfg_post_mig = EmuConfig::stage0_cold_boot();
    cfg_post_mig.reset_csr = 0;
    cfg_post_mig.hold_ms = 1;
    cfg_post_mig.allow_flash_writes = true;
    cfg_post_mig.sender_image = Some(app_v1);
    let boot_res = run_unicorn(&mig_res.flash, cfg_post_mig);
    assert_stage1_running_cleanly(&boot_res);
    assert_eq!(boot_res.confirms, vec![1, 1, 1]);
    assert_eq!(
        verify_app(boot_res.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(1).unwrap())
    );
    assert_eq!(&boot_res.flash[..STAGE0_SIZE], &stage0_padded);

    println!(
        "[unicorn_stage0_migration] migrator={} B (.ramcode={} B, stack={} B / {SRAM_BYTES} B) -> installed Stage0={} B -> auto-recovered & booted Stage1 v1 (recovery_stack={} B, stage1_stack={} B)",
        migrator.len(),
        mig_res.ramcode_bytes,
        mig_res.migrator_stack_bytes,
        stage0.len(),
        boot_res.stage0_stack_bytes,
        boot_res.stage1_stack_bytes,
    );
}

#[test]
fn unicorn_stage0_migrator_wrpr_protected_lets_iwdg_fire_without_erasing() {
    let (_stage0, _stage1, migrator, _) = build_stage0_bins();
    let slot_a_off = (LEGACY_SLOT_A_BASE - ROM) as usize;
    let mut legacy_flash = [0xffu8; FLASH_SIZE];
    legacy_flash[..STAGE0_SIZE].fill(0x55);
    legacy_flash[slot_a_off..slot_a_off + migrator.len()].copy_from_slice(&migrator);

    let mut cfg = EmuConfig::migrator();
    cfg.wrpr = STAGE0_WRPR_PROTECTED;
    cfg.allow_flash_writes = false;
    cfg.iwdg_already_armed = true;
    cfg.stop_on_iwdg_expire = true;
    cfg.max_insns = 2_000_000;
    let res = run_unicorn(&legacy_flash, cfg);
    assert!(
        res.wrpr_reads >= 1,
        "migrator must actually reach and read FLASH_WRPR after CRC check"
    );
    assert_eq!(
        res.stop_reason,
        Some(StopReason::IwdgExpired),
        "pre-erase WRPR abort must let inherited IWDG expire for legacy slot fallback"
    );
    assert_eq!(res.erase_count, 0, "protected WRPR must not erase flash");
    assert_eq!(res.halfword_writes, 0);
    assert_eq!(
        res.migrator_iwdg_pets, 0,
        "pre-erase abort must not pet IWDG so legacy loader can fall back"
    );
    assert_eq!(&res.flash[..STAGE0_SIZE], &[0x55u8; STAGE0_SIZE]);
}

#[test]
fn unicorn_stage0_one_shot_migration_from_legacy_slot_b() {
    let (stage0, stage1, _, migrator) = build_stage0_bins();
    let stage0_padded = pad_stage0(&stage0);
    let slot_b_off = (LEGACY_SLOT_B_BASE - ROM) as usize;
    assert!(migrator.len() <= 3968, "Slot B migrator binary size");
    assert!(slot_b_off + migrator.len() <= FLASH_SIZE);

    let mut legacy_flash = [0xffu8; FLASH_SIZE];
    legacy_flash[..STAGE0_SIZE].fill(0x55);
    legacy_flash[slot_b_off..slot_b_off + migrator.len()].copy_from_slice(&migrator);

    let mig_res = run_unicorn(&legacy_flash, EmuConfig::migrator_b());
    assert_eq!(mig_res.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(mig_res.erase_count, STAGE0_SIZE / PAGE_SIZE);
    assert_eq!(
        mig_res.halfword_writes,
        (STAGE0_SIZE / PAGE_SIZE) * HALFWORDS_PER_PAGE
    );
    assert!(mig_res.migrator_iwdg_pets >= STAGE0_SIZE / PAGE_SIZE);
    assert_eq!(&mig_res.flash[..STAGE0_SIZE], &stage0_padded);
    assert_eq!(
        &mig_res.flash[slot_b_off..slot_b_off + migrator.len()],
        migrator.as_slice(),
        "Slot B migrator must not corrupt itself"
    );

    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let mut cfg_post_mig = EmuConfig::stage0_cold_boot();
    cfg_post_mig.allow_flash_writes = true;
    cfg_post_mig.sender_image = Some(app_v1);
    let boot_res = run_unicorn(&mig_res.flash, cfg_post_mig);
    assert_stage1_running_cleanly(&boot_res);
    assert_eq!(boot_res.confirms, vec![1, 1, 1]);
    assert_eq!(
        verify_app(boot_res.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(1).unwrap())
    );
    assert_eq!(&boot_res.flash[..STAGE0_SIZE], &stage0_padded);
    println!(
        "[unicorn_stage0_migration_b] migrator={} B (.ramcode={} B, stack={} B / {SRAM_BYTES} B) -> installed Stage0={} B -> auto-recovered & booted Stage1 v1 (recovery_stack={} B, stage1_stack={} B)",
        migrator.len(),
        mig_res.ramcode_bytes,
        mig_res.migrator_stack_bytes,
        stage0.len(),
        boot_res.stage0_stack_bytes,
        boot_res.stage1_stack_bytes,
    );
}

#[test]
fn unicorn_stage0_adv2_bench_ota_slot_b_cutover_and_re_ota_without_refloat() {
    let (stage0, stage1, migrator_b) = build_adv2_bench_stage0_bins();
    let stage0_padded = pad_stage0(&stage0);
    let slot_b_off = (LEGACY_SLOT_B_BASE - ROM) as usize;
    assert!(migrator_b.len() <= 3968);

    // Step 1: Legacy unprotected loader boots Slot B migrator (embedding bench-ota Stage 0).
    let mut legacy_flash = [0xffu8; FLASH_SIZE];
    legacy_flash[..STAGE0_SIZE].fill(0x55);
    legacy_flash[slot_b_off..slot_b_off + migrator_b.len()].copy_from_slice(&migrator_b);
    let mig_res = run_unicorn(&legacy_flash, EmuConfig::migrator_b());
    assert_eq!(mig_res.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(&mig_res.flash[..STAGE0_SIZE], &stage0_padded);

    // Step 2: SYSRESETREQ enters bench-ota Stage 0 with no app -> auto-downloads adv2,bench-ota v1.
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let app_v2 =
        package_stage0_app(ImageVersion::try_new(2).unwrap(), &stage1).expect("package v2");
    let mut cfg_v1 = EmuConfig::stage0_cold_boot();
    cfg_v1.reset_csr = rcc::CSR_SFTRSTF;
    cfg_v1.hold_ms = 0;
    cfg_v1.allow_flash_writes = true;
    cfg_v1.sender_image = Some(app_v1);
    let res_v1 = run_unicorn(&mig_res.flash, cfg_v1);
    assert_stage1_running_cleanly(&res_v1);
    assert_eq!(res_v1.confirms, vec![1, 1, 1]);
    assert_eq!(
        verify_app(res_v1.flash[STAGE0_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(1).unwrap())
    );

    // Step 3: Bridge-only ESC (no Refloat telemetry ever received!) sends ENTER_OTA_FRAME on poll 1.
    let mut cfg_enter = EmuConfig::stage0_cold_boot();
    cfg_enter.hold_ms = 0;
    cfg_enter.stop_after_refloat_polls = None;
    cfg_enter.inject_enter_ota_at_poll = Some(1);
    let res_enter = run_unicorn(&res_v1.flash, cfg_enter);
    assert_eq!(res_enter.stop_reason, Some(StopReason::SysResetReq));
    assert!(res_enter.stage1_entered);
    assert_eq!(res_enter.refloat_polls, 1);

    // Step 4: SYSRESETREQ into bench-ota Stage 0 -> upgrades v1 -> v2 cleanly.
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

    println!(
        "[unicorn_adv2_bench_cutover] Slot B migrator={} B -> bench Stage0={} B -> adv2,bench-ota v1 ({} B) -> ENTER_OTA (no Refloat) -> v2 (stage0_stack={} B, stage1_stack={} B)",
        migrator_b.len(),
        stage0.len(),
        stage1.len(),
        res_v2.stage0_stack_bytes,
        res_v2.stage1_stack_bytes,
    );
}
