use super::machine::*;
use super::*;

/// Stage-0 harness with read-only flash and the reset stack pointer. SRAM stays
/// unmapped, so even a temporary stack spill during verification faults.
fn stage0_cpu<D: 'static>(data: D, flash: &[u8; FLASH_SIZE]) -> Unicorn<'static, D> {
    let mut cpu =
        Unicorn::new_with_data(Arch::ARM, Mode::MCLASS | Mode::THUMB, data).expect("init unicorn");
    cpu.ctl_set_cpu_model(ArmCpuModel::CORTEX_M0 as i32)
        .unwrap();
    cpu.mem_map(ROM, FLASH_SIZE as u64, Prot::READ | Prot::EXEC)
        .unwrap();
    cpu.mem_write(ROM, flash).unwrap();
    cpu.reg_write(RegisterARM::SP, u64::from(INITIAL_MSP))
        .unwrap();
    cpu
}

/// Run Stage-0 to its Stage-1 handoff, or return `None` after proving that it
/// is parked in the halt loop.
fn run_stage0<D>(cpu: &mut Unicorn<'_, D>) -> Option<u64> {
    cpu.add_block_hook(
        u64::from(BL_BASE),
        ROM + FLASH_SIZE as u64 - 1,
        |uc, _, _| {
            uc.emu_stop().unwrap();
        },
    )
    .unwrap();

    let mut reset = [0; 4];
    cpu.mem_read(ROM + 4, &mut reset).unwrap();
    cpu.emu_start(u64::from(u32::from_le_bytes(reset)), 0, 0, 250_000)
        .unwrap();
    assert_eq!(
        cpu.reg_read(RegisterARM::SP).unwrap(),
        u64::from(INITIAL_MSP)
    );
    let pc = cpu.reg_read(RegisterARM::PC).unwrap();
    if pc >= u64::from(BL_BASE) {
        return Some(pc);
    }

    // Running out of budget while hashing also leaves PC in the shim. Step on
    // and require the two-instruction `nop; b` halt cycle.
    let mut trace = [(0_u64, 0_u16); 4];
    for step in &mut trace {
        let pc = cpu.reg_read(RegisterARM::PC).unwrap();
        let mut insn = [0; 2];
        cpu.mem_read(pc, &mut insn).unwrap();
        *step = (pc, u16::from_le_bytes(insn));
        cpu.emu_start(pc | 1, 0, 0, 1).unwrap();
    }
    assert_eq!(trace[..2], trace[2..], "shim is not halted: {trace:x?}");
    let mut cycle = [trace[0], trace[1]];
    cycle.sort_unstable();
    let [(head, nop), (tail, branch)] = cycle;
    assert!(
        tail < ROM + SHIM_SIZE as u64,
        "halt outside shim: {tail:#x}"
    );
    assert_eq!(
        (tail - head, nop, branch),
        (2, 0xbf00, 0xe7fd),
        "shim is not in its `nop; b` halt loop: {trace:x?}"
    );
    None
}

fn stage1_entry(image: &[u8]) -> u64 {
    let header = lcm_protocol::update::BlHeader::parse(image.first_chunk().unwrap());
    u64::from(header.entry_pc & !1)
}

#[test]
fn shim_selects_the_first_valid_slot_without_touching_sram() {
    use lcm_protocol::update::{BL_HEADER_LEN, BlHeader, bootloader_fnv1a};

    // Cold reset only needs the reset flags and read-only flash.
    fn handoff(flash: &[u8; FLASH_SIZE]) -> Option<u64> {
        let mut cpu = stage0_cpu((), flash);
        cpu.mem_map(u64::from(RCC_BASE), 4096, Prot::READ).unwrap();
        run_stage0(&mut cpu)
    }

    let bins = build_firmware();
    let updater = package_app(ImageVersion::try_new(1).unwrap(), &bins.updater).unwrap();
    let mut flash = build_flash_image(&bins.shim, &bins.bootloader, &updater);
    assert_eq!(handoff(&flash), Some(stage1_entry(&bins.bootloader)));

    // A correct checksum alone cannot authorize a jump into the header,
    // to a non-Thumb address, or past the last complete instruction.
    let header = BlHeader::parse(bins.bootloader.first_chunk().unwrap());
    let code_start = BL_BASE + u32::try_from(BL_HEADER_LEN).unwrap();
    let image_end = BL_BASE + u32::from(header.body_len);
    for entry_pc in [code_start - 1, code_start, image_end | 1] {
        let mut candidate = flash;
        let image = &mut candidate[SHIM_SIZE..][..bins.bootloader.len()];
        let mut invalid = BlHeader { entry_pc, ..header };
        image[..BL_HEADER_LEN].copy_from_slice(&invalid.encode());
        invalid.fnv32 = bootloader_fnv1a(image).unwrap();
        image[..BL_HEADER_LEN].copy_from_slice(&invalid.encode());
        assert_eq!(handoff(&candidate), Some(stage1_entry(&bins.updater)));
    }

    // Leave both headers intact and invalidate only the last covered byte.
    flash[SHIM_SIZE + bins.bootloader.len() - 1] ^= 1;
    assert_eq!(handoff(&flash), Some(stage1_entry(&bins.updater)));
    flash[BOOTLOADER_SIZE + bins.updater.len() - 1] ^= 1;
    assert_eq!(handoff(&flash), None);
}

#[test]
fn shim_warm_reset_latches_power_before_hashing_with_sram_unmapped() {
    use hk32f030m::regs::AhbClocks;

    #[derive(Debug, PartialEq)]
    enum Access {
        Read(u64),
        Write(u64, i64),
        /// First data read of either Stage-1 slot.
        SlotRead,
    }

    // HK32 resets PA1..PA7 to analog; the SWD pins stay in alternate function.
    const MODER_RESET: u32 = SWD_MODER_AF | 0x0000_fffc;
    const MODER_LATCHED: u32 = (MODER_RESET & !(0b11 << 4)) | (0b01 << 4);
    const MODER: u64 = (GPIOA_BASE + GPIO_MODER) as u64;
    const BSRR: u64 = (GPIOA_BASE + GPIO_BSRR) as u64;

    fn warm_handoff(flash: &[u8; FLASH_SIZE], csr: u32) -> Option<u64> {
        let mut cpu = stage0_cpu(Vec::<Access>::new(), flash);
        for base in [RCC_BASE, GPIOA_BASE] {
            cpu.mem_map(u64::from(base), 4096, Prot::READ | Prot::WRITE)
                .unwrap();
        }
        cpu.mem_write(RCC_CSR, &csr.to_le_bytes()).unwrap();
        cpu.mem_write(MODER, &MODER_RESET.to_le_bytes()).unwrap();
        cpu.add_mem_hook(
            HookType::MEM_READ,
            u64::from(RCC_BASE),
            u64::from(u32::MAX),
            |uc, _, addr, _, _| {
                uc.get_data_mut().push(Access::Read(addr));
                true
            },
        )
        .unwrap();
        cpu.add_mem_hook(
            HookType::MEM_WRITE,
            0,
            u64::from(u32::MAX),
            |uc, _, addr, _, value| {
                uc.get_data_mut().push(Access::Write(addr, value));
                true
            },
        )
        .unwrap();
        cpu.add_mem_hook(
            HookType::MEM_READ,
            u64::from(BL_BASE),
            ROM + FLASH_SIZE as u64 - 1,
            |uc, _, _, _, _| {
                let log = uc.get_data_mut();
                if !log.contains(&Access::SlotRead) {
                    log.push(Access::SlotRead);
                }
                true
            },
        )
        .unwrap();

        let entry = run_stage0(&mut cpu);

        let ahb = AhbClocks::GPIOA.bits();
        assert_eq!(
            cpu.get_data().as_slice(),
            [
                Access::Read(RCC_CSR),
                Access::Read(RCC_AHBENR),
                Access::Write(RCC_AHBENR, i64::from(ahb)),
                // Clock-gate synchronization before the first GPIO access.
                Access::Read(RCC_AHBENR),
                Access::Write(BSRR, i64::from(PA2_BIT)),
                Access::Read(MODER),
                Access::Write(MODER, i64::from(MODER_LATCHED)),
                Access::Write(BSRR, i64::from(PA2_BIT)),
                Access::SlotRead,
            ],
            "PA2 must be latched before hashing, with RCC_CSR never written (csr={csr:#x})"
        );
        for (addr, expected) in [
            (RCC_CSR, csr),
            (RCC_AHBENR, ahb),
            (MODER, MODER_LATCHED),
            (BSRR, PA2_BIT),
        ] {
            let mut word = [0; 4];
            cpu.mem_read(addr, &mut word).unwrap();
            assert_eq!(u32::from_le_bytes(word), expected, "register {addr:#x}");
        }
        entry
    }

    let bins = build_firmware();
    let updater = package_app(ImageVersion::try_new(1).unwrap(), &bins.updater).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &updater);
    let mut without_a = flash;
    without_a[SHIM_SIZE + bins.bootloader.len() - 1] ^= 1;
    let mut without_either = without_a;
    without_either[BOOTLOADER_SIZE + bins.updater.len() - 1] ^= 1;

    for csr in [rcc::CSR_SFTRSTF, rcc::CSR_IWDGRSTF] {
        assert_eq!(
            warm_handoff(&flash, csr),
            Some(stage1_entry(&bins.bootloader))
        );
        assert_eq!(
            warm_handoff(&without_a, csr),
            Some(stage1_entry(&bins.updater))
        );
        assert_eq!(warm_handoff(&without_either, csr), None);
    }
}

