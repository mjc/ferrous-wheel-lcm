//! Cortex-M0 hardware emulation tests for the linked LCM loader and app binaries.
//!
//! Runs the real `thumbv6m-none-eabi` binaries (`lcm-loader.bin`, `lcm-a.bin`,
//! `lcm-b.bin`) on Unicorn's ARM Cortex-M0 CPU model with simulated HK32F030M
//! flash, SysTick, UART, GPIO (`GPIOx_LCKR`), and `IWDG`/`RCC_CSR` peripherals.
#![cfg(not(target_os = "none"))]
#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, VecDeque},
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use hk32f030m::memory::{EEPROM_END, EEPROM_START, FLASH_BASE, FLASH_SIZE, INITIAL_MSP, SRAM_BASE};
use hk32f030m::regs::{
    FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, FLASH_CTRL_END, FLASH_OPTKEYR, GPIO_AFRH, GPIO_AFRL,
    GPIO_BASE, GPIO_BRR, GPIO_BSRR, GPIO_IDR, GPIO_LCKR, GPIO_MODER, GPIO_ODR, GPIO_OSPEEDR,
    GPIO_OTYPER, GPIO_PUPDR, GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, HK32_SWD_MODER_AF,
    IWDG_BASE, IWDG_KEY_RELOAD, IWDG_KEY_START, IWDG_KEY_UNLOCK, IWDG_SR_ADDR, LOADER_PROTECTED,
    RCC_BASE, RCC_END, SWD_MODER_AF, TIM1_BASE, USART1_BASE, flash, iwdg, rcc, swd_1bit_mask,
    swd_2bit_mask, swd_afrh_mask, swd_afrl_mask, tim1, usart1,
};
use lcm_protocol::recovery::{
    APP_ID_FRAME_PREFIX, APP_ID_QUERY_FRAME, APP_ID_REPLY_LEN, AppIdentity, BOOT_PREF_ADDR,
    BOOT_PREF_LEN, BOOT_PREF_OFFSET, BOOT_SLOT_ACK_LEN, BOOT_SLOT_FRAME_PREFIX, BootSlotAck,
    BootSlotSet, BootSlotStatus, CONFIRM_LEN, DONE_PAGE_INDEX, FRAME_PREFIX, ImageVersion,
    KEY_OFFSET, Key, LOADER_SIZE, ProvisionedKey, REQUEST_LEN, SLOT_SIZE, SendStep, Sender, SlotId,
    Slots, decode_app_id_reply, decode_boot_pref, decode_boot_slot_ack, encode_boot_pref,
    package_slot,
};
use unicorn_engine::{
    RegisterARM, Unicorn,
    unicorn_const::{Arch, ArmCpuModel, HookType, Mode, Prot},
};
use vesc_protocol::{SHORT_FRAME_OVERHEAD, seal_short_frame};

const ROM: u64 = FLASH_BASE as u64;
const EEPROM: u64 = EEPROM_START as u64;
const EEPROM_BYTES: usize = (EEPROM_END - EEPROM_START) as usize;
const RAM: u64 = SRAM_BASE as u64;
const IWDG: u64 = IWDG_BASE as u64;
const RCC_CR: u64 = (RCC_BASE + rcc::CR) as u64;
const RCC_CSR: u64 = (RCC_BASE + rcc::CSR) as u64;
const FLASH: u64 = FLASH_CTRL_BASE as u64;
const FLASH_ECR: u64 = FLASH + flash::ECR as u64;
const UART: u64 = USART1_BASE as u64;
const GPIO: u64 = GPIO_BASE as u64;
const TIM1: u64 = TIM1_BASE as u64;
const TICK: u64 = 0xe000_e010;
const TICK_RVR: u64 = 0xe000_e014;
const OPT_BYTES_START: u64 = 0x1fff_f800;
const OPT_BYTES_END: u64 = 0x1fff_f818;
const USART_ISR_ORE: u32 = 1 << 3;
const IWDG_SIM_RELOAD_TICKS: u32 = 3000;
const PC5_BIT: u32 = 1 << 5;
const PC6_BIT: u32 = 1 << 6;
const PC7_BIT: u32 = 1 << 7;
const HEADLIGHT_DIR_MASK: u32 = PC6_BIT | PC7_BIT;

const TEST_KEY: Key = [0x42; 32];

fn vesc_packet(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; payload.len() + SHORT_FRAME_OVERHEAD];
    out[2..2 + payload.len()].copy_from_slice(payload);
    assert!(seal_short_frame(&mut out));
    out
}

fn resolve_cargo_target_dir(workspace_root: &Path, cargo_target_dir: Option<&OsStr>) -> PathBuf {
    match cargo_target_dir {
        Some(dir) if !dir.is_empty() => {
            let path = PathBuf::from(dir);
            if path.is_absolute() {
                path
            } else {
                workspace_root.join(path)
            }
        }
        _ => workspace_root.join("target"),
    }
}

/// Build `lcm-loader`, `lcm-a`, and `lcm-b` with `xtask lcm`'s exact compiler
/// flags so emulator runs never silently validate stale or differently-inlined
/// binaries. Set `LCM_EMU_BIN_DIR` to test a specific prebuilt directory.
fn load_or_build_binaries() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    static BIN_CACHE: OnceLock<(Vec<u8>, Vec<u8>, Vec<u8>)> = OnceLock::new();
    BIN_CACHE
        .get_or_init(|| {
            if let Some(explicit) = env::var_os("LCM_EMU_BIN_DIR") {
                let dir = PathBuf::from(explicit);
                return try_read_bins(&dir).unwrap_or_else(|| {
                    panic!(
                        "LCM_EMU_BIN_DIR={} is missing lcm-loader.bin, lcm-a.bin, or lcm-b.bin",
                        dir.display()
                    )
                });
            }

            let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
            let workspace_root = manifest_dir
                .parent()
                .and_then(Path::parent)
                .expect("workspace root");

            // Build inside a dedicated subdirectory of the active Cargo target
            // directory (honoring `CARGO_TARGET_DIR` for read-only Nix sandboxes)
            // so parallel `cargo test` runs never contend on the outer Cargo lock.
            let cache_target = resolve_cargo_target_dir(
                workspace_root,
                env::var_os("CARGO_TARGET_DIR").as_deref(),
            )
            .join("lcm-emu-cache");
            for name in ["lcm-loader", "lcm-a", "lcm-b"] {
                let status = Command::new("cargo")
                    .current_dir(workspace_root)
                    .args([
                        "rustc",
                        "--locked",
                        "-p",
                        "lcm-fw",
                        "--target",
                        "thumbv6m-none-eabi",
                        "--release",
                        "--no-default-features",
                        "--features",
                        "pintv",
                        "--bin",
                        name,
                        "--target-dir",
                    ])
                    .arg(&cache_target)
                    .args(["--", "-Cllvm-args=-inline-threshold=40"])
                    .status()
                    .expect("run cargo rustc for lcm-fw");
                assert!(status.success(), "cargo rustc lcm-fw ({name}) failed");
            }

            let release_dir = cache_target.join("thumbv6m-none-eabi/release");
            for name in ["lcm-loader", "lcm-a", "lcm-b"] {
                let elf = release_dir.join(name);
                let bin = release_dir.join(format!("{name}.bin"));
                let status = Command::new("arm-none-eabi-objcopy")
                    .args(["-O", "binary"])
                    .arg(&elf)
                    .arg(&bin)
                    .status()
                    .expect("run arm-none-eabi-objcopy");
                assert!(status.success(), "arm-none-eabi-objcopy failed for {name}");
            }

            try_read_bins(&release_dir).expect("built lcm binaries should exist")
        })
        .clone()
}

fn try_read_bins(dir: &Path) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let loader = fs::read(dir.join("lcm-loader.bin")).ok()?;
    let a = fs::read(dir.join("lcm-a.bin")).ok()?;
    let b = fs::read(dir.join("lcm-b.bin")).ok()?;
    Some((loader, a, b))
}

fn test_key() -> ProvisionedKey {
    ProvisionedKey::try_new(TEST_KEY).expect("TEST_KEY is provisioned")
}

fn pkg(slot: SlotId, version: u32, app: &[u8]) -> [u8; SLOT_SIZE] {
    package_slot(
        &test_key(),
        slot,
        ImageVersion::try_new(version).expect("non-zero version"),
        app,
    )
    .expect("package slot")
}

fn build_factory_image(loader: &[u8], version: u32, app_a: &[u8]) -> [u8; FLASH_SIZE] {
    let slot_a = pkg(SlotId::A, version, app_a);
    let mut flash = [0xffu8; FLASH_SIZE];
    flash[..loader.len()].copy_from_slice(loader);
    flash[KEY_OFFSET..LOADER_SIZE].copy_from_slice(&TEST_KEY);
    flash[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE].copy_from_slice(&slot_a);
    flash
}

struct RunConfig<'a> {
    expected_slot: u8,
    update_images: Option<&'a Slots>,
    cut_at_halfword: Option<usize>,
    protected: bool,
    iwdg_reset: bool,
    hold_ms: Option<u32>,
    expect_iwdg: bool,
    uart_fault_trace: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopReason {
    HoldAfterPowerOff,
    TxeStallDeadline,
}

#[derive(Default)]
struct FaultInjection {
    lckr_fail_port: Option<u32>,
    flash_cr_after_unlock: u32,
    flash_sr_sticky: u32,
    expect_lock_abort: bool,
    hold_after_power_off_ticks: Option<u32>,
    ignore_power_off_iwdg_pets: bool,
    txe_stall_immediate: bool,
    txe_stall_at_poll: Option<usize>,
    stop_after_ticks: Option<u32>,
    eeprom_init: Option<[u8; EEPROM_BYTES]>,
    eeprom_erased_byte: Option<u8>,
    boot_slot_reqs: Vec<BootSlotSet>,
    eeprom_fail_write: bool,
    eeprom_fail_erase: bool,
    eeprom_cut_after_erases: Option<usize>,
    eeprom_cut_after_writes: Option<usize>,
    query_app_id_at_poll: Option<usize>,
}

struct EmuState {
    expected_slot: u8,
    allow_recovery_writes: bool,
    cut_at_halfword: Option<usize>,
    held_ticks: u32,
    ticks: u32,
    polls: usize,
    writes: usize,
    confirms: usize,
    min_sp: u64,
    app_min_sp: u64,
    iwdg_enabled: bool,
    iwdg_unlocked: bool,
    iwdg_prescaler: Option<u32>,
    iwdg_reload: Option<u32>,
    iwdg_sr_busy_reads: u8,
    iwdg_sr_cleared_seen: bool,
    iwdg_initial_reload_seen: bool,
    iwdg_ticks_remaining: u32,
    iwdg_pets: usize,
    iwdg_pets_at_txe_stall: Option<usize>,
    power_off_tick: Option<u32>,
    power_off_insn_count: u32,
    power_off_iwdg_pets: usize,
    hold_after_power_off_ticks: Option<u32>,
    ignore_power_off_iwdg_pets: bool,
    stop_reason: Option<StopReason>,
    csr_cleared: bool,
    on: bool,
    off: bool,
    leds: Vec<u64>,
    tx: Vec<u8>,
    rdr: Option<u8>,
    rx: VecDeque<u8>,
    lckr: HashMap<u64, Vec<u32>>,
    lckr_reads: HashMap<u64, usize>,
    lckr_fail_addr: Option<u64>,
    flash_sr: u32,
    flash_cr_after_unlock: u32,
    flash_key1_seen: bool,
    flash_unlocked: bool,
    flash_relocks_after_unlock: usize,
    flash_sr_clears_before_unlock: usize,
    flash_ecr: u32,
    eeprom_erases: usize,
    eeprom_writes: usize,
    eeprom_erased_byte: u8,
    eeprom_revert: Option<(u64, u8)>,
    eeprom_fail_write: bool,
    eeprom_fail_erase: bool,
    eeprom_cut_after_erases: Option<usize>,
    eeprom_cut_after_writes: Option<usize>,
    boot_slot_reqs: VecDeque<BootSlotSet>,
    boot_slot_acks: Vec<BootSlotAck>,
    query_app_id_at_poll: Option<usize>,
    app_id_replies: Vec<AppIdentity>,
    gpioc_set_masks: Vec<u32>,
    pc5_reset_seen: bool,
    pc5_output_verified: bool,
    headlight_cleared: bool,
    headlight_enables: usize,
    uart_fault_trace: bool,
    uart_txe_stalled: bool,
    txe_stall_at_poll: Option<usize>,
    txe_stall_start_tick: Option<u32>,
    stop_after_ticks: Option<u32>,
    uart_pending_errors: u32,
    uart_errors_injected: usize,
    uart_icr_clears: usize,
    truncated_frames_injected: usize,
    late_ore_injected: bool,
    poll2_reply_consumed_before_poll3: bool,
    poll2_ccr2_33_observed: bool,
    poll5_started_clean_after_late_ore: bool,
    maintenance_previous_seen: Option<u32>,
    maintenance_ignored_polls: usize,
    app_entered: bool,
    shutdown_poll_target: usize,
    update_slots: Option<Slots>,
    sender: Sender,
    sender_confirmed: bool,
    violation: Option<String>,
}