#[test]
fn unicorn_cold_boot_boots_app_and_measures_stack() {
    let bins = build_firmware();
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package v1");
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);

    let res = run_unicorn(&flash, EmuConfig::cold_boot());
    assert_app_running_cleanly(&res);
    assert_eq!(res.erase_count, 0, "cold boot must not erase flash");
    assert_eq!(res.halfword_writes, 0, "cold boot must not program flash");
    assert_eq!(res.recovery_requests, 0);
    assert!(
        res.bl_grb.is_empty(),
        "normal cold boot must not flash bootloader WS2812 recovery bar"
    );
    assert!(res.wrpr_reads > 0);
    assert_eq!(
        res.ramcode_bytes, 0,
        "cold boot must skip copying the flash writer"
    );
    assert_eq!(res.eeprom_erases, 0);
    assert_eq!(res.eeprom_writes, 0);
    assert_eq!(res.eeprom, [0xffu8; EEPROM_BYTES]);

    println!(
        "[unicorn_cold_boot] binaries: bootloader={} B, app={} B | Bootloader: .ramcode={} B, stack={} B / {SRAM_BYTES} B (free={} B) | App: stack={} B / {SRAM_BYTES} B (free={} B) | polls={}, iwdg_pets={}, adc_reads={}, ws2812_writes={}",
        bins.bootloader.len(),
        bins.app.len(),
        res.ramcode_bytes,
        res.bootloader_stack_bytes,
        SRAM_BYTES - res.ramcode_bytes - res.bootloader_stack_bytes,
        res.app_stack_bytes,
        SRAM_BYTES - res.app_stack_bytes,
        res.refloat_polls,
        res.app_iwdg_pets,
        res.adc_reads,
        res.ws2812_writes,
    );
    if let Some(instructions) = res.app_instructions {
        let frames = res.grb.len() / 30;
        println!(
            "[LCM_COUNT_INSNS] cold boot: app_instructions={instructions}, frames={frames} (simulated ticks, instruction count excludes bootloader)"
        );
    }
}

#[test]
fn unicorn_bootloader_rejects_a_bad_last_body_page_and_recovers_the_entire_slot() {
    let bins = build_firmware();
    let version = ImageVersion::try_new(2).unwrap();
    let slot = package_app(version, &bins.app).unwrap();
    let mut flash = build_flash_image(&bins.shim, &bins.bootloader, &slot);

    // Keep the manifest and executable intact. The body CRC also covers
    // the final byte of padding immediately before the manifest page.
    assert!(bins.app.len() < APP_BODY_SIZE);
    flash[BOOTLOADER_SIZE + APP_BODY_SIZE - 1] ^= 1;
    let rejected = run_unicorn(&flash, EmuConfig::cold_boot());
    assert!(!rejected.app_entered);
    assert_eq!(rejected.stop_reason, Some(StopReason::PowerOff));
    assert!(rejected.confirms.is_empty());
    assert_eq!(rejected.flash, flash);

    // With a sender, the same cold boot must fetch the manifest and all
    // body pages, including the damaged last page, before confirming.
    let recovery = EmuConfig {
        sender_image: Some(slot),
        allow_flash_writes: true,
        ..EmuConfig::cold_boot()
    };
    let repaired = run_unicorn(&flash, recovery);
    assert_app_running_cleanly(&repaired);
    assert_eq!(repaired.recovery_requests, 1 + usize::from(BODY_PAGES));
    assert_eq!(&repaired.flash[BOOTLOADER_SIZE..], &slot);
    assert_eq!(repaired.confirms, [version.get(); 3]);
}