impl EmuState {
    fn queue_rx_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.rdr.is_none() {
                self.rdr = Some(b);
            } else {
                self.rx.push_back(b);
            }
        }
    }

    fn deliver_byte_overrun(&mut self, byte: u8) {
        if self.rdr.is_none() {
            self.rdr = Some(byte);
        } else {
            self.uart_pending_errors |= USART_ISR_ORE;
            self.uart_errors_injected += 1;
        }
    }
}

fn fail_hook(uc: &mut Unicorn<'_, EmuState>, msg: String) -> bool {
    let st = uc.get_data_mut();
    if st.violation.is_none() {
        st.violation = Some(msg);
    }
    let _ = uc.emu_stop();
    false
}

fn gpio_port_for_addr(addr: u64) -> Option<u32> {
    let addr32 = u32::try_from(addr).ok()?;
    for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
        if (port..port + 0x400).contains(&addr32) {
            return Some(port);
        }
    }
    None
}

fn expected_swd_moder(port: u32) -> u32 {
    match port {
        GPIOA_BASE => SWD_MODER_AF,
        GPIOB_BASE | GPIOD_BASE => HK32_SWD_MODER_AF,
        _ => 0,
    }
}

fn put_u32(uc: &mut Unicorn<'_, EmuState>, addr: u64, value: u32) {
    uc.mem_write(addr, &value.to_le_bytes())
        .expect("write simulated register");
}

fn read_u32(uc: &Unicorn<'_, EmuState>, addr: u64) -> u32 {
    let mut buf = [0u8; 4];
    uc.mem_read(addr, &mut buf)
        .expect("read simulated register");
    u32::from_le_bytes(buf)
}

struct RunOutcome {
    ticks: u32,
    polls: usize,
    writes: usize,
    iwdg_pets: usize,
    iwdg_pets_at_txe_stall: Option<usize>,
    power_off_tick: Option<u32>,
    power_off_iwdg_pets: usize,
    stop_reason: Option<StopReason>,
    flash_unlocked: bool,
    flash_relocks_after_unlock: usize,
    flash_sr_clears_before_unlock: usize,
    maintenance_previous_seen: Option<u32>,
    maintenance_ignored_polls: usize,
    app_entered: bool,
    eeprom_out: [u8; EEPROM_BYTES],
    eeprom_erases: usize,
    eeprom_writes: usize,
    flash_ecr: u32,
    boot_slot_acks: Vec<BootSlotAck>,
    app_id_replies: Vec<AppIdentity>,
    violation: Option<String>,
}

fn advance_sim_tick(uc: &mut Unicorn<'_, EmuState>, countflag: bool) -> bool {
    let st = uc.get_data_mut();
    st.ticks += 1;
    if countflag && st.iwdg_enabled {
        if st.iwdg_ticks_remaining == 0 {
            return fail_hook(uc, "IWDG counter expired (warm reset triggered)".to_owned());
        }
        st.iwdg_ticks_remaining -= 1;
    }
    let st = uc.get_data_mut();
    if let (Some(off_tick), Some(extra)) = (st.power_off_tick, st.hold_after_power_off_ticks)
        && st.ticks >= off_tick + extra
    {
        st.stop_reason = Some(StopReason::HoldAfterPowerOff);
        let _ = uc.emu_stop();
    } else if let (Some(stall_tick), Some(limit)) = (st.txe_stall_start_tick, st.stop_after_ticks)
        && st.ticks >= stall_tick + limit
    {
        st.stop_reason = Some(StopReason::TxeStallDeadline);
        let _ = uc.emu_stop();
    }
    true
}

fn assert_watchdog_contract(st: &EmuState, expect_iwdg: bool) {
    assert_eq!(st.iwdg_enabled, expect_iwdg, "unexpected IWDG arming state");
    if expect_iwdg {
        assert_eq!(st.iwdg_prescaler, Some(6));
        assert_eq!(st.iwdg_reload, Some(1335));
        assert!(st.iwdg_sr_cleared_seen);
        assert!(st.iwdg_initial_reload_seen);
    }
}

fn run_emulation(flash_in: &[u8; FLASH_SIZE], cfg: RunConfig<'_>) -> [u8; FLASH_SIZE] {
    run_emulation_inner(flash_in, cfg, FaultInjection::default()).1
}

fn run_emulation_inner(
    flash_in: &[u8; FLASH_SIZE],
    cfg: RunConfig<'_>,
    faults: FaultInjection,
) -> (RunOutcome, [u8; FLASH_SIZE]) {
    let sp = u32::from_le_bytes(flash_in[0..4].try_into().unwrap());
    let pc = u32::from_le_bytes(flash_in[4..8].try_into().unwrap());
    assert_eq!(sp, INITIAL_MSP);

    let held_ticks = cfg
        .hold_ms
        .unwrap_or(if cfg.update_images.is_some() { 4000 } else { 1 });

    let mut lckr = HashMap::new();
    for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
        lckr.insert(u64::from(port + GPIO_LCKR), Vec::new());
    }

    let shutdown_poll_target = if faults.expect_lock_abort { 0 } else { 56 };
    let state = EmuState {
        expected_slot: cfg.expected_slot,
        allow_recovery_writes: cfg.update_images.is_some() && cfg.protected,
        cut_at_halfword: cfg.cut_at_halfword,
        held_ticks,
        ticks: 0,
        polls: 0,
        writes: 0,
        confirms: 0,
        min_sp: u64::from(sp),
        app_min_sp: u64::from(sp),
        iwdg_enabled: false,
        iwdg_unlocked: false,
        iwdg_prescaler: None,
        iwdg_reload: None,
        iwdg_sr_busy_reads: 0,
        iwdg_sr_cleared_seen: false,
        iwdg_initial_reload_seen: false,
        iwdg_ticks_remaining: IWDG_SIM_RELOAD_TICKS,
        iwdg_pets: 0,
        iwdg_pets_at_txe_stall: None,
        power_off_tick: None,
        power_off_insn_count: 0,
        power_off_iwdg_pets: 0,
        hold_after_power_off_ticks: faults.hold_after_power_off_ticks,
        ignore_power_off_iwdg_pets: faults.ignore_power_off_iwdg_pets,
        stop_reason: None,
        csr_cleared: false,
        on: false,
        off: false,
        leds: Vec::new(),
        tx: Vec::new(),
        rdr: None,
        rx: VecDeque::new(),
        lckr,
        lckr_reads: HashMap::new(),
        lckr_fail_addr: faults
            .lckr_fail_port
            .map(|port| u64::from(port + GPIO_LCKR)),
        flash_sr: faults.flash_sr_sticky,
        flash_cr_after_unlock: faults.flash_cr_after_unlock,
        flash_key1_seen: false,
        flash_unlocked: false,
        flash_relocks_after_unlock: 0,
        flash_sr_clears_before_unlock: 0,
        flash_ecr: 0,
        eeprom_erases: 0,
        eeprom_writes: 0,
        eeprom_erased_byte: faults.eeprom_erased_byte.unwrap_or(0xff),
        eeprom_revert: None,
        eeprom_fail_write: faults.eeprom_fail_write,
        eeprom_fail_erase: faults.eeprom_fail_erase,
        eeprom_cut_after_erases: faults.eeprom_cut_after_erases,
        eeprom_cut_after_writes: faults.eeprom_cut_after_writes,
        boot_slot_reqs: faults.boot_slot_reqs.into(),
        boot_slot_acks: Vec::new(),
        query_app_id_at_poll: faults.query_app_id_at_poll,
        app_id_replies: Vec::new(),
        gpioc_set_masks: Vec::new(),
        pc5_reset_seen: false,
        pc5_output_verified: false,
        headlight_cleared: false,
        headlight_enables: 0,
        uart_fault_trace: cfg.uart_fault_trace,
        uart_txe_stalled: faults.txe_stall_immediate,
        txe_stall_at_poll: faults.txe_stall_at_poll,
        txe_stall_start_tick: faults.txe_stall_immediate.then_some(0),
        stop_after_ticks: faults.stop_after_ticks,
        uart_pending_errors: 0,
        uart_errors_injected: 0,
        uart_icr_clears: 0,
        truncated_frames_injected: 0,
        late_ore_injected: false,
        poll2_reply_consumed_before_poll3: false,
        poll2_ccr2_33_observed: false,
        poll5_started_clean_after_late_ore: false,
        maintenance_previous_seen: None,
        maintenance_ignored_polls: 0,
        app_entered: false,
        shutdown_poll_target,
        update_slots: cfg.update_images.copied(),
        sender: Sender::default(),
        sender_confirmed: false,
        violation: None,
    };

    let mut cpu =
        Unicorn::new_with_data(Arch::ARM, Mode::MCLASS | Mode::THUMB, state).expect("init unicorn");
    cpu.ctl_set_cpu_model(ArmCpuModel::CORTEX_M0 as i32)
        .expect("set Cortex-M0 model");

    for (start, size) in [
        (ROM, 16_384u64),
        (EEPROM, 4_096),
        (RAM, 4_096),
        (0x1fff_f000, 4_096),
        (0x4000_3000, 4_096),
        (0x4001_2000, 8_192),
        (0x4002_1000, 8_192),
        (GPIO, 4_096),
        (0xe000_e000, 4_096),
    ] {
        cpu.mem_map(start, size, Prot::ALL).expect("map region");
    }

    let eeprom_seed = faults.eeprom_init.unwrap_or([0xaau8; EEPROM_BYTES]);
    cpu.mem_write(EEPROM, &eeprom_seed)
        .expect("seed simulated EEPROM");
    cpu.mem_write(ROM, flash_in).expect("load flash image");
    cpu.reg_write(RegisterARM::SP, u64::from(sp))
        .expect("init SP");

    put_u32(&mut cpu, RCC_CR, 3);
    if cfg.iwdg_reset {
        put_u32(&mut cpu, RCC_CSR, rcc::CSR_IWDGRSTF);
    }
    put_u32(
        &mut cpu,
        FLASH + u64::from(flash::WRPR),
        if cfg.protected {
            LOADER_PROTECTED
        } else {
            u32::MAX
        },
    );
    // Seed hardware reset SWD alternate-function MODER bits so every write is verified.
    put_u32(&mut cpu, u64::from(GPIOA_BASE + GPIO_MODER), SWD_MODER_AF);
    put_u32(
        &mut cpu,
        u64::from(GPIOB_BASE + GPIO_MODER),
        HK32_SWD_MODER_AF,
    );
    put_u32(
        &mut cpu,
        u64::from(GPIOD_BASE + GPIO_MODER),
        HK32_SWD_MODER_AF,
    );

    cpu.add_mem_hook(
        HookType::MEM_READ,
        OPT_BYTES_START,
        OPT_BYTES_END - 1,
        |uc, _mem_type, addr, _size, _value| {
            fail_hook(uc, format!("forbidden Option Byte read at {addr:#x}"))
        },
    )
    .expect("add option-byte read hook");

    if faults.hold_after_power_off_ticks.is_some() {
        // Advance simulated time + IWDG countdown during power_off(), which pets
        // IWDG and executes `nop()` without polling SysTick.
        cpu.add_code_hook(ROM, ROM + 16_384, |uc, _addr, _size| {
            let st = uc.get_data_mut();
            if st.power_off_tick.is_some() {
                st.power_off_insn_count += 1;
                if st.power_off_insn_count.is_multiple_of(200) {
                    advance_sim_tick(uc, true);
                }
            }
        })
        .expect("add power_off code hook");
    }

    cpu.add_mem_hook(
        HookType::MEM_READ,
        0x4000_0000,
        0xe000_ffff,
        |uc, _mem_type, addr, _size, _value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            if let Some((revert_addr, byte)) = uc.get_data_mut().eeprom_revert.take() {
                uc.mem_write(revert_addr, &[byte])
                    .expect("restore failed EEPROM byte");
            }
            let st = uc.get_data_mut();
            if (ROM + 8192..ROM + 16_384).contains(&pc_now) {
                if st.iwdg_enabled && !st.iwdg_initial_reload_seen {
                    return fail_hook(
                        uc,
                        "IWDG armed without completing initial reload after SR clear".to_owned(),
                    );
                }
                st.app_entered = true;
            }
            if addr == TICK {
                let flag = if st.rdr.is_none() || st.uart_txe_stalled || st.ticks % 12 == 0 {
                    0x10005
                } else {
                    5
                };
                put_u32(uc, addr, flag);
                return advance_sim_tick(uc, flag & 0x10000 != 0);
            } else if addr == u64::from(GPIOC_BASE + GPIO_IDR) {
                let idr = if st.ticks < st.held_ticks || st.polls > 25 {
                    0
                } else {
                    8
                };
                put_u32(uc, addr, idr);
            } else if addr == UART + u64::from(usart1::ISR) {
                let tx_flags = if st.uart_txe_stalled {
                    0
                } else {
                    usart1::ISR_TXE | usart1::ISR_TC
                };
                let sr = tx_flags
                    | st.uart_pending_errors
                    | if st.rdr.is_some() {
                        usart1::ISR_RXNE
                    } else {
                        0
                    };
                put_u32(uc, addr, sr);
            } else if addr == UART + u64::from(usart1::RDR) {
                let byte = st.rdr.take().unwrap_or(0);
                if let Some(next) = st.rx.pop_front() {
                    st.rdr = Some(next);
                }
                // After poll 4 finishes draining its real reply, simulate a
                // late reply + ORE overrun arriving during delay_ms(51).
                if st.uart_fault_trace
                    && st.polls == 4
                    && !st.late_ore_injected
                    && st.rdr.is_none()
                    && st.rx.is_empty()
                {
                    st.deliver_byte_overrun(0xdd);
                    st.deliver_byte_overrun(0xee);
                    st.late_ore_injected = true;
                }
                put_u32(uc, addr, u32::from(byte));
            } else if addr == FLASH + u64::from(flash::SR) {
                let sr = st.flash_sr;
                put_u32(uc, addr, sr);
            } else if addr == FLASH + u64::from(flash::CR) {
                let cr = if st.flash_unlocked {
                    st.flash_cr_after_unlock
                } else {
                    flash::CR_LOCK
                };
                put_u32(uc, addr, cr);
            } else if addr == FLASH_ECR {
                let ecr = st.flash_ecr;
                put_u32(uc, addr, ecr);
            } else if addr == u64::from(IWDG_SR_ADDR) {
                let busy = st.iwdg_sr_busy_reads > 0;
                if busy {
                    st.iwdg_sr_busy_reads -= 1;
                    put_u32(uc, addr, iwdg::SR_PVU | iwdg::SR_RVU);
                } else {
                    if st.iwdg_prescaler.is_some() && st.iwdg_reload.is_some() {
                        st.iwdg_sr_cleared_seen = true;
                    }
                    put_u32(uc, addr, 0);
                }
            } else if let Some(seq) = st.lckr.get(&addr).cloned() {
                let count = st.lckr_reads.entry(addr).or_insert(0);
                *count += 1;
                let forced_fail = st.lckr_fail_addr == Some(addr);
                // STM32F0/HK32 hardware may return LCKK=0 on read 1 and LCKK=1 on read 2,
                // with reserved LCKR[15:8] remaining 0 per HK32F030M User Manual §8.3.8.
                let locked =
                    !forced_fail && *count >= 2 && seq == [0x0001_00ff, 0x0000_00ff, 0x0001_00ff];
                put_u32(uc, addr, if locked { 0x0001_00ff } else { 0 });
            }
            true
        },
    )
    .expect("add read hook");

    cpu.add_mem_hook(
        HookType::MEM_WRITE,
        0,
        u64::from(u32::MAX),
        |uc, _mem_type, addr, size, value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            let sp_now = uc.reg_read(RegisterARM::SP).expect("read SP");
            let val32 = value as u32;
            let in_app = (ROM + 8192..ROM + 16_384).contains(&pc_now);
            let expected = uc.get_data().expected_slot;
            let slot_start = ROM + 8192 + 4096 * u64::from(expected);
            let slot_end = slot_start + 4096;

            if (OPT_BYTES_START..OPT_BYTES_END).contains(&addr) {
                return fail_hook(uc, format!("forbidden Option Byte write at {addr:#x}"));
            }
            if addr == u64::from(FLASH_OPTKEYR) {
                return fail_hook(
                    uc,
                    format!("forbidden FLASH_OPTKEYR write val={val32:#x}"),
                );
            }
            if in_app {
                if (RCC_BASE..RCC_END).contains(&(addr as u32)) {
                    return fail_hook(
                        uc,
                        format!("app-side RCC write forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
                if (FLASH_CTRL_BASE..FLASH_CTRL_END).contains(&(addr as u32)) {
                    return fail_hook(
                        uc,
                        format!(
                            "app-side FLASH controller write forbidden: addr={addr:#x} val={val32:#x}"
                        ),
                    );
                }
                if addr == TICK || addr == TICK_RVR {
                    return fail_hook(
                        uc,
                        format!(
                            "app-side SysTick reinit forbidden: addr={addr:#x} val={val32:#x}"
                        ),
                    );
                }
                if addr == UART + u64::from(usart1::CR1) || addr == UART + u64::from(usart1::BRR) {
                    return fail_hook(
                        uc,
                        format!("app-side USART1 reinit forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
                if (TIM1..TIM1 + 0x400).contains(&addr) && addr != TIM1 + u64::from(tim1::CCR2) {
                    return fail_hook(
                        uc,
                        format!("app-side TIM1 reinit forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
            }

            if let Some(port) = gpio_port_for_addr(addr) {
                let offset = (addr as u32) - port;
                if offset == GPIO_ODR {
                    return fail_hook(
                        uc,
                        format!("GPIOx_ODR write forbidden: port={port:#x} val={val32:#x}"),
                    );
                }
                if in_app && offset != GPIO_BSRR && offset != GPIO_BRR {
                    return fail_hook(
                        uc,
                        format!(
                            "app-side GPIO config write forbidden: addr={addr:#x} val={val32:#x}"
                        ),
                    );
                }
                match offset {
                    GPIO_MODER => {
                        let mask = swd_2bit_mask(port);
                        if val32 & mask != expected_swd_moder(port) {
                            return fail_hook(
                                uc,
                                format!("SWD MODER field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOC_BASE {
                            let pc5_mode = (val32 >> 10) & 0b11;
                            if pc5_mode != 0 {
                                if !uc.get_data().pc5_reset_seen {
                                    return fail_hook(
                                        uc,
                                        format!(
                                            "PC5 configured as non-input ({pc5_mode}) before being reset LOW"
                                        ),
                                    );
                                }
                                if pc5_mode != 0b01 {
                                    return fail_hook(
                                        uc,
                                        format!(
                                            "PC5 configured to unexpected mode ({pc5_mode:#04b}); expected output (0b01)"
                                        ),
                                    );
                                }
                                uc.get_data_mut().pc5_output_verified = true;
                            }
                        }
                    }
                    GPIO_OSPEEDR | GPIO_PUPDR => {
                        if val32 & swd_2bit_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!(
                                    "SWD 2-bit field modified on port {port:#x} offset {offset:#x}: {val32:#x}"
                                ),
                            );
                        }
                    }
                    GPIO_OTYPER => {
                        if val32 & swd_1bit_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD OTYPER field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                    }
                    GPIO_AFRL => {
                        if val32 & swd_afrl_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD AFRL field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                    }
                    GPIO_AFRH => {
                        if val32 & swd_afrh_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD AFRH field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                    }
                    GPIO_BSRR => {
                        let set_mask = val32 & 0xffff;
                        let reset_mask = val32 >> 16;
                        if set_mask & swd_1bit_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD BSRR set modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if reset_mask & swd_1bit_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD BSRR reset modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOC_BASE {
                            if set_mask & PC5_BIT != 0 {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "PC5 (charge MOSFET) driven HIGH via GPIOC_BSRR: {val32:#x}"
                                    ),
                                );
                            }
                            let st = uc.get_data_mut();
                            if reset_mask & PC5_BIT != 0 {
                                st.pc5_reset_seen = true;
                            }
                            if reset_mask & HEADLIGHT_DIR_MASK == HEADLIGHT_DIR_MASK {
                                st.headlight_cleared = true;
                            }
                            if set_mask != 0 {
                                st.gpioc_set_masks.push(set_mask);
                                if set_mask != PC6_BIT && set_mask != PC7_BIT {
                                    return fail_hook(
                                        uc,
                                        format!("unexpected GPIOC_BSRR set mask: {set_mask:#x}"),
                                    );
                                }
                                if !st.headlight_cleared {
                                    return fail_hook(
                                        uc,
                                        format!(
                                            "headlight direction {set_mask:#x} enabled without clearing PC6|PC7 first"
                                        ),
                                    );
                                }
                                st.headlight_cleared = false;
                                st.headlight_enables += 1;
                            }
                        }
                    }
                    GPIO_BRR => {
                        if val32 & swd_1bit_mask(port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD BRR modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOC_BASE {
                            let st = uc.get_data_mut();
                            if val32 & PC5_BIT != 0 {
                                st.pc5_reset_seen = true;
                            }
                            if val32 & HEADLIGHT_DIR_MASK == HEADLIGHT_DIR_MASK {
                                st.headlight_cleared = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            if (RAM..RAM + 4096).contains(&addr) {
                let st = uc.get_data_mut();
                st.min_sp = st.min_sp.min(sp_now);
                if in_app {
                    st.app_min_sp = st.app_min_sp.min(sp_now);
                }
                assert!(
                    addr + size as u64 <= RAM + 2048 && st.min_sp >= RAM + 256,
                    "stack/RAM overflow: addr={addr:#x} min_sp={:#x}",
                    st.min_sp
                );
            } else if addr == RCC_CSR && (val32 & rcc::CSR_RMVF != 0) {
                uc.get_data_mut().csr_cleared = true;
            } else if addr == IWDG {
                let st = uc.get_data_mut();
                if (ROM..ROM + 8192).contains(&pc_now) && val32 == IWDG_KEY_START {
                    assert!(
                        !st.iwdg_unlocked && st.iwdg_prescaler.is_none() && st.iwdg_reload.is_none(),
                        "IWDG_KEY_START must run before unlocking/writing PR and RLR"
                    );
                    st.iwdg_enabled = true;
                    st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                } else if (ROM..ROM + 8192).contains(&pc_now) && val32 == IWDG_KEY_UNLOCK {
                    assert!(
                        st.iwdg_enabled,
                        "IWDG_KEY_UNLOCK must follow IWDG_KEY_START (RM §§16.2.1, 16.3.4)"
                    );
                    st.iwdg_unlocked = true;
                } else if val32 == IWDG_KEY_RELOAD {
                    if !in_app && st.iwdg_enabled && st.iwdg_prescaler.is_some() {
                        assert!(
                            st.iwdg_reload.is_some() && st.iwdg_sr_cleared_seen,
                            "loader must write PR+RLR and wait for IWDG_SR PVU/RVU clear before initial RELOAD"
                        );
                        st.iwdg_initial_reload_seen = true;
                    }
                    if st.power_off_tick.is_some() {
                        st.power_off_iwdg_pets += 1;
                        if !st.ignore_power_off_iwdg_pets {
                            st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                        }
                    } else {
                        st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                        if in_app {
                            st.iwdg_pets += 1;
                        }
                    }
                } else if in_app {
                    panic!("app wrote unexpected IWDG key {val32:#x}");
                }
            } else if addr == IWDG + u64::from(iwdg::PR) {
                let st = uc.get_data_mut();
                assert!(
                    st.iwdg_unlocked && st.iwdg_prescaler.is_none() && st.iwdg_reload.is_none(),
                    "IWDG_PR must be written once while unlocked before IWDG_RLR"
                );
                assert_eq!(val32, 6, "expected IWDG_PR = /256 (6)");
                st.iwdg_prescaler = Some(val32);
                st.iwdg_sr_cleared_seen = false;
                st.iwdg_sr_busy_reads = 2;
            } else if addr == IWDG + u64::from(iwdg::RLR) {
                let st = uc.get_data_mut();
                assert!(
                    st.iwdg_unlocked && st.iwdg_prescaler.is_some(),
                    "IWDG_RLR must follow unlock and IWDG_PR"
                );
                assert_eq!(val32, 1335, "expected IWDG_RLR = 1335 (~3 s at 114 kHz)");
                st.iwdg_reload = Some(val32);
                st.iwdg_sr_cleared_seen = false;
                st.iwdg_sr_busy_reads = 2;
            } else if addr == FLASH + u64::from(flash::SR) {
                let st = uc.get_data_mut();
                if val32 & flash::SR_CLEAR_ALL != 0 && !st.flash_unlocked {
                    st.flash_sr_clears_before_unlock += 1;
                }
                st.flash_sr &= !(val32 & flash::SR_CLEAR_ALL);
            } else if addr == FLASH + u64::from(flash::KEYR) {
                let st = uc.get_data_mut();
                if val32 == flash::KEY1 {
                    st.flash_key1_seen = true;
                } else if val32 == flash::KEY2 {
                    assert!(st.flash_key1_seen, "FLASH_KEY2 written before FLASH_KEY1");
                    st.flash_unlocked = true;
                    st.flash_key1_seen = false;
                } else {
                    st.flash_key1_seen = false;
                }
            } else if addr == FLASH_ECR {
                if val32 & !(flash::ECR_EEPROM_ER | flash::ECR_EEPROM_BPG) != 0 {
                    return fail_hook(
                        uc,
                        format!("unexpected FLASH_ECR bits written: {val32:#x}"),
                    );
                }
                if val32 != 0 && !uc.get_data().flash_unlocked {
                    return fail_hook(
                        uc,
                        format!("FLASH_ECR set while flash locked: {val32:#x}"),
                    );
                }
                uc.get_data_mut().flash_ecr = val32;
            } else if addr == FLASH + u64::from(flash::CR) {
                assert_eq!(
                    val32 & FLASH_CR_FORBIDDEN_MASK,
                    0,
                    "forbidden FLASH_CR bits written: {val32:#x}"
                );
                if val32 == flash::CR_LOCK {
                    let ecr = uc.get_data().flash_ecr;
                    if ecr != 0 {
                        return fail_hook(
                            uc,
                            format!("FLASH_ECR non-zero ({ecr:#x}) on FLASH_CR_LOCK"),
                        );
                    }
                    let st = uc.get_data_mut();
                    st.flash_key1_seen = false;
                    if st.flash_unlocked {
                        st.flash_relocks_after_unlock += 1;
                        st.flash_unlocked = false;
                    }
                }
                if val32 == flash::CR_STRT {
                    let ecr = uc.get_data().flash_ecr;
                    assert_eq!(
                        ecr,
                        flash::ECR_EEPROM_ER,
                        "FLASH_CR.STRT without FLASH_ECR.EEPROM_ER (ecr={ecr:#x})"
                    );
                    assert!(
                        uc.get_data().flash_unlocked,
                        "EEPROM erase attempted while FLASH_CR.LOCK is set"
                    );
                    let dest = u64::from(read_u32(uc, FLASH + u64::from(flash::AR)));
                    let pref_start = u64::from(BOOT_PREF_ADDR);
                    let pref_end = pref_start + BOOT_PREF_LEN as u64;
                    if !(pref_start..pref_end).contains(&dest) {
                        return fail_hook(
                            uc,
                            format!("EEPROM erase outside boot-pref slot: {dest:#x}"),
                        );
                    }
                    let st = uc.get_data_mut();
                    st.eeprom_erases += 1;
                    let fail_erase = st.eeprom_fail_erase;
                    let erased_byte = st.eeprom_erased_byte;
                    let cut_now = st.eeprom_cut_after_erases == Some(st.eeprom_erases);
                    if fail_erase {
                        st.flash_sr |= flash::SR_ERR_MASK;
                    } else {
                        uc.mem_write(dest, &[erased_byte])
                            .expect("erase EEPROM byte");
                    }
                    if cut_now {
                        let _ = uc.emu_stop();
                    }
                }
                if val32 == (flash::CR_PER | flash::CR_STRT) {
                    assert!(
                        uc.get_data().flash_unlocked,
                        "flash erase attempted while FLASH_CR.LOCK is set"
                    );
                    assert!(
                        uc.get_data().allow_recovery_writes,
                        "unexpected flash erase when recovery writes are disallowed"
                    );
                    let dest = u64::from(read_u32(uc, FLASH + u64::from(flash::AR)));
                    assert!(
                        (slot_start..slot_end).contains(&dest),
                        "flash erase outside inactive slot {expected}: {dest:#x}"
                    );
                    uc.mem_write(dest, &[0xff; 128]).expect("erase page");
                }
            } else if (EEPROM..EEPROM + 4_096).contains(&addr) {
                let pref_start = u64::from(BOOT_PREF_ADDR);
                let pref_end = pref_start + BOOT_PREF_LEN as u64;
                if !(pref_start..pref_end).contains(&addr) {
                    return fail_hook(
                        uc,
                        format!("EEPROM write outside boot-pref slot: {addr:#x}"),
                    );
                }
                assert!(
                    uc.get_data().flash_unlocked,
                    "EEPROM write attempted while FLASH_CR.LOCK is set"
                );
                assert_eq!(
                    uc.get_data().flash_ecr,
                    flash::ECR_EEPROM_BPG,
                    "EEPROM write without FLASH_ECR.EEPROM_BPG"
                );
                assert_eq!(size, 1, "HK32 EEPROM writes must be single bytes");
                let mut prev = [0u8; 1];
                uc.mem_read(addr, &mut prev).expect("read prior EEPROM byte");
                let st = uc.get_data_mut();
                st.eeprom_writes += 1;
                if st.eeprom_fail_write {
                    st.flash_sr |= flash::SR_ERR_MASK;
                    // `MEM_WRITE` fires before Unicorn commits the store; record
                    // the prior value so `MEM_WRITE_AFTER` restores it cleanly.
                    st.eeprom_revert = Some((addr, prev[0]));
                    return true;
                }
                if st.eeprom_cut_after_writes == Some(st.eeprom_writes) {
                    let _ = uc.emu_stop();
                }
            } else if (ROM..ROM + 16_384).contains(&addr) {
                assert!(
                    uc.get_data().flash_unlocked,
                    "flash write attempted while FLASH_CR.LOCK is set"
                );
                assert!(
                    uc.get_data().allow_recovery_writes,
                    "unexpected flash write when recovery writes are disallowed: {addr:#x}"
                );
                assert!(
                    (slot_start..slot_end).contains(&addr),
                    "flash write outside inactive slot {expected}: {addr:#x}"
                );
                assert!(
                    (RAM..RAM + 256).contains(&pc_now),
                    "flash write not executing from .ramcode: pc={pc_now:#x}"
                );
                assert_eq!(
                    read_u32(uc, FLASH + u64::from(flash::CR)),
                    flash::CR_PG,
                    "FLASH_CR.PG not set"
                );
                assert_eq!(size, 2, "HK32 flash writes must be halfwords");
                let st = uc.get_data_mut();
                st.writes += 1;
                if st.cut_at_halfword == Some(st.writes) {
                    uc.emu_stop().expect("stop on torn cut");
                }
            } else if addr == u64::from(GPIOA_BASE + GPIO_BSRR) && val32 == 6 {
                uc.get_data_mut().on = true;
            } else if uc.get_data().lckr.contains_key(&addr) {
                assert!(
                    (ROM..ROM + 8192).contains(&pc_now),
                    "GPIOx_LCKR written outside loader: pc={pc_now:#x}"
                );
                uc.get_data_mut().lckr.get_mut(&addr).unwrap().push(val32);
            } else if (addr == u64::from(GPIOA_BASE + GPIO_BSRR)
                || addr == u64::from(GPIOA_BASE + GPIO_BRR))
                && val32 == 2
            {
                if in_app {
                    uc.get_data_mut().leds.push(addr);
                }
            } else if addr == u64::from(GPIOA_BASE + GPIO_BRR) && val32 == 4 {
                let st = uc.get_data_mut();
                if st.polls != st.shutdown_poll_target {
                    let polls = st.polls;
                    let target = st.shutdown_poll_target;
                    return fail_hook(
                        uc,
                        format!("unexpected poll count at shutdown: got {polls}, expected {target}"),
                    );
                }
                st.off = true;
                if st.hold_after_power_off_ticks.is_some() {
                    st.power_off_tick.get_or_insert(st.ticks);
                } else {
                    uc.emu_stop().expect("stop on power off");
                }
            } else if addr == TIM1 + u64::from(tim1::CCR2) {
                let st = uc.get_data_mut();
                if in_app
                    && st.uart_fault_trace
                    && st.polls == 2
                    && val32 == hk32f030m::regs::tim1::duty_to_ccr2(33)
                {
                    st.poll2_ccr2_33_observed = true;
                }
            } else if addr == UART + u64::from(usart1::ICR) {
                let st = uc.get_data_mut();
                st.uart_pending_errors &= !val32;
                st.uart_icr_clears += 1;
            } else if addr == UART + u64::from(usart1::TDR) {
                let st = uc.get_data_mut();
                st.tx.push(val32 as u8);
                if st.tx.len() < 2 || st.tx.len() != usize::from(st.tx[1]) + 5 {
                    return true;
                }
                let frame = std::mem::take(&mut st.tx);
                assert_eq!(vesc_packet(&frame[2..frame.len() - 3]), frame);
                if frame[2..5] == [36, 101, 24] {
                    let offset = pc_now - ROM;
                    let app_lo = 8192 + u64::from(expected) * 4096;
                    assert!(
                        (app_lo..app_lo + 4096).contains(&offset),
                        "Refloat poll from wrong slot: offset={offset:#x}, expected slot {expected}"
                    );
                    if st.uart_fault_trace && st.polls == 2 {
                        st.poll2_reply_consumed_before_poll3 =
                            st.rdr.is_none() && st.rx.is_empty();
                    }
                    if st.uart_fault_trace && st.polls == 4 {
                        st.poll5_started_clean_after_late_ore =
                            st.late_ore_injected && st.uart_pending_errors == 0 && st.rdr.is_none();
                    }
                    st.polls += 1;
                    let reply_pkt =
                        vesc_packet(&[36, 101, 24, 11, 0, 0, 0, 0, 0, 0, 2, 88, 90, 15, 50]);
                    if st.txe_stall_at_poll == Some(st.polls) {
                        st.uart_txe_stalled = true;
                        st.txe_stall_start_tick = Some(st.ticks);
                        st.iwdg_pets_at_txe_stall = Some(st.iwdg_pets);
                    } else if st.query_app_id_at_poll == Some(st.polls) {
                        st.queue_rx_bytes(&APP_ID_QUERY_FRAME);
                    } else if st.uart_fault_trace && st.polls == 2 {
                        // Inject an overrun error followed immediately by a distinct
                        // 33% parked idle-headlights reply on the SAME poll so we
                        // verify both ORE recovery and hardware application before poll 3.
                        let poll2_reply =
                            vesc_packet(&[36, 101, 24, 11, 0, 0, 0, 0, 0, 0, 2, 88, 90, 33, 50]);
                        st.deliver_byte_overrun(0xaa);
                        st.deliver_byte_overrun(0xbb);
                        st.queue_rx_bytes(&poll2_reply);
                    } else if st.uart_fault_trace && st.polls == 3 {
                        st.queue_rx_bytes(&reply_pkt[..6]);
                        st.truncated_frames_injected += 1;
                    } else {
                        st.queue_rx_bytes(&reply_pkt);
                    }
                } else if frame.len() == APP_ID_REPLY_LEN && &frame[2..7] == &APP_ID_FRAME_PREFIX {
                    let reply_frame: [u8; APP_ID_REPLY_LEN] = frame.try_into().unwrap();
                    let id = decode_app_id_reply(&reply_frame).expect("valid APP_ID_REPLY");
                    st.app_id_replies.push(id);
                } else if frame.len() == BOOT_SLOT_ACK_LEN
                    && &frame[2..7] == &BOOT_SLOT_FRAME_PREFIX
                {
                    let ack_frame: [u8; BOOT_SLOT_ACK_LEN] = frame.try_into().unwrap();
                    let ack = decode_boot_slot_ack(&ack_frame).expect("valid BOOT_SLOT_ACK");
                    st.boot_slot_acks.push(ack);
                } else {
                    assert_eq!(&frame[2..7], &FRAME_PREFIX);
                    if frame[8] != DONE_PAGE_INDEX
                        && let Some(req) = st.boot_slot_reqs.pop_front()
                    {
                        st.queue_rx_bytes(&req.encode());
                        return true;
                    }
                    let Some(slots) = st.update_slots.as_ref() else {
                        st.maintenance_ignored_polls += 1;
                        return true;
                    };
                    if frame[8] == DONE_PAGE_INDEX {
                        assert_eq!(frame.len(), CONFIRM_LEN);
                        let confirm: [u8; CONFIRM_LEN] = frame.try_into().unwrap();
                        if !st.sender_confirmed {
                            assert!(st.sender.confirm(&test_key(), slots, &confirm));
                            st.sender_confirmed = true;
                        }
                        st.confirms += 1;
                    } else {
                        assert_eq!(frame.len(), REQUEST_LEN);
                        let req: [u8; REQUEST_LEN] = frame.try_into().unwrap();
                        let prev = u32::from_le_bytes(req[9..13].try_into().unwrap());
                        if st.maintenance_previous_seen.is_none() {
                            st.maintenance_previous_seen = Some(prev);
                        }
                        match st
                            .sender
                            .respond(&test_key(), slots, &req)
                            .expect("sender response")
                        {
                            SendStep::Write(resp) => st.queue_rx_bytes(&resp),
                            SendStep::Ignore => {}
                        }
                    }
                }
            }
            true
        },
    )
    .expect("add write hook");

    cpu.emu_start(u64::from(pc), 0, 0, 30_000_000)
        .expect("emulate Cortex-M0 firmware");

    if let Some((revert_addr, byte)) = cpu.get_data_mut().eeprom_revert.take() {
        cpu.mem_write(revert_addr, &[byte])
            .expect("restore failed EEPROM byte");
    }

    let mut out = [0u8; FLASH_SIZE];
    cpu.mem_read(ROM, &mut out).expect("read final flash");
    let mut eeprom_out = [0u8; EEPROM_BYTES];
    cpu.mem_read(EEPROM, &mut eeprom_out)
        .expect("read final EEPROM");

    let st = cpu.get_data();
    if faults.ignore_power_off_iwdg_pets {
        let outcome = RunOutcome {
            ticks: st.ticks,
            polls: st.polls,
            writes: st.writes,
            iwdg_pets: st.iwdg_pets,
            iwdg_pets_at_txe_stall: st.iwdg_pets_at_txe_stall,
            power_off_tick: st.power_off_tick,
            power_off_iwdg_pets: st.power_off_iwdg_pets,
            stop_reason: st.stop_reason,
            flash_unlocked: st.flash_unlocked,
            flash_relocks_after_unlock: st.flash_relocks_after_unlock,
            flash_sr_clears_before_unlock: st.flash_sr_clears_before_unlock,
            maintenance_previous_seen: st.maintenance_previous_seen,
            maintenance_ignored_polls: st.maintenance_ignored_polls,
            app_entered: st.app_entered,
            eeprom_out,
            eeprom_erases: st.eeprom_erases,
            eeprom_writes: st.eeprom_writes,
            flash_ecr: st.flash_ecr,
            boot_slot_acks: st.boot_slot_acks.clone(),
            app_id_replies: st.app_id_replies.clone(),
            violation: st.violation.clone(),
        };
        return (outcome, out);
    }
    assert!(
        st.violation.is_none(),
        "MMIO hook violation: {}",
        st.violation.as_deref().unwrap_or("")
    );
    let total_stack = u64::from(sp) - st.min_sp;
    let app_stack = u64::from(sp) - st.app_min_sp;
    assert!(
        total_stack <= 1792,
        "observed stack {total_stack} B exceeded 1792 B limit"
    );
    assert!(
        app_stack <= 1024,
        "observed app stack {app_stack} B exceeded 1024 B limit"
    );

    if let Some(cut) = cfg.cut_at_halfword {
        assert_eq!(st.writes, cut);
    } else if let Some(cut) = faults.eeprom_cut_after_erases {
        assert_eq!(st.eeprom_erases, cut);
    } else if let Some(cut) = faults.eeprom_cut_after_writes {
        assert_eq!(st.eeprom_writes, cut);
    } else if faults.txe_stall_immediate || faults.txe_stall_at_poll.is_some() {
        assert!(st.uart_txe_stalled);
        assert_watchdog_contract(st, cfg.expect_iwdg);
        assert!(st.iwdg_pets > 0, "app must keep petting IWDG on TXE stall");
    } else if faults.expect_lock_abort {
        assert!(st.on && st.off, "failed GPIO lock must power off safely");
        assert!(!st.iwdg_enabled, "failed GPIO lock must not arm IWDG");
        assert_eq!(st.polls, 0, "failed GPIO lock must never boot app");
        let fail_addr = st.lckr_fail_addr.expect("expected fail port");
        assert_eq!(
            st.lckr_reads.get(&fail_addr).copied().unwrap_or(0),
            2,
            "expected two LCKR reads on failing port {fail_addr:#x}"
        );
    } else {
        assert!(
            st.on && st.off,
            "expected full latch-on and guarded power-off"
        );
        assert!(st.csr_cleared, "loader must clear RCC_CSR reset flags");
        assert_watchdog_contract(st, cfg.expect_iwdg);
        assert!(st.iwdg_pets >= st.polls, "app must pet IWDG every loop");
        for (reg, seq) in &st.lckr {
            assert_eq!(
                seq.as_slice(),
                &[0x0001_00ff, 0x0000_00ff, 0x0001_00ff],
                "GPIOx_LCKR sequence mismatch at {reg:#x}"
            );
            assert_eq!(
                st.lckr_reads.get(reg).copied().unwrap_or(0),
                2,
                "expected two LCKR confirmation reads at {reg:#x}"
            );
        }
        let expected_leds: Vec<u64> = (0..st.polls)
            .map(|i| GPIO + if (i % 20) < 10 { 40 } else { 24 })
            .collect();
        assert_eq!(&st.leds[..st.leds.len() - 1], expected_leds.as_slice());
        assert_eq!(*st.leds.last().unwrap(), GPIO + 24);
        let expect_install =
            cfg.update_images.is_some() && cfg.protected && faults.flash_cr_after_unlock == 0;
        assert_eq!(st.writes, if expect_install { 2048 } else { 0 });
        assert_eq!(st.confirms, if expect_install { 3 } else { 0 });
        assert_eq!(st.sender_confirmed, expect_install);
        assert!(
            st.pc5_reset_seen && st.pc5_output_verified,
            "PC5 must be reset LOW before output configuration"
        );
        assert!(
            st.headlight_enables > 0
                && st
                    .gpioc_set_masks
                    .iter()
                    .all(|&m| m == PC6_BIT || m == PC7_BIT),
            "expected safe GPIOC headlight set masks, got {:?}",
            st.gpioc_set_masks
        );
        if cfg.uart_fault_trace {
            assert_eq!(st.uart_errors_injected, 2);
            assert!(
                st.uart_icr_clears >= 2,
                "expected USART1_ICR to clear both mid-poll and late ORE errors, got {}",
                st.uart_icr_clears
            );
            assert!(
                st.poll2_reply_consumed_before_poll3,
                "real reply on ORE-faulted poll 2 was not consumed before poll 3"
            );
            assert!(
                st.poll2_ccr2_33_observed,
                "poll 2 33%-headlights reply after ORE errors did not update TIM1_CCR2"
            );
            assert!(
                st.poll5_started_clean_after_late_ore,
                "late ORE from delay_ms(51) was not drained before poll 5 TX"
            );
            assert_eq!(st.truncated_frames_injected, 1);
        }
    }

    let outcome = RunOutcome {
        ticks: st.ticks,
        polls: st.polls,
        writes: st.writes,
        iwdg_pets: st.iwdg_pets,
        iwdg_pets_at_txe_stall: st.iwdg_pets_at_txe_stall,
        power_off_tick: st.power_off_tick,
        power_off_iwdg_pets: st.power_off_iwdg_pets,
        stop_reason: st.stop_reason,
        flash_unlocked: st.flash_unlocked,
        flash_relocks_after_unlock: st.flash_relocks_after_unlock,
        flash_sr_clears_before_unlock: st.flash_sr_clears_before_unlock,
        maintenance_previous_seen: st.maintenance_previous_seen,
        maintenance_ignored_polls: st.maintenance_ignored_polls,
        app_entered: st.app_entered,
        eeprom_out,
        eeprom_erases: st.eeprom_erases,
        eeprom_writes: st.eeprom_writes,
        flash_ecr: st.flash_ecr,
        boot_slot_acks: st.boot_slot_acks.clone(),
        app_id_replies: st.app_id_replies.clone(),
        violation: st.violation.clone(),
    };
    (outcome, out)
}

#[test]
fn lcm_loader_and_app_update_fallback_and_wraparound_in_cortex_m0_emulator() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let original = build_factory_image(&loader, 1, &app_a);

    // 1. Single-slot boot: boots slot 0 without IWDG (no fallback slot yet).
    let initial = run_emulation(
        &original,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: false,
            uart_fault_trace: false,
        },
    );
    assert_eq!(initial, original);

    // 2. Unprotected WRPR refuses maintenance writes and boots slot 0 cleanly.
    let v2_slots: Slots = [pkg(SlotId::A, 2, &app_a), pkg(SlotId::B, 2, &app_b)];
    let unprotected = run_emulation(
        &original,
        RunConfig {
            expected_slot: 0,
            update_images: Some(&v2_slots),
            cut_at_halfword: None,
            protected: false,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: false,
            uart_fault_trace: false,
        },
    );
    assert_eq!(unprotected, original);

    // 3. Torn update cut at halfword 2001 leaves slot 0 intact on reboot.
    let torn = run_emulation(
        &original,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&v2_slots),
            cut_at_halfword: Some(2001),
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: false,
            uart_fault_trace: false,
        },
    );
    assert_eq!(
        run_emulation(
            &torn,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
        ),
        torn
    );

    // 4. Retry completes v2 into slot 1; both slots valid -> IWDG armed.
    let after_v2 = run_emulation(
        &torn,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&v2_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
    );
    assert_eq!(
        run_emulation(
            &after_v2,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
        ),
        after_v2
    );

    // 5. Update slot 0 to v3; reboot selects slot 0 with IWDG armed.
    let v3_slots: Slots = [pkg(SlotId::A, 3, &app_a), pkg(SlotId::B, 3, &app_b)];
    let after_v3 = run_emulation(
        &after_v2,
        RunConfig {
            expected_slot: 0,
            update_images: Some(&v3_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
    );
    assert_eq!(
        run_emulation(
            &after_v3,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
        ),
        after_v3
    );

    // 6. IWDG crash reset automatically falls back to older slot 1 (v2) without IWDG.
    assert_eq!(
        run_emulation(
            &after_v3,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: true,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
        ),
        after_v3
    );

    // 7. Holding the button for 2000 ms falls back to older slot 1 (v2) without IWDG.
    assert_eq!(
        run_emulation(
            &after_v3,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: Some(2000),
                expect_iwdg: false,
                uart_fault_trace: false,
            },
        ),
        after_v3
    );

    // 8. RFC 1982 version wraparound: u32::MAX -> 1 updates slot 1 and selects it on reboot.
    let max_flash = build_factory_image(&loader, u32::MAX, &app_a);
    let wrap_slots: Slots = [pkg(SlotId::A, 1, &app_a), pkg(SlotId::B, 1, &app_b)];
    let wrapped = run_emulation(
        &max_flash,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&wrap_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
    );
    assert_eq!(
        run_emulation(
            &wrapped,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
        ),
        wrapped
    );
}

#[test]
fn app_recovers_from_uart_errors_and_truncated_frames() {
    let (loader, app_a, _) = load_or_build_binaries();
    let original = build_factory_image(&loader, 1, &app_a);

    let after = run_emulation(
        &original,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: false,
            uart_fault_trace: true,
        },
    );
    assert_eq!(after, original);
}

#[test]
fn loader_fails_closed_on_gpioa_gpiob_lock_failure_and_allows_cd_unlocked() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    // Seed TWO valid slots so `!st.iwdg_enabled` actually proves a failed lock
    // aborts before arming the watchdog (a single-slot image never arms IWDG).
    let mut dual = build_factory_image(&loader, 2, &app_a);
    let slot_b = pkg(SlotId::B, 1, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b);

    // GPIOA and GPIOB must lock cleanly; readback failure powers off without booting app or arming IWDG.
    for port in [GPIOA_BASE, GPIOB_BASE] {
        let (_st, after) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
            FaultInjection {
                lckr_fail_port: Some(port),
                expect_lock_abort: true,
                ..FaultInjection::default()
            },
        );
        assert_eq!(after, dual);
    }

    // GPIOC and GPIOD may lack hardware LCKR locking on HK32F030M; loader still boots.
    let original = build_factory_image(&loader, 1, &app_a);
    for port in [GPIOC_BASE, GPIOD_BASE] {
        let (st, after) = run_emulation_inner(
            &original,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
            FaultInjection {
                lckr_fail_port: Some(port),
                ..FaultInjection::default()
            },
        );
        assert!(
            st.polls > 0,
            "expected app to boot when port {port:#x} reports unlocked"
        );
        assert_eq!(after, original);
    }
}

#[test]
fn loader_relocks_flash_on_forbidden_cr_bits_and_clears_sticky_sr() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let original = build_factory_image(&loader, 1, &app_a);
    let v2_slots: Slots = [pkg(SlotId::A, 2, &app_a), pkg(SlotId::B, 2, &app_b)];

    // Each forbidden CR bit observed after unlock must abort with zero writes and relock flash.
    for bit in [
        flash::CR_LOCK,
        1 << 4,  // OPTPG
        1 << 5,  // OPTER
        1 << 9,  // OPTWRE
        1 << 13, // OBL_LAUNCH
    ] {
        let (st, after) = run_emulation_inner(
            &original,
            RunConfig {
                expected_slot: 0,
                update_images: Some(&v2_slots),
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
            FaultInjection {
                flash_cr_after_unlock: bit,
                ..FaultInjection::default()
            },
        );
        assert!(
            !st.flash_unlocked && st.flash_relocks_after_unlock > 0,
            "flash stayed unlocked for CR bit {bit:#x}"
        );
        assert_eq!(st.writes, 0, "unexpected flash write for CR bit {bit:#x}");
        assert_eq!(after, original);
    }

    // Sticky WRPRTERR (bit 4) before unlock must be cleared and allow the update to succeed.
    let (st, updated) = run_emulation_inner(
        &original,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&v2_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            flash_sr_sticky: 1 << 4,
            ..FaultInjection::default()
        },
    );
    assert!(
        st.flash_sr_clears_before_unlock > 0,
        "expected SR_CLEAR_ALL before unlock"
    );
    assert!(!st.flash_unlocked && st.flash_relocks_after_unlock > 0);
    assert_eq!(st.writes, 2048);
    assert_ne!(updated, original);
}

#[test]
fn txe_stall_times_out_cleanly_in_app_and_maintenance() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let original = build_factory_image(&loader, 1, &app_a);
    let mut dual = build_factory_image(&loader, 2, &app_a);
    let slot_b_v1 = pkg(SlotId::B, 1, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v1);
    let v2_slots: Slots = [pkg(SlotId::A, 2, &app_a), pkg(SlotId::B, 2, &app_b)];

    // 1. TXE stalls mid-run in the app with dual slots + armed IWDG: must time out
    // cleanly, make repeated foreground-loop progress, and hit the simulated deadline.
    let (app_st, after_app) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            txe_stall_at_poll: Some(2),
            stop_after_ticks: Some(400),
            ..FaultInjection::default()
        },
    );
    assert_eq!(app_st.polls, 2);
    assert_eq!(app_st.stop_reason, Some(StopReason::TxeStallDeadline));
    let pets_at_stall = app_st
        .iwdg_pets_at_txe_stall
        .expect("stall poll should record pet count");
    assert!(
        app_st.iwdg_pets >= pets_at_stall + 4,
        "expected continued foreground-loop IWDG petting after TXE stall (before={pets_at_stall}, after={})",
        app_st.iwdg_pets
    );
    assert_eq!(after_app, dual);

    // 2. TXE stalls immediately in maintenance: must exit cleanly, boot Slot A,
    // and reach the simulated deadline without hanging in UART TX.
    let (maint_st, after_maint) = run_emulation_inner(
        &original,
        RunConfig {
            expected_slot: 0,
            update_images: Some(&v2_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            txe_stall_immediate: true,
            stop_after_ticks: Some(4500),
            ..FaultInjection::default()
        },
    );
    assert!(
        maint_st.app_entered,
        "loader should exit maintenance and boot app"
    );
    assert_eq!(maint_st.stop_reason, Some(StopReason::TxeStallDeadline));
    assert_eq!(maint_st.writes, 0);
    assert_eq!(after_maint, original);
}

#[test]
fn power_off_pets_iwdg_past_3s_without_resetting() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let mut dual = build_factory_image(&loader, 2, &app_a);
    let slot_b = pkg(SlotId::B, 1, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b);

    let (st, after) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            hold_after_power_off_ticks: Some(3500),
            ..FaultInjection::default()
        },
    );
    let off_tick = st.power_off_tick.expect("PA2 power_off edge expected");
    assert_eq!(st.stop_reason, Some(StopReason::HoldAfterPowerOff));
    assert!(
        st.ticks >= off_tick + 3500,
        "expected >= 3500 ticks after PA2 drop (off={off_tick}, end={})",
        st.ticks
    );
    assert!(
        st.power_off_iwdg_pets >= 1000,
        "power_off() must keep petting IWDG across 3.5 s window (pets={})",
        st.power_off_iwdg_pets
    );
    assert_eq!(after, dual);

    // Negative control: the same > 3 s post-shutdown interval expires IWDG if
    // subsequent reloads are suppressed.
    let (neg_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            hold_after_power_off_ticks: Some(3500),
            ignore_power_off_iwdg_pets: true,
            ..FaultInjection::default()
        },
    );
    assert!(
        neg_st.power_off_tick.is_some(),
        "expected PA2 power_off edge before IWDG expiry"
    );
    assert_eq!(
        neg_st.violation.as_deref(),
        Some("IWDG counter expired (warm reset triggered)")
    );
}