#[test]
fn unicorn_bootloader_watchdog_crash_recovers_and_allows_downgrade() {
    let bins = build_firmware();
    let app_v5 = package_app(ImageVersion::try_new(5).unwrap(), &bins.app).expect("package v5");
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).expect("package v2");
    let flash_v5 = build_flash_image(&bins.shim, &bins.bootloader, &app_v5);

    // Run 1: IWDGRSTF with valid v5 and NO bridge -> brief recovery poll, then boot v5 (NEVER drop PA2!).
    let mut cfg_no_bridge = EmuConfig::cold_boot();
    cfg_no_bridge.reset_csr = rcc::CSR_IWDGRSTF;
    cfg_no_bridge.hold_ms = 0;
    cfg_no_bridge.allow_flash_writes = true;
    let res1 = run_unicorn(&flash_v5, cfg_no_bridge);
    assert_app_running_cleanly(&res1);
    assert_eq!(res1.ignored_recovery_polls, 20);
    assert_eq!(res1.erase_count, 0);
    assert_eq!(res1.halfword_writes, 0);
    assert_eq!(
        verify_app(res1.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(5).unwrap())
    );

    // Run 1b: IWDGRSTF with NO valid app and NO bridge -> full recovery window, then safe power_off().
    let mut flash_blank = [0xffu8; FLASH_SIZE];
    flash_blank[..bins.shim.len()].copy_from_slice(&bins.shim);
    flash_blank[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()].copy_from_slice(&bins.bootloader);
    let mut cfg_blank = EmuConfig::cold_boot();
    cfg_blank.reset_csr = rcc::CSR_IWDGRSTF;
    cfg_blank.hold_ms = 0;
    cfg_blank.allow_flash_writes = true;
    let res1b = run_unicorn(&flash_blank, cfg_blank);
    assert_eq!(res1b.stop_reason, Some(StopReason::PowerOff));
    assert!(!res1b.app_entered);
    assert!(!res1b.iwdg_enabled);
    assert!(res1b.power_off_seen);
    assert!(res1b.power_off_iwdg_pets >= 3);
    assert_eq!(res1b.ignored_recovery_polls, 600);
    assert_eq!(
        res1b.bl_grb.len(),
        60,
        "recovery must hold steady (one ON frame, one OFF frame on power_off) without strobing"
    );
    assert_eq!(
        &res1b.bl_grb[..30],
        [16, 0, 32].repeat(10).as_slice(),
        "recovery mode must show steady dim cyan-blue (G=16, R=0, B=32)"
    );
    assert_eq!(
        &res1b.bl_grb[30..],
        &[0u8; 30],
        "power_off must clear the WS2812 status bar before dropping PA2"
    );

    // Run 2: IWDGRSTF with Sender serving v2 (downgrade v5 -> v2).
    let mut cfg_downgrade = EmuConfig::cold_boot();
    cfg_downgrade.reset_csr = rcc::CSR_IWDGRSTF;
    cfg_downgrade.hold_ms = 0;
    cfg_downgrade.allow_flash_writes = true;
    cfg_downgrade.sender_image = Some(app_v2);
    let res2 = run_unicorn(&flash_v5, cfg_downgrade);
    assert_app_running_cleanly(&res2);
    assert_eq!(res2.erase_count, usize::from(BODY_PAGES) + 2);
    assert_eq!(
        res2.halfword_writes,
        (usize::from(BODY_PAGES) + 1) * HALFWORDS_PER_PAGE
    );
    assert_eq!(res2.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(res2.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(
        &res2.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
        bins.bootloader.as_slice()
    );

    println!(
        "[unicorn_bootloader_watchdog_downgrade] v5->v2 recovery: .ramcode={} B, recovery_stack={} B / {SRAM_BYTES} B (free={} B), app_stack={} B / {SRAM_BYTES} B | erases={}, halfwords={}, confirms={:?}",
        res2.ramcode_bytes,
        res2.bootloader_stack_bytes,
        SRAM_BYTES - res2.ramcode_bytes - res2.bootloader_stack_bytes,
        res2.app_stack_bytes,
        res2.erase_count,
        res2.halfword_writes,
        res2.confirms,
    );
}

#[test]
fn unicorn_bootloader_4s_hold_and_enter_ota_soft_reset_upgrade() {
    let bins = build_firmware();
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package v1");
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).expect("package v2");
    let app_v3 = package_app(ImageVersion::try_new(3).unwrap(), &bins.app).expect("package v3");
    let flash_v1 = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);

    // Run 1: Cold boot with 4,000 ms button hold -> upgrades v1 -> v2, commits & boots v2.
    let mut cfg_hold = EmuConfig::cold_boot();
    cfg_hold.hold_ms = 4_000;
    cfg_hold.allow_flash_writes = true;
    cfg_hold.sender_image = Some(app_v2);
    let res1 = run_unicorn(&flash_v1, cfg_hold);
    assert_app_running_cleanly(&res1);
    assert_eq!(res1.confirms, vec![2, 2, 2]);
    assert_eq!(
        res1.bl_grb,
        [16, 0, 32].repeat(20),
        "4 s recovery hold must light steady dim cyan-blue without strobing"
    );
    assert_eq!(
        verify_app(res1.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );

    // Run 1b: Cold boot with realistic mechanical switch bounces (<50 ms) during a 4 s hold
    // must still enter recovery and upgrade v1 -> v2, while a >=50 ms release aborts the hold.
    const BOUNCES: [(u32, u32); 4] = [(1, 20), (500, 530), (2_000, 2_025), (3_900, 3_940)];
    let mut cfg_bounce = EmuConfig::cold_boot();
    cfg_bounce.hold_ms = 4_200;
    cfg_bounce.hold_bounce_ranges = &BOUNCES;
    cfg_bounce.allow_flash_writes = true;
    cfg_bounce.sender_image = Some(app_v2);
    let res_bounce = run_unicorn(&flash_v1, cfg_bounce);
    assert_app_running_cleanly(&res_bounce);
    assert_eq!(res_bounce.confirms, vec![2, 2, 2]);
    assert!(res_bounce.bl_grb.len() >= 30);

    const LONG_RELEASE: [(u32, u32); 1] = [(500, 560)];
    let mut cfg_abort = EmuConfig::cold_boot();
    cfg_abort.hold_ms = 4_200;
    cfg_abort.hold_bounce_ranges = &LONG_RELEASE;
    cfg_abort.allow_flash_writes = true;
    cfg_abort.sender_image = Some(app_v2);
    let res_abort = run_unicorn(&flash_v1, cfg_abort);
    assert_app_running_cleanly(&res_abort);
    assert_eq!(res_abort.recovery_requests, 0);
    assert!(res_abort.bl_grb.is_empty());

    // Run 2a: Boot app (v2), receive parked Refloat telemetry on poll 1, then ENTER_OTA_FRAME on poll 2.
    let mut cfg_enter_ota = EmuConfig::cold_boot();
    cfg_enter_ota.stop_after_refloat_polls = None;
    cfg_enter_ota.inject_enter_ota_at_poll = Some(2);
    let res2a = run_unicorn(&res1.flash, cfg_enter_ota);
    assert_eq!(res2a.stop_reason, Some(StopReason::SysResetReq));
    assert!(res2a.app_entered);
    assert_eq!(res2a.refloat_polls, 2);
    assert_eq!(res2a.erase_count, 0);
    assert_eq!(res2a.halfword_writes, 0);

    // Run 2b: Reboot bootloader with RCC_CSR.SFTRSTF set -> brief poll downloads v3, commits & boots v3.
    let mut cfg_soft_reset = EmuConfig::cold_boot();
    cfg_soft_reset.reset_csr = rcc::CSR_SFTRSTF;
    cfg_soft_reset.hold_ms = 0;
    cfg_soft_reset.allow_flash_writes = true;
    cfg_soft_reset.sender_image = Some(app_v3);
    let res2b = run_unicorn(&res2a.flash, cfg_soft_reset);
    assert_app_running_cleanly(&res2b);
    assert!(
        res2b.shim_pa2_latched_after_ahb_sync,
        "lcm-shim warm reset must sync RCC_AHBENR before latching PA2 HIGH"
    );
    assert_eq!(res2b.confirms, vec![3, 3, 3]);
    assert_eq!(
        verify_app(res2b.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(3).unwrap())
    );

    println!(
        "[unicorn_bootloader_4s_hold_and_enter_ota] hold v1->v2 stack={} B, soft-reset v2->v3 stack={} B, app_stack={} B | confirms={:?}",
        res1.bootloader_stack_bytes,
        res2b.bootloader_stack_bytes,
        res2b.app_stack_bytes,
        res2b.confirms
    );
}

#[test]
fn unicorn_recovery_hold_tolerates_49_released_ticks_but_not_50() {
    // One button sample per tick, so each range length is the release streak.
    const RELEASE_49: [(u32, u32); 1] = [(500, 549)];
    const RELEASE_50: [(u32, u32); 1] = [(500, 550)];

    let bins = build_firmware();
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);
    // Cut at manifest invalidation: enough to prove recovery was entered.
    let config = |releases: &'static [(u32, u32)]| EmuConfig {
        hold_ms: 4_200,
        hold_bounce_ranges: releases,
        sender_image: Some(app_v2),
        allow_flash_writes: true,
        cut: Some(FlashCut::Erase { replace: 0 }),
        ..EmuConfig::cold_boot()
    };

    let held = run_unicorn(&flash, config(&RELEASE_49));
    assert_eq!(held.stop_reason, Some(StopReason::PowerCut));
    assert_eq!(held.recovery_pages, [MANIFEST_PAGE_INDEX]);
    assert!(!held.app_entered);

    let released = run_unicorn(&flash, config(&RELEASE_50));
    assert_app_running_cleanly(&released);
    assert_eq!(released.recovery_requests, 0);
    assert_eq!(released.erase_count, 0);
    assert!(released.bl_grb.is_empty());
}