#[test]
fn iwdg_fallback_maintenance_protects_working_slot_across_power_drop() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    // Slot A holds working v1, Slot B holds hanging v2.
    let mut dual = build_factory_image(&loader, 1, &app_a);
    let slot_a_v1 = dual[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE].to_vec();
    let slot_b_v2 = pkg(SlotId::B, 2, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v2);

    let v3_slots: Slots = [pkg(SlotId::A, 3, &app_a), pkg(SlotId::B, 3, &app_b)];

    // After IWDG reset, entering maintenance must target Slot B (1) with previous=2
    // so working Slot A (0) is preserved across a mid-body power drop.
    let (st, torn) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&v3_slots),
            cut_at_halfword: Some(2001),
            protected: true,
            iwdg_reset: true,
            hold_ms: Some(4000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection::default(),
    );
    assert_eq!(st.maintenance_previous_seen, Some(2));
    assert_eq!(
        &torn[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE],
        slot_a_v1.as_slice()
    );

    // Rebooting (both after IWDG and normal reset) boots intact Slot A cleanly.
    assert_eq!(
        run_emulation(
            &torn,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: true,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
        ),
        torn
    );
    assert_eq!(
        run_emulation(
            &torn,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
        ),
        torn
    );
}

#[test]
fn iwdg_fallback_maintenance_timeout_and_success_outcomes() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    // Slot A holds working v1, Slot B holds hanging v2.
    let mut dual = build_factory_image(&loader, 1, &app_a);
    let slot_a_v1 = dual[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE].to_vec();
    let slot_b_v2 = pkg(SlotId::B, 2, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v2);

    // 1. Timeout after IWDG reset with both slots valid: must boot working fallback
    // Slot A without IWDG and leave both flash slots untouched.
    let (timeout_st, after_timeout) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: true,
            hold_ms: Some(4000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection::default(),
    );
    assert!(timeout_st.app_entered);
    assert_eq!(timeout_st.maintenance_ignored_polls, 600);
    assert_eq!(timeout_st.writes, 0);
    assert_eq!(after_timeout, dual);

    // 2. Successful install after IWDG reset: installs v3 into Slot B, preserves
    // working Slot A v1 as fallback, and boots Slot B with IWDG armed.
    let v3_slots: Slots = [pkg(SlotId::A, 3, &app_a), pkg(SlotId::B, 3, &app_b)];
    let (ok_st, updated) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&v3_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: true,
            hold_ms: Some(4000),
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection::default(),
    );
    assert_eq!(ok_st.writes, 2048);
    assert_eq!(
        &updated[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE],
        slot_a_v1.as_slice()
    );
}

#[test]
fn resolve_cargo_target_dir_handles_unset_relative_and_absolute() {
    let root = Path::new("/readonly/src");
    assert_eq!(
        resolve_cargo_target_dir(root, None).join("lcm-emu-cache"),
        root.join("target/lcm-emu-cache")
    );
    assert_eq!(
        resolve_cargo_target_dir(root, Some(OsStr::new(""))).join("lcm-emu-cache"),
        root.join("target/lcm-emu-cache")
    );
    assert_eq!(
        resolve_cargo_target_dir(root, Some(OsStr::new("target/custom"))).join("lcm-emu-cache"),
        root.join("target/custom/lcm-emu-cache")
    );
    let nix_tmp = OsStr::new("/tmp/nix-build/cargo-target");
    assert_eq!(
        resolve_cargo_target_dir(root, Some(nix_tmp)).join("lcm-emu-cache"),
        PathBuf::from("/tmp/nix-build/cargo-target/lcm-emu-cache")
    );
}

#[test]
fn eeprom_one_boot_selector_honors_once_preserves_unrelated_and_reverts() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let mut dual = build_factory_image(&loader, 1, &app_a);
    let slot_b_v2 = pkg(SlotId::B, 2, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v2);

    let pref_idx = BOOT_PREF_OFFSET as usize;
    assert_eq!(pref_idx, EEPROM_BYTES - 1);

    // Exercise both HK32 erased NVM patterns (0xFF and 0xAA).
    for erased_byte in [0xffu8, 0xaa] {
        let mut eeprom = [0x5au8; EEPROM_BYTES];
        eeprom[pref_idx] = erased_byte;

        // 1. Select older Slot A (0) during maintenance: erase+program, ACK x3,
        // consume via erase, boot A without IWDG. Lower 447 bytes stay intact.
        let (st, after_flash) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: Some(4000),
                expect_iwdg: false,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(eeprom),
                eeprom_erased_byte: Some(erased_byte),
                boot_slot_reqs: vec![BootSlotSet { slot: 0, seq: 1 }],
                ..FaultInjection::default()
            },
        );
        assert_eq!(after_flash, dual);
        assert_eq!(st.flash_ecr, 0);
        assert!(!st.flash_unlocked);
        assert_eq!(st.eeprom_erases, 2, "erased_byte={erased_byte:#04x}");
        assert_eq!(st.eeprom_writes, 1, "erased_byte={erased_byte:#04x}");
        assert_eq!(st.boot_slot_acks.len(), 3);
        assert!(st.boot_slot_acks.iter().all(|ack| {
            ack.slot == 0
                && ack.seq == 1
                && ack.status == BootSlotStatus::Ok
                && ack.valid_mask == 0b11
        }));
        assert_eq!(&st.eeprom_out[..pref_idx], &eeprom[..pref_idx]);
        assert_eq!(st.eeprom_out[pref_idx], erased_byte);
        assert_eq!(decode_boot_pref(st.eeprom_out[pref_idx]), None);

        // 2. Subsequent normal boot reverts to newest Slot B (with IWDG armed) and avoids EEPROM writes.
        let (st2, _) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(st.eeprom_out),
                eeprom_erased_byte: Some(erased_byte),
                ..FaultInjection::default()
            },
        );
        assert_eq!(st2.eeprom_erases, 0);
        assert_eq!(st2.eeprom_writes, 0);
        assert_eq!(&st2.eeprom_out[..pref_idx], &eeprom[..pref_idx]);

        // 3. Selecting newer Slot B explicitly boots Slot B WITH IWDG armed and clears EEPROM.
        let (st3, _) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: Some(4000),
                expect_iwdg: true,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(eeprom),
                eeprom_erased_byte: Some(erased_byte),
                boot_slot_reqs: vec![BootSlotSet { slot: 1, seq: 2 }],
                ..FaultInjection::default()
            },
        );
        assert!(st3.boot_slot_acks.iter().all(|ack| {
            ack.slot == 1
                && ack.seq == 2
                && ack.status == BootSlotStatus::Ok
                && ack.valid_mask == 0b11
        }));
        assert_eq!(st3.eeprom_out[pref_idx], erased_byte);
        assert_eq!(decode_boot_pref(st3.eeprom_out[pref_idx]), None);
    }
}