#[test]
fn unicorn_bootloader_interrupted_update_every_erase_program_and_manifest_boundary() {
    let bins = build_firmware();
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package v1");
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).expect("package v2");
    let flash_v1 = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);
    let commit_replace = usize::from(BODY_PAGES) + 1; // Manifest follows the body.

    // Collect every Unicorn power-cut boundary:
    // - Manifest invalidation (erase only)
    // - Erase each body page
    // - Representative body page mid-program halfwords
    // - Manifest commit page erase and cuts after halfwords 12, 62 and 63 (before the final CRC).
    let mut cuts = vec![FlashCut::Erase { replace: 0 }];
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
            halfwords: 12,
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
    let manifest_off = BOOTLOADER_SIZE + APP_BODY_SIZE;

    for &cut in &cuts {
        let mut cfg = EmuConfig::cold_boot();
        cfg.reset_csr = rcc::CSR_SFTRSTF;
        cfg.hold_ms = 0;
        cfg.allow_flash_writes = true;
        cfg.sender_image = Some(app_v2);
        cfg.cut = Some(cut);
        cfg.stop_after_refloat_polls = None;
        let res = run_unicorn(&flash_v1, cfg);
        assert!(res.cut_hit, "Unicorn power cut was not reached: {cut:?}");
        assert_eq!(res.stop_reason, Some(StopReason::PowerCut));
        assert!(!res.app_entered);
        assert_eq!(
            &res.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
            bins.bootloader.as_slice()
        );

        let slot: &[u8; APP_SLOT_SIZE] = res.flash[BOOTLOADER_SIZE..].try_into().unwrap();
        assert_eq!(
            verify_app(slot),
            None,
            "torn flash erroneously verified after Unicorn cut {cut:?}"
        );

        // Verify exact byte-level manifest commit boundary state before CRC-16 halfword.
        if cut
            == (FlashCut::Program {
                replace: commit_replace,
                halfwords: 12,
            })
        {
            assert_eq!(
                &res.flash[manifest_off..manifest_off + 24],
                &app_v2[APP_BODY_SIZE..APP_BODY_SIZE + 24],
                "manifest fields must be written at halfword 12 cut"
            );
            assert_eq!(
                &res.flash[manifest_off + PAGE_SIZE - 2..manifest_off + PAGE_SIZE],
                &[0xff, 0xff],
                "trailing CRC-16 must remain erased at halfword 12 cut"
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

    // Cold-boot bootloader on each key torn flash with a normal 1 ms button press (NO 4 s hold!).
    for (cut, torn_flash) in &saved_torn_images {
        let mut cfg_recover = EmuConfig::cold_boot();
        cfg_recover.reset_csr = 0;
        cfg_recover.hold_ms = 1;
        cfg_recover.allow_flash_writes = true;
        cfg_recover.sender_image = Some(app_v2);
        let recovered = run_unicorn(torn_flash, cfg_recover);
        assert_app_running_cleanly(&recovered);
        assert_eq!(
            recovered.confirms,
            vec![2, 2, 2],
            "automatic torn-flash recovery failed for {cut:?}"
        );
        assert_eq!(
            verify_app(recovered.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
            Some(ImageVersion::try_new(2).unwrap()),
            "recovered image failed verification for {cut:?}"
        );
    }

    println!(
        "[unicorn_bootloader_torn_cuts] verified {} Unicorn Cortex-M0 power cuts (all verify_app == None) + {} cold-boot 1ms auto-recoveries to v2",
        cuts.len(),
        saved_torn_images.len(),
    );
}

#[test]
fn unicorn_universal_cold_boot_wakes_without_button_press_and_latches_adv2_pd2() {
    let bins = build_firmware();
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package v1");
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).expect("package v2");
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);

    // Universal bootloader wakes after 500 ms settle without button press, and ADV2 PD2 >= 2.5 V
    // self-latches `active_low_charge_sense` into persistent EEPROM.
    let mut cfg_wake = EmuConfig::adv2_cold_boot();
    cfg_wake.reset_csr = 0;
    cfg_wake.hold_ms = 0;
    cfg_wake.stop_after_refloat_polls = Some(36);
    cfg_wake.max_insns = 150_000_000;
    let res = run_unicorn(&flash, cfg_wake);
    assert_app_running_cleanly(&res);
    assert_eq!(res.erase_count, 0, "cold boot must not erase flash");
    assert_eq!(res.halfword_writes, 0, "cold boot must not program flash");
    assert_eq!(res.recovery_requests, 0);
    assert!(
        res.bl_grb.is_empty(),
        "normal cold boot must not flash bootloader WS2812 recovery bar"
    );
    assert_eq!(res.ignored_recovery_polls, 0);
    let saved = lcm_core::prefs::Preferences::decode(res.eeprom[..16].try_into().unwrap())
        .expect("ADV2 PD2 >= 2.5 V must self-latch active_low_charge_sense to EEPROM");
    assert!(saved.active_low_charge_sense());

    // Holding the button for 4,000 ms from cold boot still enters bootloader OTA recovery.
    let mut cfg_hold = EmuConfig::adv2_cold_boot();
    cfg_hold.reset_csr = 0;
    cfg_hold.hold_ms = 4_000;
    cfg_hold.allow_flash_writes = true;
    cfg_hold.sender_image = Some(app_v2);
    let hold_res = run_unicorn(&flash, cfg_hold);
    assert_app_running_cleanly(&hold_res);
    assert_eq!(hold_res.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(hold_res.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );
}

#[test]
fn unicorn_bootloader_universal_blank_flash_and_parked_re_ota() {
    let bins = build_firmware();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package v1");
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).expect("package v2");
    let mut cfg_v1 = EmuConfig::adv2_cold_boot();
    cfg_v1.reset_csr = rcc::CSR_SFTRSTF;
    cfg_v1.hold_ms = 0;
    cfg_v1.allow_flash_writes = true;
    cfg_v1.sender_image = Some(app_v1);
    let res_v1 = run_unicorn(&flash, cfg_v1);
    assert_app_running_cleanly(&res_v1);
    assert_eq!(res_v1.confirms, vec![1, 1, 1]);
    assert_eq!(
        verify_app(res_v1.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(1).unwrap())
    );

    // Step 2: Fresh parked Refloat on poll 1 authorizes ENTER_OTA_FRAME on poll 2.
    let mut cfg_enter = EmuConfig::adv2_cold_boot();
    cfg_enter.hold_ms = 0;
    cfg_enter.stop_after_refloat_polls = None;
    cfg_enter.inject_enter_ota_at_poll = Some(2);
    let res_enter = run_unicorn(&res_v1.flash, cfg_enter);
    assert_eq!(res_enter.stop_reason, Some(StopReason::SysResetReq));
    assert!(res_enter.app_entered);
    assert_eq!(res_enter.refloat_polls, 2);

    // Step 3: SYSRESETREQ into universal bootloader -> upgrades v1 -> v2 cleanly.
    let mut cfg_v2 = EmuConfig::adv2_cold_boot();
    cfg_v2.reset_csr = rcc::CSR_SFTRSTF;
    cfg_v2.hold_ms = 0;
    cfg_v2.allow_flash_writes = true;
    cfg_v2.sender_image = Some(app_v2);
    let res_v2 = run_unicorn(&res_enter.flash, cfg_v2);
    assert_app_running_cleanly(&res_v2);
    assert_eq!(res_v2.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(res_v2.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );
}

#[test]
fn unicorn_pc5_stays_floating_input_on_boot_and_power_off() {
    let bins = build_firmware();
    // Cold boot into valid app.
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let boot_res = run_unicorn(&flash, EmuConfig::cold_boot());
    assert_app_running_cleanly(&boot_res);
    assert_eq!(boot_res.pc5_reset_count, 0);

    // Blank app slot after IWDGRSTF -> recovery timeout -> power_off().
    let flash_blank = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let mut off_cfg = EmuConfig::cold_boot();
    off_cfg.reset_csr = rcc::CSR_IWDGRSTF;
    off_cfg.hold_ms = 0;
    let off_res = run_unicorn(&flash_blank, off_cfg);
    assert_eq!(off_res.stop_reason, Some(StopReason::PowerOff));
    assert!(!off_res.app_entered);
    assert!(off_res.power_off_seen);
    assert_eq!(off_res.pc5_reset_count, 0);
    assert!(off_res.gpioc_brr_count >= 2);
}

#[test]
fn unicorn_click_persists_both_preferences_and_reboot_only_programs_changes() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let mut eeprom = [0xff; EEPROM_BYTES];

    // Exact v2 records (duty_alert_pct = 70%), including big-endian CRC, independent of the encoder.
    let mut expected = [0xff; EEPROM_BYTES];
    // Erased slots need only the initial commit. Replacing both valid records
    // changes three body bytes and programs the marker twice per slot.
    for (flags, writes) in [(0x19, 32), (0x1f, 10)] {
        let result = run_unicorn(
            &flash,
            EmuConfig {
                app_clicks: &[3],
                stop_after_refloat_polls: Some(38),
                max_insns: 150_000_000,
                eeprom,
                ..EmuConfig::cold_boot()
            },
        );
        assert_app_running_cleanly(&result);
        let body = [b'L', b'P', 2, flags, 0, 100, 20, 0, 70, 2, 2, 5, 6, 0];
        let crc = vesc_protocol::crc16(&body).to_be_bytes();
        let mut record = [0u8; 16];
        record[..14].copy_from_slice(&body);
        record[14..16].copy_from_slice(&crc);
        for offset in [0, 64] {
            expected[offset..offset + record.len()].copy_from_slice(&record);
        }
        assert_eq!(result.eeprom, expected);
        assert_eq!(result.eeprom_erases, writes);
        assert_eq!(result.eeprom_writes, writes);
        assert_eq!(result.flash, flash);
        eeprom = result.eeprom;
    }
}

#[test]
fn unicorn_shim_zero_brick_power_cut_matrix() {
    let bins = build_firmware();
    let updater_slot =
        package_app(ImageVersion::try_new(99).unwrap(), &bins.updater).expect("package updater");
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package app");

    let updater_cfg = |cut: Option<FlashCut>| EmuConfig {
        reset_csr: 0,
        wrpr: u32::MAX,
        hold_ms: 0,
        allow_flash_writes: true,
        writable_flash_range: BL_BASE as u64..ROM + FLASH_SIZE as u64,
        allow_slot_b_standalone: true,
        cut,
        stop_after_refloat_polls: None,
        max_insns: 80_000_000,
        ..EmuConfig::cold_boot()
    };

    // Case 1: Slot A is completely erased (0xFF), only Slot B (FWB2) is present.
    // `lcm-shim` must boot Slot B, install Slot A, erase manifest + Slot B header, and reset.
    let erased_slot_a = build_flash_image(&bins.shim, &[0xff; BL_SIZE], &updater_slot);
    let clean = run_unicorn(&erased_slot_a, updater_cfg(None));
    assert_eq!(clean.stop_reason, Some(StopReason::SysResetReq));
    println!(
        "[slot A install] erases={}, halfwords={}, stack={} B",
        clean.erase_count,
        clean.halfword_writes,
        clean.bootloader_stack_bytes.max(clean.app_stack_bytes)
    );

    // A failed header readback must leave the recovery image available for retry.
    let mut stuck = updater_cfg(None);
    stuck.incomplete_erase_page = Some(u8::try_from(SHIM_SIZE / PAGE_SIZE).unwrap());
    let failed = run_unicorn(&erased_slot_a, stuck);
    assert_eq!(failed.stop_reason, Some(StopReason::PowerOff));
    assert_eq!(failed.erase_count, 3);
    assert_eq!(failed.halfword_writes, 0);
    assert!(!failed.flash_unlocked);
    assert_eq!(&failed.flash[BOOTLOADER_SIZE..], &updater_slot);

    assert_eq!(&clean.flash[..bins.shim.len()], bins.shim.as_slice());
    assert_eq!(
        &clean.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
        bins.bootloader.as_slice()
    );
    assert!(
        verify_bl_slot(
            &clean.flash[SHIM_SIZE..SHIM_SIZE + BL_SIZE],
            BL_SLOT_A_MAGIC,
            BL_BASE,
            BL_SIZE
        )
        .is_some()
    );
    assert_eq!(
        verify_app(clean.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        None,
        "updater must erase manifest before reset"
    );
    assert_eq!(
        verify_bl_slot(
            &clean.flash[BOOTLOADER_SIZE..BOOTLOADER_SIZE + APP_BODY_SIZE],
            BL_SLOT_B_MAGIC,
            SLOT_B_BASE,
            APP_BODY_SIZE
        ),
        None,
        "updater must erase Slot B FWB2 header before reset"
    );

    // Rebooting after cleanup must run the newly installed Slot A bootloader -> recovery -> app v1.
    let mut recover_cfg = EmuConfig::cold_boot();
    recover_cfg.reset_csr = rcc::CSR_SFTRSTF;
    recover_cfg.hold_ms = 0;
    recover_cfg.allow_flash_writes = true;
    recover_cfg.sender_image = Some(app_v1);
    let booted = run_unicorn(&clean.flash, recover_cfg);
    assert_app_running_cleanly(&booted);
    assert_eq!(booted.confirms, vec![1, 1, 1]);

    // Invalidate first, then program changed body pages and the header.
    // Both cleanup operations are erase-only.
    let total_replaces = clean.erase_count;
    assert!(
        total_replaces >= 16,
        "expected full Slot A + cleanup writes (got {total_replaces})"
    );

    let programmed = 1..total_replaces - 2;
    assert_eq!(clean.halfword_writes, programmed.len() * HALFWORDS_PER_PAGE);
    let mut cut_count = 0usize;
    for replace in 0..total_replaces {
        let mid_program = programmed.contains(&replace).then_some(FlashCut::Program {
            replace,
            halfwords: 16,
        });
        for cut in std::iter::once(FlashCut::Erase { replace }).chain(mid_program) {
            let torn = run_unicorn(&erased_slot_a, updater_cfg(Some(cut)));
            assert!(torn.cut_hit, "cut not reached: {cut:?}");
            assert_eq!(torn.stop_reason, Some(StopReason::PowerCut));
            assert_eq!(
                &torn.flash[..bins.shim.len()],
                bins.shim.as_slice(),
                "lcm-shim must never be modified at {cut:?}"
            );

            // Reboot from 0x0800_0000 after power cut: MUST always succeed with zero brick!
            let resumed = run_unicorn(&torn.flash, updater_cfg(None));
            if resumed.stop_reason == Some(StopReason::SysResetReq) {
                assert_eq!(
                    &resumed.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
                    bins.bootloader.as_slice(),
                    "resumed Slot A mismatch after {cut:?}"
                );
            } else {
                // Only valid after Slot A was already fully committed and manifest erased
                // (so `lcm-shim` booted the NEW valid Slot A bootloader into recovery!).
                assert_eq!(
                    &torn.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
                    bins.bootloader.as_slice(),
                    "Slot A must already be complete when shim skips Slot B after {cut:?}"
                );
                assert_eq!(
                    resumed.stop_reason,
                    Some(StopReason::PowerOff),
                    "recovery after {cut:?} must finish cleanly with PowerOff, not exhaust max_insns"
                );
                assert_eq!(resumed.ignored_recovery_polls, 600);
            }
            cut_count += 1;
        }
    }

    // Case 2b: Warm reset (`SFTRSTF`) into `lcm-bl-updater` with erased Slot A must still
    // arm IWDG so any `halt()` cannot wedge PA2 ON forever.
    let mut warm_updater_cfg = updater_cfg(None);
    warm_updater_cfg.reset_csr = rcc::CSR_SFTRSTF;
    let warm = run_unicorn(&erased_slot_a, warm_updater_cfg);
    assert_eq!(warm.stop_reason, Some(StopReason::SysResetReq));
    assert!(
        warm.iwdg_enabled,
        "lcm-bl-updater must arm IWDG on warm resets even when lcm-shim already set PA2 output"
    );

    // Case 3: Valid-but-older Slot A (locked GPIO handoff) launches Slot B `lcm-bl-updater`
    // and cleanly upgrades Slot A's bl_version from 0 -> 1 without touching locked GPIOA_MODER.
    let read_slot_a_version = |slot_a: &[u8; BL_SIZE]| -> Option<u8> {
        let _ = lcm_protocol::update::verify_bl_slot(slot_a, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)?;
        let hdr_bytes: &[u8; lcm_protocol::update::BL_HEADER_LEN] = slot_a
            [..lcm_protocol::update::BL_HEADER_LEN]
            .try_into()
            .ok()?;
        Some(lcm_protocol::update::BlHeader::parse(hdr_bytes).bl_version)
    };
    let mut older_bl = bins.bootloader.clone();
    older_bl[10] = 0; // bl_version byte (byte 12 is fnv32!)
    seal_bl_image(&mut older_bl, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).expect("seal older BL");
    let mut older_slot_a = [0xffu8; BL_SIZE];
    older_slot_a[..older_bl.len()].copy_from_slice(&older_bl);
    assert_eq!(
        read_slot_a_version(&older_slot_a),
        Some(0),
        "older bootloader must seal with version 0"
    );
    let older_flash = build_flash_image(&bins.shim, &older_bl, &updater_slot);
    let upgraded = run_unicorn(&older_flash, updater_cfg(None));
    assert_eq!(upgraded.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(upgraded.halfword_writes, HALFWORDS_PER_PAGE);
    assert_eq!(
        upgraded.erase_count, 4,
        "only the differing header and the two cleanup pages should be erased"
    );
    assert_eq!(
        read_slot_a_version(
            upgraded.flash[SHIM_SIZE..SHIM_SIZE + BL_SIZE]
                .try_into()
                .unwrap()
        ),
        Some(lcm_protocol::update::BL_VERSION_CURRENT)
    );
    assert_eq!(
        &upgraded.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
        bins.bootloader.as_slice()
    );
    assert_eq!(&upgraded.flash[..bins.shim.len()], bins.shim.as_slice());

    // Change the final body page as well. Pairing must reach that page while
    // still skipping every matching body page between it and the header.
    let mut older_with_changed_tail = older_bl.clone();
    older_with_changed_tail.resize(BL_SIZE, 0xff);
    older_with_changed_tail[BL_SIZE - 1] ^= 1;
    seal_bl_image(
        &mut older_with_changed_tail,
        BL_SLOT_A_MAGIC,
        BL_BASE,
        BL_SIZE,
    )
    .expect("seal older image with a changed final body page");
    let older_tail_flash = build_flash_image(&bins.shim, &older_with_changed_tail, &updater_slot);
    let upgraded_tail = run_unicorn(&older_tail_flash, updater_cfg(None));
    assert_eq!(upgraded_tail.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(
        upgraded_tail.erase_count, 5,
        "header invalidation, changed tail, header commit and two cleanup pages"
    );
    assert_eq!(
        &upgraded_tail.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
        bins.bootloader.as_slice()
    );

    println!(
        "[unicorn_shim_zero_brick] verified {cut_count} simulated cuts across {total_replaces} erases, warm-reset watchdog and locked-GPIO handoff"
    );
}

#[test]
fn unicorn_protected_bootloader_update_safety() {
    let bins = build_firmware();
    // Keep this fixture in a harmless Thumb loop after the PVAPP marker so
    // unrelated app behavior cannot affect the flash safety observations.
    let mut safe_app = bins.app.clone();
    safe_app[8..10].copy_from_slice(&0xe7feu16.to_le_bytes());
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &safe_app).unwrap();
    let updater = package_app(ImageVersion::try_new(99).unwrap(), &bins.updater).unwrap();
    assert_ne!(
        u32::from_le_bytes(
            updater[APP_BODY_SIZE + 20..APP_BODY_SIZE + 24]
                .try_into()
                .unwrap()
        ),
        APP_BASE + 9,
        "updater manifest entry must differ from the fixed app Reset entry"
    );

    for wrpr in [0xffff_fff0, 0xffff_fffd] {
        let flash = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);
        let mut cfg = EmuConfig::cold_boot();
        cfg.wrpr = wrpr;
        cfg.reset_csr = rcc::CSR_IWDGRSTF;
        cfg.allow_flash_writes = true;
        cfg.allow_slot_b_standalone = true;
        cfg.sender_image = Some(updater);
        cfg.stop_after_refloat_polls = None;
        let refused = run_unicorn(&flash, cfg);
        assert!(
            refused.confirms.is_empty(),
            "WRPR={wrpr:#x}: {:?}",
            refused.confirms
        );
        assert_eq!(refused.erase_count, 0, "WRPR={wrpr:#x}");
        assert_eq!(refused.flash, flash, "WRPR={wrpr:#x}");
    }

    // Keep the older Slot A executable while making it differ from the
    // replacement. Even partial protection must prevent a header rewrite.
    let mut old_bl = bins.bootloader.clone();
    old_bl[lcm_protocol::update::BL_VERSION_OFFSET] = 0;
    seal_bl_image(&mut old_bl, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).unwrap();
    let mut old_slot = [0xff; BL_SIZE];
    old_slot[..old_bl.len()].copy_from_slice(&old_bl);
    for wrpr in [0xffff_fff0, 0xffff_fffd] {
        let flash = build_flash_image(&bins.shim, &old_slot, &updater);
        let mut cfg = EmuConfig::cold_boot();
        cfg.wrpr = wrpr;
        cfg.allow_flash_writes = true;
        cfg.allow_slot_b_standalone = true;
        cfg.writable_flash_range = BL_BASE as u64..ROM + FLASH_SIZE as u64;
        let retired = run_unicorn(&flash, cfg);
        assert_eq!(retired.stop_reason, Some(StopReason::SysResetReq));
        assert_eq!(retired.halfword_writes, 0);
        assert_eq!(
            retired.erase_count, 1,
            "only manifest cleanup, WRPR={wrpr:#x}"
        );
        assert_eq!(retired.confirms, Vec::<u32>::new());
        assert_eq!(
            &retired.flash[SHIM_SIZE..SHIM_SIZE + BL_SIZE],
            &old_slot,
            "protected Slot A must remain untouched, WRPR={wrpr:#x}"
        );
        assert_eq!(
            verify_app(retired.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
            None,
            "updater manifest must be retired, WRPR={wrpr:#x}"
        );
    }

    // App updates remain valid with bootloader-only protection.
    let app_v2 = package_app(ImageVersion::try_new(2).unwrap(), &safe_app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &app_v1);
    let mut cfg = EmuConfig::cold_boot();
    cfg.wrpr = 0xffff_fff0;
    cfg.reset_csr = rcc::CSR_IWDGRSTF;
    cfg.allow_flash_writes = true;
    cfg.allow_slot_b_standalone = true;
    cfg.sender_image = Some(app_v2);
    cfg.stop_after_refloat_polls = None;
    let updated = run_unicorn(&flash, cfg);
    assert_eq!(updated.confirms, vec![2, 2, 2]);
    assert_eq!(
        verify_app(updated.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        Some(ImageVersion::try_new(2).unwrap())
    );
}

#[test]
fn slot_b_manifest_erase_failure_retires_updater_only_when_slot_a_is_current() {
    let bins = build_firmware();
    let updater = package_app(ImageVersion::try_new(99).unwrap(), &bins.updater).unwrap();
    let mut older = bins.bootloader.clone();
    older[10] = 0;
    seal_bl_image(&mut older, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).unwrap();

    let manifest = u8::try_from(FLASH_SIZE / PAGE_SIZE - 1).unwrap();
    let config = || EmuConfig {
        allow_flash_writes: true,
        allow_slot_b_standalone: true,
        always_fail_flash_page: Some(manifest),
        ..EmuConfig::cold_boot()
    };
    let protected = build_flash_image(&bins.shim, &older, &updater);
    let parked = run_unicorn(&protected, config());
    assert_eq!(parked.stop_reason, Some(StopReason::PowerOff));
    assert_eq!(parked.erase_count, 1);
    assert_eq!(parked.flash, protected);

    let current = build_flash_image(&bins.shim, &bins.bootloader, &updater);
    let reset = run_unicorn(&current, config());
    assert_eq!(reset.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(reset.erase_count, 2);
    assert_eq!(reset.halfword_writes, 0);
    assert_eq!(&reset.flash[..BOOTLOADER_SIZE], &current[..BOOTLOADER_SIZE]);
    assert_eq!(
        &reset.flash[BOOTLOADER_SIZE..BOOTLOADER_SIZE + PAGE_SIZE],
        &[0xff; PAGE_SIZE]
    );
    assert_eq!(
        &reset.flash[BOOTLOADER_SIZE + PAGE_SIZE..],
        &current[BOOTLOADER_SIZE + PAGE_SIZE..]
    );
}

#[test]
fn unicorn_legacy_shim_migrator_end_to_end() {
    const LEGACY_BL_SIZE: usize = 2_560;
    const LEGACY_APP_SLOT_SIZE: usize = 13_824;

    let bins = build_firmware();
    let migrator_slot = legacy_migrator_slot();
    let app_v1 = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).expect("package app");

    // Simulate legacy PVSTG003 bootloader handoff: fake pages 0..20, locked GPIOA..D,
    // PA2 output HIGH, IWDG armed, WRPR unprotected, starting straight at migrator Reset
    // linked at legacy `0x0800_0A00` (`LEGACY_BL_SIZE = 2,560`).
    let mut flash = [0xa5u8; FLASH_SIZE];
    flash[LEGACY_BL_SIZE..LEGACY_BL_SIZE + LEGACY_APP_SLOT_SIZE].copy_from_slice(migrator_slot);
    let mig_reset = u32::from_le_bytes(migrator_slot[4..8].try_into().unwrap());
    flash[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    flash[4..8].copy_from_slice(&mig_reset.to_le_bytes());

    let cfg = EmuConfig {
        reset_csr: 0,
        wrpr: u32::MAX,
        hold_ms: 0,
        allow_flash_writes: true,
        allow_slot_b_standalone: true,
        writable_flash_range: ROM..ROM + FLASH_SIZE as u64,
        stop_after_refloat_polls: None,
        iwdg_already_armed: true,
        legacy_handoff: true,
        max_insns: 80_000_000,
        ..EmuConfig::cold_boot()
    };
    let migrated = run_unicorn(&flash, cfg);
    assert_eq!(migrated.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(
        migrated.halfword_writes,
        (migrated.erase_count - 1) * HALFWORDS_PER_PAGE
    );
    assert_eq!(&migrated.flash[..bins.shim.len()], bins.shim.as_slice());
    assert_eq!(
        &migrated.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
        bins.bootloader.as_slice()
    );
    assert_eq!(
        &migrated.flash[FLASH_SIZE - PAGE_SIZE..],
        &[0xff; PAGE_SIZE],
        "page 127 manifest must be erased after migration"
    );

    // Now reboot from 0x0800_0000: `lcm-shim` boots `lcm-bootloader` (FWBL),
    // which sees erased manifest and installs PVAPP004 `lcm-app` v1 cleanly!
    let mut recover = EmuConfig::cold_boot();
    recover.reset_csr = rcc::CSR_SFTRSTF;
    recover.hold_ms = 0;
    recover.allow_flash_writes = true;
    recover.sender_image = Some(app_v1);
    let booted = run_unicorn(&migrated.flash, recover);
    assert_app_running_cleanly(&booted);
    assert_eq!(booted.confirms, vec![1, 1, 1]);
    println!(
        "[migration] migrated 16 pages, retired page 127 and booted the app, erases={}, halfwords={}, stack={} B",
        migrated.erase_count,
        migrated.halfword_writes,
        migrated
            .bootloader_stack_bytes
            .max(migrated.app_stack_bytes)
    );
}

#[test]
fn slot_b_rejects_an_invalid_embedded_bootloader_before_touching_flash() {
    use lcm_protocol::update::{BL_HEADER_LEN, StagedUpdater};

    let bins = build_firmware();
    let mut updater = bins.updater.clone();
    let embedded = updater
        .windows(bins.bootloader.len())
        .position(|bytes| bytes == bins.bootloader)
        .expect("updater contains the sealed bootloader");
    updater[embedded + BL_HEADER_LEN] ^= 1;
    // Keep the outer image valid so the shim launches B and exercises its
    // independent validation of the embedded replacement.
    StagedUpdater::seal(&mut updater).unwrap();
    let updater = package_app(ImageVersion::try_new(99).unwrap(), &updater).unwrap();
    let flash = build_flash_image(&bins.shim, &[0xff; BL_SIZE], &updater);
    let result = run_unicorn(
        &flash,
        EmuConfig {
            wrpr: u32::MAX,
            allow_flash_writes: true,
            allow_slot_b_standalone: true,
            writable_flash_range: BL_BASE as u64..ROM + FLASH_SIZE as u64,
            ..EmuConfig::cold_boot()
        },
    );
    assert_eq!(result.stop_reason, Some(StopReason::PowerOff));
    assert_eq!(result.erase_count, 0);
    assert_eq!(result.halfword_writes, 0);
    assert_eq!(result.flash, flash);
}

#[test]
fn slot_b_exhausted_retry_parks_until_fresh_press() {
    let bins = build_firmware();
    let updater = package_app(ImageVersion::try_new(99).unwrap(), &bins.updater).unwrap();
    let flash = build_flash_image(&bins.shim, &[0xff; BL_SIZE], &updater);
    let failed_page = u8::try_from(SHIM_SIZE / PAGE_SIZE + 1).unwrap();
    let config = |reset_csr, fault, off_presses: &'static [Range<u32>]| EmuConfig {
        reset_csr,
        wrpr: u32::MAX,
        hold_ms: 0,
        allow_flash_writes: true,
        writable_flash_range: BL_BASE as u64..ROM + FLASH_SIZE as u64,
        allow_slot_b_standalone: true,
        stop_after_refloat_polls: None,
        always_fail_flash_page: fault,
        stop_on_iwdg_expire: fault.is_some(),
        off_presses,
        ..EmuConfig::cold_boot()
    };

    // A held button plus a short release cannot restart the failed update.
    let parked = run_unicorn(
        &flash,
        config(0, Some(failed_page), &[0..11, 60..115, 165..214]),
    );
    assert_eq!(parked.stop_reason, Some(StopReason::PowerOff));
    assert_eq!(parked.off_ms, OFF_OBSERVATION_MS);
    assert!(parked.power_off_iwdg_pets >= OFF_OBSERVATION_MS as usize);
    assert_eq!(parked.erase_count, 6, "three passes across two pages");
    assert_eq!(&parked.flash[..SHIM_SIZE], &flash[..SHIM_SIZE]);
    assert_eq!(&parked.flash[BOOTLOADER_SIZE..], &flash[BOOTLOADER_SIZE..]);
    assert!(parked.power_latched && parked.power_off_seen);

    // A stable release and fresh press authorize another attempt.
    let wake = run_unicorn(
        &flash,
        config(0, Some(failed_page), &[0..11, 60..115, 165..214, 215..265]),
    );
    assert_eq!(wake.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(wake.off_ms, 264);
    assert_eq!(wake.erase_count, parked.erase_count);
    assert_eq!(wake.flash, parked.flash);

    // The same Slot B still recovers when the fault clears after the wake.
    let recovered = run_unicorn(&wake.flash, config(rcc::CSR_SFTRSTF, None, &[]));
    assert_eq!(recovered.stop_reason, Some(StopReason::SysResetReq));
    assert_eq!(
        &recovered.flash[SHIM_SIZE..SHIM_SIZE + bins.bootloader.len()],
        bins.bootloader.as_slice()
    );
    assert_eq!(
        verify_app(recovered.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
        None
    );
}

#[test]
fn unicorn_legacy_shim_migrator_stops_after_retries_when_page_never_verifies() {
    const LEGACY_BL_SIZE: usize = 2_560;
    const LEGACY_APP_SLOT_SIZE: usize = 13_824;
    const FAILED_PAGE: u8 = 2;

    let migrator_slot = legacy_migrator_slot();
    let mut flash = [0xa5u8; FLASH_SIZE];
    flash[LEGACY_BL_SIZE..LEGACY_BL_SIZE + LEGACY_APP_SLOT_SIZE].copy_from_slice(migrator_slot);
    let mig_reset = u32::from_le_bytes(migrator_slot[4..8].try_into().unwrap());
    flash[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    flash[4..8].copy_from_slice(&mig_reset.to_le_bytes());

    let cfg = EmuConfig {
        wrpr: u32::MAX,
        allow_flash_writes: true,
        allow_slot_b_standalone: true,
        writable_flash_range: ROM..ROM + FLASH_SIZE as u64,
        stop_after_refloat_polls: None,
        iwdg_already_armed: true,
        legacy_handoff: true,
        stop_on_iwdg_expire: true,
        always_fail_flash_page: Some(FAILED_PAGE),
        max_insns: 10_000_000,
        ..EmuConfig::cold_boot()
    };
    let failed = run_unicorn(&flash, cfg);

    assert_eq!(failed.stop_reason, Some(StopReason::IwdgExpired));
    assert!(
        failed.power_latched,
        "PA2 should remain latched until watchdog reset"
    );
    assert_eq!(
        &failed.flash[FLASH_SIZE - PAGE_SIZE..],
        &[LEGACY_MANIFEST_FILL; PAGE_SIZE],
        "failed migration must not erase its PVAPP003 manifest"
    );
}

#[test]
fn wake_requires_stable_release_and_new_press_after_shutdown() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    // PC3 remains low at shutdown. A 49-tick release must not arm wake,
    // even with a long press after it. After 50 ticks released, reject a
    // 49-tick press and start the next press from scratch.
    for with_app in [true, false] {
        let mut rom = flash;
        if !with_app {
            rom[BOOTLOADER_SIZE..].fill(0xff);
        }
        for (presses, expected, elapsed) in [
            (
                &[0..11, 60..115, 165..214][..],
                StopReason::PowerOff,
                OFF_OBSERVATION_MS,
            ),
            (
                &[0..11, 60..115, 165..214, 215..265][..],
                StopReason::SysResetReq,
                264,
            ),
        ] {
            let cfg = EmuConfig {
                app_clicks: &[
                    4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
                    25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35,
                ],
                stop_after_refloat_polls: Some(40),
                off_presses: presses,
                ..EmuConfig::cold_boot()
            };
            let res = run_unicorn(&rom, cfg);
            assert_eq!(res.app_entered, with_app);
            assert!(res.power_off_seen);
            assert_eq!(
                res.stop_reason,
                Some(expected),
                "app={with_app}, presses={presses:?}"
            );
            assert_eq!(res.off_ms, elapsed);
            assert!(res.power_off_iwdg_pets >= elapsed as usize);
            assert_eq!((res.erase_count, res.halfword_writes), (0, 0));
        }
    }
}

#[test]
fn delayed_uart_replies_defer_adc_without_losing_samples() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    // Reply to the 76 ms poll after the 100 ms ADC deadline, before RX timeout.
    let res = run_unicorn(
        &flash,
        EmuConfig {
            app_reply_delay_ms: 25,
            ..EmuConfig::cold_boot()
        },
    );
    assert_app_running_cleanly(&res);
    assert_eq!(res.adc_reads, 7 * 3);
}

#[test]
fn bootloader_rejects_each_corrupted_response_header_version_terminator_and_crc() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(0x1234_5678).unwrap(), &bins.app)
        .expect("package versioned app");
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let mut manifest_crc_input = Vec::with_capacity(APP_BODY_SIZE + 24);
    manifest_crc_input.extend_from_slice(&image[APP_BODY_SIZE..APP_BODY_SIZE + 24]);
    manifest_crc_input.extend_from_slice(&image[..APP_BODY_SIZE]);
    assert_eq!(
        vesc_protocol::crc16(&manifest_crc_input),
        u16::from_be_bytes(image[APP_SLOT_SIZE - 2..].try_into().unwrap()),
        "the reference CRC over manifest fields followed by the full body must match the package"
    );

    // Response bytes 0..=8 are framing/header/page; 9..=12 are version,
    // 141..=142 are CRC, and 143 is the terminator. Mutate one byte after the
    // independent host Sender sealed the response, then require full install.
    for offset in [
        141usize, 142, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 143,
    ] {
        let mut cfg = EmuConfig::cold_boot();
        cfg.reset_csr = rcc::CSR_SFTRSTF;
        cfg.hold_ms = 0;
        cfg.allow_flash_writes = true;
        cfg.sender_image = Some(image);
        cfg.corrupt_first_response = Some((offset, 1));
        cfg.sram_fill = 0xa5;
        let res = run_unicorn(&flash, cfg);
        assert_app_running_cleanly(&res);
        for request in &res.recovery_request_frames {
            assert_eq!(
                vesc_protocol::crc16(&request[2..15]),
                0,
                "bootloader request frame CRC must match the independent protocol reference"
            );
        }
        let response = res.first_response.expect("captured Sender response");
        assert_eq!(
            vesc_protocol::crc16(&response[2..143]),
            0,
            "response frame CRC span must match the independent protocol reference"
        );
        assert_eq!(res.confirms, vec![0x1234_5678; 3], "offset {offset}");
        assert_eq!(
            res.recovery_requests,
            usize::from(BODY_PAGES) + 2,
            "the corrupted first reply must be retried before all page requests; offset {offset}"
        );
        assert_eq!(
            verify_app(res.flash[BOOTLOADER_SIZE..].try_into().unwrap()),
            Some(ImageVersion::try_new(0x1234_5678).unwrap()),
            "page data/version offsets or response validation failed at byte {offset}"
        );
        assert_eq!(
            &res.flash[BOOTLOADER_SIZE..],
            image.as_slice(),
            "the padded/aligned RX view must install every manifest and page byte at offset {offset}"
        );
    }
}

#[test]
fn bootloader_invalidates_manifest_without_programming_even_with_dirty_sram() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(7).unwrap(), &bins.app).expect("package app");
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let mut cfg = EmuConfig::cold_boot();
    cfg.reset_csr = rcc::CSR_SFTRSTF;
    cfg.hold_ms = 0;
    cfg.allow_flash_writes = true;
    cfg.sender_image = Some(image);
    cfg.sram_fill = 0xa5;
    // Cut on the first body erase, after invalidation and its readback.
    cfg.cut = Some(FlashCut::Erase { replace: 1 });
    let res = run_unicorn(&flash, cfg);
    assert_eq!(res.stop_reason, Some(StopReason::PowerCut));
    assert!(res.cut_hit);
    assert_eq!(res.halfword_writes, 0);
    assert_eq!(
        &res.flash[BOOTLOADER_SIZE + APP_BODY_SIZE..],
        &[0xff; PAGE_SIZE]
    );
}

#[test]
fn incomplete_manifest_erase_stops_before_the_first_body_page() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(7).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let result = run_unicorn(
        &flash,
        EmuConfig {
            reset_csr: rcc::CSR_SFTRSTF,
            hold_ms: 0,
            allow_flash_writes: true,
            sender_image: Some(image),
            incomplete_erase_page: Some(u8::try_from(FLASH_SIZE / PAGE_SIZE - 1).unwrap()),
            ..EmuConfig::cold_boot()
        },
    );
    assert_eq!(result.stop_reason, Some(StopReason::PowerOff));
    assert_eq!(result.erase_count, 1);
    assert_eq!(result.halfword_writes, 0);
    assert_eq!(result.recovery_requests, 1);
    assert!(!result.flash_unlocked);
    assert!(!result.app_entered);
    assert!(result.confirms.is_empty());
    let manifest = FLASH_SIZE - PAGE_SIZE;
    assert_eq!(result.flash[..manifest], flash[..manifest]);
    assert_eq!(result.flash.last(), Some(&0xfe));
}

#[test]
fn bootloader_keeps_the_installed_app_when_manifest_offers_are_invalid() {
    let bins = build_firmware();
    let installed = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let offered = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &installed);
    let result = run_unicorn(
        &flash,
        EmuConfig {
            reset_csr: rcc::CSR_SFTRSTF,
            hold_ms: 0,
            sender_image: Some(offered),
            allow_flash_writes: true,
            invalid_manifest_offer: Some(InvalidManifestOffer::CorruptMarker),
            ..EmuConfig::cold_boot()
        },
    );

    assert_app_running_cleanly(&result);
    assert_eq!(result.recovery_pages, [MANIFEST_PAGE_INDEX; 20]);
    assert_eq!(result.erase_count, 0);
    assert_eq!(result.flash, flash);
}