#[test]
fn eeprom_duplicate_invalid_protected_and_ota_override() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let single = build_factory_image(&loader, 1, &app_a);
    let mut dual = build_factory_image(&loader, 1, &app_a);
    let slot_b_v2 = pkg(SlotId::B, 2, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v2);
    let pref_idx = BOOT_PREF_OFFSET as usize;

    // 1. Duplicate write (Slot A already stored in EEPROM): skip write, only 1 erase on consume.
    let mut dup_eeprom = [0x5au8; EEPROM_BYTES];
    dup_eeprom[pref_idx] = encode_boot_pref(SlotId::A);
    let (dup_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(dup_eeprom),
            boot_slot_reqs: vec![BootSlotSet { slot: 0, seq: 3 }],
            ..FaultInjection::default()
        },
    );
    assert_eq!(dup_st.eeprom_writes, 0);
    assert_eq!(dup_st.eeprom_erases, 1); // single byte erase to consume after boot ack
    assert_eq!(&dup_st.eeprom_out[..pref_idx], &dup_eeprom[..pref_idx]);
    assert!(dup_st.boot_slot_acks.iter().all(|ack| {
        ack.slot == 0 && ack.seq == 3 && ack.status == BootSlotStatus::Ok && ack.valid_mask == 0b11
    }));

    // 2. Invalid/empty slot B and out-of-range slot 2 on single-slot image reply InvalidSlot.
    let mut eeprom = [0x5au8; EEPROM_BYTES];
    eeprom[pref_idx] = 0xff;
    let (inv_st, _) = run_emulation_inner(
        &single,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(eeprom),
            boot_slot_reqs: vec![
                BootSlotSet { slot: 1, seq: 4 },
                BootSlotSet { slot: 2, seq: 5 },
            ],
            ..FaultInjection::default()
        },
    );
    assert_eq!(inv_st.eeprom_erases, 0);
    assert_eq!(inv_st.eeprom_writes, 0);
    assert_eq!(inv_st.boot_slot_acks.len(), 6);
    assert_eq!(inv_st.boot_slot_acks[0].status, BootSlotStatus::InvalidSlot);
    assert_eq!(inv_st.boot_slot_acks[0].seq, 4);
    assert_eq!(inv_st.boot_slot_acks[0].valid_mask, 0b01);
    assert_eq!(inv_st.boot_slot_acks[3].status, BootSlotStatus::InvalidSlot);
    assert_eq!(inv_st.boot_slot_acks[3].seq, 5);
    assert_eq!(inv_st.boot_slot_acks[3].valid_mask, 0b01);

    // 3. Unprotected production loader replies WriteProtected and does not touch EEPROM.
    let (prot_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: None,
            cut_at_halfword: None,
            protected: false,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(eeprom),
            boot_slot_reqs: vec![BootSlotSet { slot: 0, seq: 6 }],
            ..FaultInjection::default()
        },
    );
    assert_eq!(prot_st.eeprom_erases, 0);
    assert_eq!(prot_st.eeprom_writes, 0);
    assert!(prot_st.boot_slot_acks.iter().all(|ack| {
        ack.slot == 0
            && ack.seq == 6
            && ack.status == BootSlotStatus::WriteProtected
            && ack.valid_mask == 0b11
    }));

    // 4. OTA install clears pending EEPROM Slot B preference and boots newest v3 in Slot A.
    let v3_slots: Slots = [pkg(SlotId::A, 3, &app_a), pkg(SlotId::B, 3, &app_b)];
    let mut pending_b = [0x5au8; EEPROM_BYTES];
    pending_b[pref_idx] = encode_boot_pref(SlotId::B);
    let (ota_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: Some(&v3_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(pending_b),
            ..FaultInjection::default()
        },
    );
    assert_eq!(ota_st.writes, 2048);
    assert_eq!(decode_boot_pref(ota_st.eeprom_out[pref_idx]), None);
    assert_eq!(&ota_st.eeprom_out[..pref_idx], &pending_b[..pref_idx]);
}

#[test]
fn interrupted_reselection_and_non_erased_overwrite_safety() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let mut dual = build_factory_image(&loader, 1, &app_a);
    dual[LOADER_SIZE + SLOT_SIZE..].copy_from_slice(&pkg(SlotId::B, 2, &app_b));
    let pref_idx = BOOT_PREF_OFFSET as usize;

    // 1. Power cut after erasing an unconsumed Slot A choice and before programming
    // Slot B leaves an erased byte (tested for both 0xFF and 0xAA) and cannot revive Slot A.
    for erased_byte in [0xffu8, 0xaa] {
        let mut eeprom = [0x5a; EEPROM_BYTES];
        eeprom[pref_idx] = encode_boot_pref(SlotId::A);
        let (cut_st, flash) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: Some(4000),
                expect_iwdg: true,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(eeprom),
                eeprom_erased_byte: Some(erased_byte),
                boot_slot_reqs: vec![BootSlotSet { slot: 1, seq: 11 }],
                eeprom_cut_after_erases: Some(1),
                ..FaultInjection::default()
            },
        );
        assert_eq!(flash, dual);
        assert_eq!(cut_st.eeprom_writes, 0);
        assert_eq!(&cut_st.eeprom_out[..pref_idx], &eeprom[..pref_idx]);
        assert_eq!(cut_st.eeprom_out[pref_idx], erased_byte);
        assert_eq!(decode_boot_pref(cut_st.eeprom_out[pref_idx]), None);

        // Rebooting after the cut boots default newest Slot B without touching EEPROM.
        let (reboot_st, _) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(cut_st.eeprom_out),
                eeprom_erased_byte: Some(erased_byte),
                ..FaultInjection::default()
            },
        );
        assert_eq!(reboot_st.eeprom_erases, 0);
        assert_eq!(reboot_st.eeprom_writes, 0);
    }

    // 2. Programming over a non-matching byte ALWAYS erases first — including
    // stale 0xAA on a 0xFF-erasing chip, 0xFF on a 0xAA-erasing chip, or corrupt data.
    for (initial_byte, erased_byte) in [
        (0xaau8, 0xffu8),
        (0xff, 0xaa),
        (0x00, 0xff),
        (0x55, 0xaa),
        (0x3d, 0xff),
    ] {
        let mut eeprom = [0x5a; EEPROM_BYTES];
        eeprom[pref_idx] = initial_byte;
        let (st, _) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: Some(4000),
                expect_iwdg: false,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(eeprom),
                eeprom_erased_byte: Some(erased_byte),
                boot_slot_reqs: vec![BootSlotSet { slot: 0, seq: 12 }],
                ..FaultInjection::default()
            },
        );
        // 1 erase before programming + 1 erase on consume.
        assert_eq!(
            st.eeprom_erases, 2,
            "initial={initial_byte:#04x} erased={erased_byte:#04x}"
        );
        assert_eq!(st.eeprom_writes, 1);
        assert_eq!(&st.eeprom_out[..pref_idx], &eeprom[..pref_idx]);
        assert!(st.boot_slot_acks.iter().all(|ack| {
            ack.slot == 0
                && ack.seq == 12
                && ack.status == BootSlotStatus::Ok
                && ack.valid_mask == 0b11
        }));
    }

    // 3. If erasing an old choice fails before programming a new one, the loader
    // MUST NOT program over the non-erased byte and must reply WriteFailed.
    let mut old_a = [0x5a; EEPROM_BYTES];
    old_a[pref_idx] = encode_boot_pref(SlotId::A);
    let (fail_er_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(old_a),
            boot_slot_reqs: vec![BootSlotSet { slot: 1, seq: 13 }],
            eeprom_fail_erase: true,
            ..FaultInjection::default()
        },
    );
    assert_eq!(fail_er_st.eeprom_writes, 0);
    assert!(!fail_er_st.flash_unlocked && fail_er_st.flash_ecr == 0);
    assert!(fail_er_st.boot_slot_acks.iter().all(|ack| {
        ack.slot == 1
            && ack.seq == 13
            && ack.status == BootSlotStatus::WriteFailed
            && ack.valid_mask == 0b11
    }));
}