#[test]
fn bootloader_rejects_impossible_manifest_entries_before_body_requests_or_erases() {
    let bins = build_firmware();
    let installed = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let offered = package_app(ImageVersion::try_new(2).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &installed);

    for invalid_manifest_offer in [
        InvalidManifestOffer::EvenEntry,
        InvalidManifestOffer::OutOfRangeEntry,
    ] {
        let result = run_unicorn(
            &flash,
            EmuConfig {
                reset_csr: rcc::CSR_SFTRSTF,
                hold_ms: 0,
                sender_image: Some(offered),
                allow_flash_writes: true,
                wrpr: u32::MAX,
                invalid_manifest_offer: Some(invalid_manifest_offer),
                ..EmuConfig::cold_boot()
            },
        );

        assert_eq!(result.erase_count, 0, "{invalid_manifest_offer:?}");
        assert_app_running_cleanly(&result);
        assert_eq!(result.recovery_pages, [MANIFEST_PAGE_INDEX; 20]);
        assert_eq!(result.flash, flash);
    }
}

#[test]
fn bootloader_resynchronizes_after_a_line_error_without_resending_the_request() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(9).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let result = run_unicorn(
        &flash,
        EmuConfig {
            reset_csr: rcc::CSR_SFTRSTF,
            hold_ms: 0,
            sender_image: Some(image),
            allow_flash_writes: true,
            first_response_line_error: Some(8),
            ..EmuConfig::cold_boot()
        },
    );

    assert_app_running_cleanly(&result);
    let expected_pages = std::iter::once(MANIFEST_PAGE_INDEX)
        .chain(0..BODY_PAGES)
        .collect::<Vec<_>>();
    assert_eq!(result.recovery_pages, expected_pages);
    assert_eq!(result.confirms, [9; 3]);
}