#[test]
fn eeprom_torn_corrupt_write_error_and_recovery_overrides() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let mut dual = build_factory_image(&loader, 1, &app_a);
    let slot_b_v2 = pkg(SlotId::B, 2, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v2);
    let pref_idx = BOOT_PREF_OFFSET as usize;

    // 1. Corrupt / partial / invalid EEPROM bytes fall back to newest Slot B without writes.
    for invalid in [0x00u8, 0x3d, 0x55, 0x7c, 0xaa, 0xc2, 0xe3, 0xff] {
        let mut corrupt = [0x5au8; EEPROM_BYTES];
        corrupt[pref_idx] = invalid;
        let (reboot_st, _) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 1,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: false,
                hold_ms: None,
                expect_iwdg: true,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(corrupt),
                ..FaultInjection::default()
            },
        );
        assert_eq!(reboot_st.eeprom_erases, 0, "invalid={invalid:#04x}");
        assert_eq!(reboot_st.eeprom_writes, 0, "invalid={invalid:#04x}");
        assert_eq!(&reboot_st.eeprom_out[..pref_idx], &corrupt[..pref_idx]);
    }

    // 2. Write failure replies WriteFailed, clears FLASH_ECR, relocks flash, and boots newest Slot B.
    let mut eeprom = [0x5au8; EEPROM_BYTES];
    eeprom[pref_idx] = 0xff;
    let (fail_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(4000),
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(eeprom),
            boot_slot_reqs: vec![BootSlotSet { slot: 0, seq: 8 }],
            eeprom_fail_write: true,
            ..FaultInjection::default()
        },
    );
    assert!(!fail_st.flash_unlocked && fail_st.flash_ecr == 0);
    assert_eq!(fail_st.eeprom_out[pref_idx], 0xff);
    assert!(fail_st.boot_slot_acks.iter().all(|ack| {
        ack.slot == 0
            && ack.seq == 8
            && ack.status == BootSlotStatus::WriteFailed
            && ack.valid_mask == 0b11
    }));

    // 3. Un-clearable valid EEPROM override must NOT trap the board in Slot A; boots newest Slot B.
    let mut stuck_eeprom = [0x5au8; EEPROM_BYTES];
    stuck_eeprom[pref_idx] = encode_boot_pref(SlotId::A);
    let (stuck_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(stuck_eeprom),
            eeprom_fail_erase: true,
            ..FaultInjection::default()
        },
    );
    assert!(!stuck_st.flash_unlocked && stuck_st.flash_ecr == 0);

    // 4. Manual 2 s fallback overrides a pending Slot B EEPROM byte without erasing it.
    let mut pending_b = [0x5au8; EEPROM_BYTES];
    pending_b[pref_idx] = encode_boot_pref(SlotId::B);
    let (manual_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(2000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(pending_b),
            ..FaultInjection::default()
        },
    );
    assert_eq!(manual_st.eeprom_erases, 0);
    assert_eq!(manual_st.eeprom_writes, 0);
    assert_eq!(manual_st.eeprom_out[pref_idx], encode_boot_pref(SlotId::B));
}

#[test]
fn watchdog_recovery_discards_stale_eeprom_pref_and_rejects_boot_slot_set() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let mut dual = build_factory_image(&loader, 1, &app_a);
    let slot_a_v1 = dual[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE].to_vec();
    let slot_b_v2 = pkg(SlotId::B, 2, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v2);
    let pref_idx = BOOT_PREF_OFFSET as usize;

    // 1. Immediate watchdog reset with stale pending A or B boots fallback Slot A,
    // discards the pending byte (for both 0xFF and 0xAA erased values), preserves
    // lower 447 bytes, and ensures the next normal cold boot uses newest Slot B.
    for pending_slot in [SlotId::A, SlotId::B] {
        for erased_byte in [0xffu8, 0xaa] {
            let mut eeprom = [0x5au8; EEPROM_BYTES];
            eeprom[pref_idx] = encode_boot_pref(pending_slot);
            let (wd_st, _) = run_emulation_inner(
                &dual,
                RunConfig {
                    expected_slot: 0,
                    update_images: None,
                    cut_at_halfword: None,
                    protected: true,
                    iwdg_reset: true,
                    hold_ms: None,
                    expect_iwdg: false,
                    uart_fault_trace: false,
                },
                FaultInjection {
                    eeprom_init: Some(eeprom),
                    eeprom_erased_byte: Some(erased_byte),
                    ..FaultInjection::default()
                },
            );
            assert_eq!(wd_st.eeprom_erases, 1);
            assert_eq!(wd_st.eeprom_writes, 0);
            assert!(!wd_st.flash_unlocked && wd_st.flash_ecr == 0);
            assert_eq!(&wd_st.eeprom_out[..pref_idx], &eeprom[..pref_idx]);
            assert_eq!(wd_st.eeprom_out[pref_idx], erased_byte);
            assert_eq!(decode_boot_pref(wd_st.eeprom_out[pref_idx]), None);

            // Next normal cold boot uses newest Slot B with IWDG armed and 0 EEPROM writes.
            let (cold_st, _) = run_emulation_inner(
                &dual,
                RunConfig {
                    expected_slot: 1,
                    update_images: None,
                    cut_at_halfword: None,
                    protected: true,
                    iwdg_reset: false,
                    hold_ms: None,
                    expect_iwdg: true,
                    uart_fault_trace: false,
                },
                FaultInjection {
                    eeprom_init: Some(wd_st.eeprom_out),
                    eeprom_erased_byte: Some(erased_byte),
                    ..FaultInjection::default()
                },
            );
            assert_eq!(cold_st.eeprom_erases, 0);
            assert_eq!(cold_st.eeprom_writes, 0);
        }
    }

    // 2. Watchdog reset with an already-erased byte (0xFF or 0xAA) performs zero EEPROM writes/erases.
    for erased_byte in [0xffu8, 0xaa] {
        let mut clean = [0x5au8; EEPROM_BYTES];
        clean[pref_idx] = erased_byte;
        let (clean_st, _) = run_emulation_inner(
            &dual,
            RunConfig {
                expected_slot: 0,
                update_images: None,
                cut_at_halfword: None,
                protected: true,
                iwdg_reset: true,
                hold_ms: None,
                expect_iwdg: false,
                uart_fault_trace: false,
            },
            FaultInjection {
                eeprom_init: Some(clean),
                eeprom_erased_byte: Some(erased_byte),
                ..FaultInjection::default()
            },
        );
        assert_eq!(clean_st.eeprom_erases, 0);
        assert_eq!(clean_st.eeprom_writes, 0);
    }

    // 3. Watchdog reset with erase failure or unprotected WRPR never honors the stale pref
    // and still boots fallback Slot A without IWDG.
    let mut stale_b = [0x5au8; EEPROM_BYTES];
    stale_b[pref_idx] = encode_boot_pref(SlotId::B);
    let (fail_er_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: true,
            hold_ms: None,
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(stale_b),
            eeprom_fail_erase: true,
            ..FaultInjection::default()
        },
    );
    assert!(!fail_er_st.flash_unlocked && fail_er_st.flash_ecr == 0);
    assert_eq!(fail_er_st.eeprom_writes, 0);

    let (unprot_st, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: false,
            iwdg_reset: true,
            hold_ms: None,
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(stale_b),
            ..FaultInjection::default()
        },
    );
    assert_eq!(unprot_st.eeprom_erases, 0);
    assert_eq!(unprot_st.eeprom_writes, 0);

    // 4. Watchdog maintenance with injected BOOT_SLOT_SET (trying to force failed primary B
    // or fallback A) explicitly rejects with WriteProtected, writes nothing to EEPROM,
    // discards the stale pending preference on timeout, and boots fallback Slot A.
    let mut stale_a = [0x5au8; EEPROM_BYTES];
    stale_a[pref_idx] = encode_boot_pref(SlotId::A);
    let (wd_maint_st, after_maint) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: true,
            hold_ms: Some(4000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(stale_a),
            boot_slot_reqs: vec![
                BootSlotSet { slot: 1, seq: 21 },
                BootSlotSet { slot: 0, seq: 22 },
            ],
            ..FaultInjection::default()
        },
    );
    assert_eq!(after_maint, dual);
    assert_eq!(wd_maint_st.eeprom_writes, 0);
    assert_eq!(wd_maint_st.eeprom_erases, 1);
    assert_eq!(decode_boot_pref(wd_maint_st.eeprom_out[pref_idx]), None);
    assert_eq!(&wd_maint_st.eeprom_out[..pref_idx], &stale_a[..pref_idx]);
    assert_eq!(wd_maint_st.boot_slot_acks.len(), 6);
    assert!(
        wd_maint_st
            .boot_slot_acks
            .iter()
            .all(|ack| ack.status == BootSlotStatus::WriteProtected && ack.valid_mask == 0b11)
    );

    // Subsequent normal cold boot after watchdog maintenance timeout boots newest Slot B cleanly.
    let (after_wd_cold, _) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(wd_maint_st.eeprom_out),
            ..FaultInjection::default()
        },
    );
    assert_eq!(after_wd_cold.eeprom_erases, 0);
    assert_eq!(after_wd_cold.eeprom_writes, 0);

    // 5. Watchdog maintenance OTA still protects fallback Slot A while installing v3 into Slot B
    // and discarding any stale pending preference.
    let v3_slots: Slots = [pkg(SlotId::A, 3, &app_a), pkg(SlotId::B, 3, &app_b)];
    let (ota_wd_st, updated) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: Some(&v3_slots),
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: true,
            hold_ms: Some(4000),
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            eeprom_init: Some(stale_a),
            ..FaultInjection::default()
        },
    );
    assert_eq!(ota_wd_st.writes, 2048);
    assert_eq!(ota_wd_st.eeprom_erases, 1);
    assert_eq!(ota_wd_st.eeprom_writes, 0);
    assert_eq!(decode_boot_pref(ota_wd_st.eeprom_out[pref_idx]), None);
    assert_eq!(
        &updated[LOADER_SIZE..LOADER_SIZE + SLOT_SIZE],
        slot_a_v1.as_slice()
    );
}

#[test]
fn running_app_reports_verified_slot_and_manifest_version_including_fallback() {
    let (loader, app_a, app_b) = load_or_build_binaries();
    let mut dual = build_factory_image(&loader, 5, &app_a);
    let slot_b_v9 = pkg(SlotId::B, 9, &app_b);
    dual[LOADER_SIZE + SLOT_SIZE..LOADER_SIZE + 2 * SLOT_SIZE].copy_from_slice(&slot_b_v9);

    // Normal boot runs Slot B (v9); identity query returns exact manifest slot + version.
    let (b_st, after_b) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 1,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: None,
            expect_iwdg: true,
            uart_fault_trace: false,
        },
        FaultInjection {
            query_app_id_at_poll: Some(2),
            ..FaultInjection::default()
        },
    );
    assert_eq!(after_b, dual);
    assert_eq!(b_st.eeprom_erases, 0);
    assert_eq!(b_st.eeprom_writes, 0);
    assert_eq!(
        b_st.app_id_replies,
        vec![AppIdentity {
            slot: SlotId::B,
            version: ImageVersion::try_new(9).unwrap(),
        }]
    );

    // Manual 2 s fallback runs Slot A (v5); identity query reports Slot A v5.
    let (a_st, after_a) = run_emulation_inner(
        &dual,
        RunConfig {
            expected_slot: 0,
            update_images: None,
            cut_at_halfword: None,
            protected: true,
            iwdg_reset: false,
            hold_ms: Some(2000),
            expect_iwdg: false,
            uart_fault_trace: false,
        },
        FaultInjection {
            query_app_id_at_poll: Some(3),
            ..FaultInjection::default()
        },
    );
    assert_eq!(after_a, dual);
    assert_eq!(a_st.eeprom_erases, 0);
    assert_eq!(a_st.eeprom_writes, 0);
    assert_eq!(
        a_st.app_id_replies,
        vec![AppIdentity {
            slot: SlotId::A,
            version: ImageVersion::try_new(5).unwrap(),
        }]
    );
}