#[test]
fn bootloader_uart_retries_pending_byte_until_the_transmit_budget_expires() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(9).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let config = |stall| EmuConfig {
        reset_csr: rcc::CSR_SFTRSTF,
        hold_ms: 0,
        allow_flash_writes: true,
        sender_image: Some(image),
        boot_tx_stall_ms: Some(stall),
        ..EmuConfig::cold_boot()
    };

    let recovered = run_unicorn(&flash, config(3));
    assert_app_running_cleanly(&recovered);
    assert_eq!(recovered.recovery_pages.first(), Some(&MANIFEST_PAGE_INDEX));
    assert_eq!(recovered.confirms, vec![9; 3]);

    let timed_out = run_unicorn(&flash, config(25));
    assert_eq!(timed_out.stop_reason, Some(StopReason::PowerOff));
    assert_eq!(timed_out.recovery_requests, 0);
    assert_eq!(timed_out.erase_count, 0);
}

#[test]
fn bootloader_requests_every_real_page_then_confirms_and_waits() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(9).unwrap(), &bins.app).expect("package app");
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let mut cfg = EmuConfig::cold_boot();
    cfg.reset_csr = rcc::CSR_SFTRSTF;
    cfg.hold_ms = 0;
    cfg.allow_flash_writes = true;
    cfg.sender_image = Some(image);
    let res = run_unicorn(&flash, cfg);

    assert_app_running_cleanly(&res);
    let expected_pages = std::iter::once(MANIFEST_PAGE_INDEX)
        .chain(0..BODY_PAGES)
        .collect::<Vec<_>>();
    assert_eq!(res.recovery_pages, expected_pages);
    assert_eq!(res.confirms, vec![9; 3]);
    assert!(
        res.bootloader_stack_bytes <= 384,
        "recovery used {} bytes of stack",
        res.bootloader_stack_bytes
    );
    assert_eq!(res.confirm_ms.len(), 3);
    for pair in res.confirm_ms.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            (10..50).contains(&gap),
            "done-page confirmation gap must be 10–49 ms, observed {gap} ms"
        );
    }
    assert_eq!(res.recovery_requests, usize::from(BODY_PAGES) + 1);
}

#[test]
fn bootloader_packed_register_table_leaves_swd_configuration_intact() {
    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(10).unwrap(), &bins.app).expect("package app");
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &[0xff; APP_SLOT_SIZE]);
    let mut cfg = EmuConfig::cold_boot();
    cfg.reset_csr = rcc::CSR_SFTRSTF;
    cfg.hold_ms = 0;
    cfg.allow_flash_writes = true;
    cfg.sender_image = Some(image);
    let res = run_unicorn(&flash, cfg);

    assert_app_running_cleanly(&res);
    assert_eq!(res.boot_rcc_ahbenr, 0x001e_0000);
    assert_eq!(res.boot_rcc_apb2enr, 0x0000_4000);
    assert_eq!(
        res.boot_gpio_config,
        std::collections::HashMap::from([
            (u64::from(GPIOA_BASE + GPIO_MODER), 0x2800_ff54),
            (u64::from(GPIOB_BASE + GPIO_MODER), 0x0000_0a00),
            (u64::from(GPIOB_BASE + GPIO_AFRL), 0x0003_0000),
            (u64::from(GPIOC_BASE + GPIO_MODER), 0x0000_5300),
            (u64::from(GPIOC_BASE + GPIO_PUPDR), 0x0000_0040),
            (u64::from(GPIOD_BASE + GPIO_MODER), 0x0000_29f8),
            (u64::from(GPIOD_BASE + GPIO_OTYPER), 0x0000_0040),
            (u64::from(GPIOD_BASE + GPIO_OSPEEDR), 0x0000_0100),
            (u64::from(GPIOD_BASE + GPIO_AFRL), 0x0100_0010),
        ]),
        "the packed startup table must produce expected register values, preserving reset SWD fields"
    );
}
