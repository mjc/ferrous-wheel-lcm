//! Native Cortex-M0 Stage 0 recovery integration tests, Unicorn hardware
//! emulation tests against the real linked `thumbv6m-none-eabi` binaries,
//! and torn-update checks.
#![cfg(not(target_os = "none"))]
#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, VecDeque},
    env,
    ffi::OsStr,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use hk32f030m::memory::{
    EEPROM_END, EEPROM_START, FLASH_BASE, FLASH_SIZE, INITIAL_MSP, PAGE_SIZE, SRAM_BASE,
    VECTORS_LEN,
};
use hk32f030m::regs::{
    ADC1_BASE, FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, FLASH_CTRL_END, FLASH_OPTKEYR, GPIO_AFRH,
    GPIO_AFRL, GPIO_BASE, GPIO_BRR, GPIO_BSRR, GPIO_IDR, GPIO_LCKR, GPIO_MODER, GPIO_ODR,
    GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR, HK32_SWD_MODER_AF, IWDG_BASE, IWDG_KEY_RELOAD,
    IWDG_KEY_START, IWDG_KEY_UNLOCK, IWDG_SR_ADDR, RCC_BASE, RCC_END, SWD_MODER_AF, TIM1_BASE,
    USART1_BASE,
};

use hk32f030m::regs::{GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE};

use hk32f030m::regs::{
    adc1, flash, iwdg, rcc, swd_1bit_mask, swd_2bit_mask, swd_afrh_mask, swd_afrl_mask, tim1,
    usart1,
};

use lcm_protocol::recovery::ImageVersion;
use lcm_protocol::stage0::{
    APP_BASE, APP_BODY_SIZE, APP_SLOT_SIZE, APP_WRITABLE_MASK, CONFIRM_LEN, DONE_PAGE_INDEX,
    ENTER_OTA_FRAME, FRAME_PREFIX, MANIFEST_PAGE_INDEX, REQUEST_LEN, RESPONSE_LEN, STAGE0_SIZE,
};

use lcm_protocol::stage0::{
    Stage0PageIndex, Stage0Sender, Stage0Step, Stage0Storage, Stage0Transfer, Stage0WireEvent,
};

use lcm_protocol::stage0::{decode_request_payload, package_stage0_app, verify_app};
use unicorn_engine::unicorn_const::{Arch, ArmCpuModel, HookType, Mode, Prot};
use unicorn_engine::{RegisterARM, Unicorn};
use vesc_protocol::SHORT_FRAME_OVERHEAD;

use vesc_protocol::seal_short_frame;

const BODY_PAGES: u8 = MANIFEST_PAGE_INDEX;
const HALFWORDS_PER_PAGE: usize = PAGE_SIZE / 2;

const ROM: u64 = FLASH_BASE as u64;
const APP_ROM: u64 = APP_BASE as u64;
const LEGACY_SLOT_A_BASE: u64 = 0x0800_2000;
const LEGACY_SLOT_B_BASE: u64 = 0x0800_3000;
const EEPROM: u64 = EEPROM_START as u64;
const EEPROM_BYTES: usize = (EEPROM_END - EEPROM_START) as usize;
const RAM: u64 = SRAM_BASE as u64;
const SRAM_BYTES: u64 = 2_048;
const IWDG: u64 = IWDG_BASE as u64;
const ADC1: u64 = ADC1_BASE as u64;
const TIM1: u64 = TIM1_BASE as u64;
const UART: u64 = USART1_BASE as u64;
const RCC_CR: u64 = (RCC_BASE + rcc::CR) as u64;
const RCC_AHBENR: u64 = (RCC_BASE + rcc::AHBENR) as u64;
const RCC_APB2ENR: u64 = (RCC_BASE + rcc::APB2ENR) as u64;
const RCC_CSR: u64 = (RCC_BASE + rcc::CSR) as u64;
const FLASH: u64 = FLASH_CTRL_BASE as u64;
const GPIO: u64 = GPIO_BASE as u64;
const TICK: u64 = 0xe000_e010;
const TICK_RVR: u64 = 0xe000_e014;
const SCB_AIRCR: u64 = 0xe000_ed0c;
const SCB_AIRCR_SYSRESETREQ: u32 = 0x05fa_0004;
const OPT_BYTES_START: u64 = 0x1fff_f800;
const OPT_BYTES_END: u64 = 0x1fff_f818;
/// Active-low `FLASH_WRPR` protecting Stage 0 pages while keeping app slot pages writable.
const STAGE0_WRPR_PROTECTED: u32 = APP_WRITABLE_MASK;
const IWDG_SIM_RELOAD_TICKS: u32 = 3_000;
const PA1_BIT: u32 = 1 << 1;
const PA2_BIT: u32 = 1 << 2;
const PC5_BIT: u32 = 1 << 5;
const PC6_BIT: u32 = 1 << 6;
const PC7_BIT: u32 = 1 << 7;
const PD4_BIT: u32 = 1 << 4;
const HEADLIGHT_DIR_MASK: u32 = PC6_BIT | PC7_BIT;

fn target_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn target_dir(root: &Path, configured: Option<&OsStr>) -> PathBuf {
    if let Some(dir) = configured.filter(|d| !d.is_empty()) {
        let path = PathBuf::from(dir);
        return if path.is_absolute() {
            path
        } else {
            root.join(path)
        };
    }
    // Honor `--target-dir <dir>` when running `cargo test --target-dir ...`.
    if let Ok(exe) = env::current_exe() {
        for ancestor in exe.ancestors() {
            if matches!(
                ancestor.file_name().and_then(OsStr::to_str),
                Some("debug" | "release")
            ) {
                if let Some(parent) = ancestor.parent() {
                    return parent.to_path_buf();
                }
            }
        }
    }
    root.join("target")
}

fn build_stage0_bins() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    static BINS: OnceLock<(Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>)> = OnceLock::new();
    BINS.get_or_init(|| {
        let root = target_root();
        let cache = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref())
            .join("lcm-stage0-emu-cache");
        for name in ["lcm-stage0", "lcm-stage1-app"] {
            let status = Command::new("cargo")
                .current_dir(&root)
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
                .arg(&cache)
                .args(["--", "-Cllvm-args=-inline-threshold=40"])
                .status()
                .expect("run cargo rustc for Stage 0 firmware");
            assert!(status.success(), "failed to build {name}");
        }
        let release = cache.join("thumbv6m-none-eabi/release");
        for name in ["lcm-stage0", "lcm-stage1-app"] {
            let elf = release.join(name);
            let bin = release.join(format!("{name}.bin"));
            let status = Command::new("arm-none-eabi-objcopy")
                .args(["-O", "binary"])
                .arg(&elf)
                .arg(&bin)
                .status()
                .expect("run arm-none-eabi-objcopy");
            assert!(status.success(), "objcopy failed for {name}");
        }
        let stage0 = fs::read(release.join("lcm-stage0.bin")).expect("read Stage 0 binary");
        let stage1 = fs::read(release.join("lcm-stage1-app.bin")).expect("read Stage 1 binary");
        assert!(
            stage0.len() <= STAGE0_SIZE,
            "lcm-stage0.bin ({} B) exceeds STAGE0_SIZE ({STAGE0_SIZE} B)",
            stage0.len()
        );
        let mut stage0_padded = [0xffu8; STAGE0_SIZE];
        stage0_padded[..stage0.len()].copy_from_slice(&stage0);
        let stage0_padded_path = release.join("lcm-stage0-padded.bin");
        fs::write(&stage0_padded_path, stage0_padded).expect("write padded Stage 0 binary");

        let migrate_cache = cache.join("migrate");
        let migrate_release = migrate_cache.join("thumbv6m-none-eabi/release");
        let mut migrators = Vec::new();
        let rustflags = env::var("RUSTFLAGS").unwrap_or_default();
        for name in ["lcm-stage0-migrate", "lcm-stage0-migrate-b"] {
            let mut command = Command::new("cargo");
            command
                .current_dir(&root)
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
                .arg(&migrate_cache)
                .args(["--", "-Cllvm-args=-inline-threshold=40"])
                .env("LCM_STAGE0_MIGRATE_BIN", &stage0_padded_path)
                .env(
                    "RUSTFLAGS",
                    format!("{rustflags} --cfg stage0_migrate_image").trim(),
                );
            let status = command.status().expect("run migrator cargo rustc");
            assert!(status.success(), "failed to build {name}");
            let bin = migrate_release.join(format!("{name}.bin"));
            let status = Command::new("arm-none-eabi-objcopy")
                .args(["-O", "binary"])
                .arg(migrate_release.join(name))
                .arg(&bin)
                .status()
                .expect("run arm-none-eabi-objcopy for migrator");
            assert!(status.success(), "objcopy failed for {name}");
            migrators.push(fs::read(bin).expect("read migrator binary"));
        }
        (stage0, stage1, migrators.remove(0), migrators.remove(0))
    })
    .clone()
}

fn pad_stage0(stage0: &[u8]) -> [u8; STAGE0_SIZE] {
    assert!(stage0.len() <= STAGE0_SIZE);
    let mut padded = [0xffu8; STAGE0_SIZE];
    padded[..stage0.len()].copy_from_slice(stage0);
    padded
}

fn vesc_packet(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; payload.len() + SHORT_FRAME_OVERHEAD];
    out[2..2 + payload.len()].copy_from_slice(payload);
    assert!(seal_short_frame(&mut out));
    out
}

fn parked_refloat_reply() -> Vec<u8> {
    vesc_packet(&[36, 101, 24, 11, 0, 0, 0, 0, 0, 0, 2, 88, 90, 15, 50])
}

fn build_flash_image(stage0: &[u8], app_slot: &[u8; APP_SLOT_SIZE]) -> [u8; FLASH_SIZE] {
    let mut flash = [0xffu8; FLASH_SIZE];
    flash[..stage0.len()].copy_from_slice(stage0);
    flash[STAGE0_SIZE..STAGE0_SIZE + APP_SLOT_SIZE].copy_from_slice(app_slot);
    flash
}

fn body(seed: u8) -> Vec<u8> {
    let mut b = vec![0xff; VECTORS_LEN + 96];
    b[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    b[4..8].copy_from_slice(&((APP_BASE + VECTORS_LEN as u32 + 8 + 1) | 1).to_le_bytes());
    b[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(lcm_protocol::stage0::STAGE1_APP_MARKER);
    for (i, x) in b[VECTORS_LEN + 8..].iter_mut().enumerate() {
        *x = seed.wrapping_add(i as u8);
    }
    b
}

fn image(version: u32, seed: u8) -> [u8; APP_SLOT_SIZE] {
    package_stage0_app(ImageVersion::try_new(version).unwrap(), &body(seed)).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Erase { replace: usize },
    Program { replace: usize, halfword: usize },
}

struct SimFlash {
    slot: [u8; APP_SLOT_SIZE],
    replace_count: usize,
    cut: Option<Cut>,
    cut_hit: bool,
}
impl SimFlash {
    fn new(slot: [u8; APP_SLOT_SIZE], cut: Option<Cut>) -> Self {
        Self {
            slot,
            replace_count: 0,
            cut,
            cut_hit: false,
        }
    }
    fn page_offset(page: Stage0PageIndex) -> usize {
        usize::from(page.as_u8()) * PAGE_SIZE
    }
}
impl Stage0Storage for SimFlash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.slot
    }
    fn replace_page(&mut self, page: Stage0PageIndex, data: &[u8; PAGE_SIZE]) -> bool {
        let call = self.replace_count;
        self.replace_count += 1;
        let off = Self::page_offset(page);
        self.slot[off..off + PAGE_SIZE].fill(0xff);
        if self.cut == Some(Cut::Erase { replace: call }) {
            self.cut_hit = true;
            return false;
        }
        for h in 0..HALFWORDS_PER_PAGE {
            if self.cut
                == Some(Cut::Program {
                    replace: call,
                    halfword: h,
                })
            {
                self.cut_hit = true;
                return false;
            }
            let i = off + h * 2;
            self.slot[i..i + 2].copy_from_slice(&data[h * 2..h * 2 + 2]);
        }
        true
    }
}

fn response(sender: &Stage0Sender, transfer: &Stage0Transfer) -> [u8; 144] {
    let mut req = [0; 16];
    transfer.request_into(&mut req);
    let mut r = [0; 144];
    assert!(sender.respond(&req, &mut r).unwrap());
    r
}

fn install(flash: &mut SimFlash, src: &[u8; APP_SLOT_SIZE]) -> Stage0Step {
    let sender = Stage0Sender::new(*src).unwrap();
    let mut transfer = Stage0Transfer::new(verify_app(&flash.slot));
    let mut r = response(&sender, &transfer);
    let mut step = transfer.accept_in_place(flash, &mut r);
    if step == Stage0Step::Failed {
        return step;
    }
    assert_eq!(step, Stage0Step::Request(Stage0PageIndex::FIRST));
    for _ in 0..BODY_PAGES {
        let mut r = response(&sender, &transfer);
        step = transfer.accept_in_place(flash, &mut r);
        if step == Stage0Step::Failed {
            break;
        }
    }
    step
}

fn interrupted(
    old: &[u8; APP_SLOT_SIZE],
    new: &[u8; APP_SLOT_SIZE],
    cut: Cut,
) -> [u8; APP_SLOT_SIZE] {
    let mut flash = SimFlash::new(*old, Some(cut));
    let _ = install(&mut flash, new);
    assert!(flash.cut_hit, "cut point was not reached: {cut:?}");
    flash.slot
}

// ============================================================================
// Unicorn Cortex-M0 Hardware Emulation Harness for Stage 0 / Stage 1 / Migrator
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunMode {
    /// Boot Stage 0 from `0x0800_0000` and optionally transition to Stage 1 at `0x0800_0800`.
    Stage0,
    /// Boot `lcm-stage0-migrate` directly from legacy Slot A (`0x0800_2000`).
    Migrator,
    /// Boot `lcm-stage0-migrate-b` directly from legacy Slot B (`0x0800_3000`).
    MigratorB,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopReason {
    RefloatPollsReached,
    PowerOff,
    SysResetReq,
    PowerCut,
    IwdgExpired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlashCut {
    /// Cut power immediately after page erase `replace` completes (`0` = manifest invalidation,
    /// `1..=111` = body pages `0..=110`, `112` = manifest commit).
    Erase { replace: usize },
    /// Cut power immediately after committing `halfwords` halfwords (`1..=64`) of page `replace`.
    Program { replace: usize, halfwords: usize },
}

struct EmuConfig {
    mode: RunMode,
    reset_csr: u32,
    wrpr: u32,
    hold_ms: u32,
    sender_image: Option<[u8; APP_SLOT_SIZE]>,
    allow_flash_writes: bool,
    writable_flash_range: Range<u64>,
    cut: Option<FlashCut>,
    stop_after_refloat_polls: Option<usize>,
    inject_enter_ota_at_poll: Option<usize>,
    adc_charge_raw: u16,
    adc_batt_raw: u16,
    iwdg_already_armed: bool,
    stop_on_iwdg_expire: bool,
    max_insns: usize,
}

impl EmuConfig {
    fn stage0_cold_boot() -> Self {
        Self {
            mode: RunMode::Stage0,
            reset_csr: 0,
            wrpr: STAGE0_WRPR_PROTECTED,
            hold_ms: 1,
            sender_image: None,
            allow_flash_writes: false,
            writable_flash_range: APP_ROM..ROM + FLASH_SIZE as u64,
            cut: None,
            stop_after_refloat_polls: Some(8),
            inject_enter_ota_at_poll: None,
            adc_charge_raw: 0,
            adc_batt_raw: 3_200,
            iwdg_already_armed: false,
            stop_on_iwdg_expire: false,
            max_insns: 40_000_000,
        }
    }

    fn migrator() -> Self {
        Self {
            mode: RunMode::Migrator,
            reset_csr: 0,
            wrpr: u32::MAX,
            hold_ms: 0,
            sender_image: None,
            allow_flash_writes: true,
            writable_flash_range: ROM..APP_ROM,
            cut: None,
            stop_after_refloat_polls: None,
            inject_enter_ota_at_poll: None,
            adc_charge_raw: 0,
            adc_batt_raw: 3_200,
            iwdg_already_armed: false,
            stop_on_iwdg_expire: false,
            max_insns: 10_000_000,
        }
    }

    fn migrator_b() -> Self {
        let mut config = Self::migrator();
        config.mode = RunMode::MigratorB;
        config
    }
}

struct EmuState {
    mode: RunMode,
    wrpr: u32,
    allow_flash_writes: bool,
    writable_flash_range: Range<u64>,
    cut: Option<FlashCut>,
    cut_hit: bool,
    held_ticks: u32,
    ticks: u32,
    in_stage1: bool,
    stage0_min_sp: u64,
    stage1_min_sp: u64,
    migrator_min_sp: u64,
    ramcode_max_offset: u64,
    rcc_ahbenr: u32,
    rcc_apb2enr: u32,
    csr_cleared: bool,
    // Watchdog state
    iwdg_enabled: bool,
    stop_on_iwdg_expire: bool,
    iwdg_unlocked: bool,
    iwdg_prescaler: Option<u32>,
    iwdg_reload: Option<u32>,
    iwdg_sr_busy_reads: u8,
    iwdg_sr_cleared_seen: bool,
    iwdg_initial_reload_seen: bool,
    iwdg_ticks_remaining: u32,
    stage1_iwdg_pets: usize,
    migrator_iwdg_pets: usize,
    power_off_iwdg_pets: usize,
    // GPIO & board state
    lckr: HashMap<u64, Vec<u32>>,
    lckr_reads: HashMap<u64, usize>,
    locked_ports: HashMap<u32, bool>,
    pc5_reset_seen: bool,
    pc5_output_verified: bool,
    headlight_cleared: bool,
    headlight_enables: usize,
    ws2812_writes: usize,
    stage1_led_on_writes: usize,
    power_latched: bool,
    power_off_seen: bool,
    // TIM1 state
    tim1_psc: Option<u32>,
    tim1_arr: Option<u32>,
    tim1_enabled: bool,
    tim1_ccr2_values: Vec<u32>,
    // ADC1 state
    adc_cr: u32,
    adc_cfgr2: u32,
    adc_chselr: u32,
    adc_charge_raw: u16,
    adc_batt_raw: u16,
    adc_calibrated: bool,
    adc_enabled: bool,
    adc_reads: usize,
    // Flash & EEPROM controller state
    flash_sr: u32,
    flash_cr: u32,
    flash_ar: u32,
    flash_ecr: u32,
    wrpr_reads: usize,
    flash_key1_seen: bool,
    flash_unlocked: bool,
    erase_count: usize,
    halfword_writes: usize,
    current_page_halfwords: usize,
    eeprom_reads: usize,
    eeprom_erases: usize,
    eeprom_writes: usize,
    // UART & protocol state
    tx: Vec<u8>,
    rdr: Option<u8>,
    rx: VecDeque<u8>,
    sender: Option<Stage0Sender>,
    recovery_requests: usize,
    ignored_recovery_polls: usize,
    confirms: Vec<u32>,
    refloat_polls: usize,
    other_vesc_frames: usize,
    stop_after_refloat_polls: Option<usize>,
    inject_enter_ota_at_poll: Option<usize>,
    stop_reason: Option<StopReason>,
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
}

struct EmuResult {
    flash: [u8; FLASH_SIZE],
    eeprom: [u8; EEPROM_BYTES],
    stop_reason: Option<StopReason>,
    stage1_entered: bool,
    stage0_stack_bytes: u64,
    stage1_stack_bytes: u64,
    migrator_stack_bytes: u64,
    ramcode_bytes: u64,
    csr_cleared: bool,
    iwdg_enabled: bool,
    iwdg_prescaler: Option<u32>,
    iwdg_reload: Option<u32>,
    iwdg_sr_cleared_seen: bool,
    iwdg_initial_reload_seen: bool,
    stage1_iwdg_pets: usize,
    migrator_iwdg_pets: usize,
    power_off_iwdg_pets: usize,
    power_latched: bool,
    power_off_seen: bool,
    gpioa_locked: bool,
    gpiob_locked: bool,
    pc5_output_verified: bool,
    tim1_enabled: bool,
    tim1_psc: Option<u32>,
    tim1_arr: Option<u32>,
    tim1_ccr2_values: Vec<u32>,
    headlight_enables: usize,
    ws2812_writes: usize,
    stage1_led_on_writes: usize,
    adc_reads: usize,
    eeprom_reads: usize,
    eeprom_erases: usize,
    eeprom_writes: usize,
    wrpr_reads: usize,
    erase_count: usize,
    halfword_writes: usize,
    recovery_requests: usize,
    ignored_recovery_polls: usize,
    confirms: Vec<u32>,
    refloat_polls: usize,
    other_vesc_frames: usize,
    cut_hit: bool,
    rcc_apb2enr: u32,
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

fn wrpr_allows_page(wrpr: u32, addr: u64) -> bool {
    if !(ROM..ROM + FLASH_SIZE as u64).contains(&addr) {
        return false;
    }
    let page_idx = ((addr - ROM) / PAGE_SIZE as u64) as u32;
    let group_bit = page_idx / 4;
    (wrpr & (1u32 << group_bit)) != 0
}

fn advance_sim_tick(uc: &mut Unicorn<'_, EmuState>, countflag: bool) -> bool {
    let st = uc.get_data_mut();
    st.ticks += 1;
    if countflag && st.iwdg_enabled {
        if st.iwdg_ticks_remaining == 0 {
            if st.stop_on_iwdg_expire {
                st.stop_reason = Some(StopReason::IwdgExpired);
                let _ = uc.emu_stop();
                return false;
            }
            return fail_hook(uc, "IWDG counter expired (warm reset triggered)".to_owned());
        }
        st.iwdg_ticks_remaining -= 1;
    }
    true
}

fn run_unicorn(flash_in: &[u8; FLASH_SIZE], cfg: EmuConfig) -> EmuResult {
    let entry_base = match cfg.mode {
        RunMode::Stage0 => ROM,
        RunMode::Migrator => LEGACY_SLOT_A_BASE,
        RunMode::MigratorB => LEGACY_SLOT_B_BASE,
    };
    let base_off = (entry_base - ROM) as usize;
    let sp = u32::from_le_bytes(flash_in[base_off..base_off + 4].try_into().unwrap());
    let pc = u32::from_le_bytes(flash_in[base_off + 4..base_off + 8].try_into().unwrap());
    assert_eq!(sp, INITIAL_MSP, "entry vector SP must equal INITIAL_MSP");

    let mut lckr = HashMap::new();
    for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
        lckr.insert(u64::from(port + GPIO_LCKR), Vec::new());
    }

    let sender = cfg
        .sender_image
        .map(|img| Stage0Sender::new(img).expect("valid Stage 0 sender image"));

    let state = EmuState {
        mode: cfg.mode,
        wrpr: cfg.wrpr,
        allow_flash_writes: cfg.allow_flash_writes,
        writable_flash_range: cfg.writable_flash_range,
        cut: cfg.cut,
        cut_hit: false,
        held_ticks: cfg.hold_ms,
        ticks: 0,
        in_stage1: false,
        stage0_min_sp: u64::from(sp),
        stage1_min_sp: u64::from(INITIAL_MSP),
        migrator_min_sp: u64::from(sp),
        ramcode_max_offset: 0,
        rcc_ahbenr: 0,
        rcc_apb2enr: 0,
        csr_cleared: false,
        iwdg_enabled: cfg.iwdg_already_armed,
        stop_on_iwdg_expire: cfg.stop_on_iwdg_expire,
        iwdg_unlocked: false,
        iwdg_prescaler: None,
        iwdg_reload: None,
        iwdg_sr_busy_reads: 0,
        iwdg_sr_cleared_seen: false,
        iwdg_initial_reload_seen: false,
        iwdg_ticks_remaining: IWDG_SIM_RELOAD_TICKS,
        stage1_iwdg_pets: 0,
        migrator_iwdg_pets: 0,
        power_off_iwdg_pets: 0,
        lckr,
        lckr_reads: HashMap::new(),
        locked_ports: HashMap::new(),
        pc5_reset_seen: false,
        pc5_output_verified: false,
        headlight_cleared: false,
        headlight_enables: 0,
        ws2812_writes: 0,
        stage1_led_on_writes: 0,
        power_latched: false,
        power_off_seen: false,
        tim1_psc: None,
        tim1_arr: None,
        tim1_enabled: false,
        tim1_ccr2_values: Vec::new(),
        adc_cr: 0,
        adc_cfgr2: 0,
        adc_chselr: 0,
        adc_charge_raw: cfg.adc_charge_raw,
        adc_batt_raw: cfg.adc_batt_raw,
        adc_calibrated: false,
        adc_enabled: false,
        adc_reads: 0,
        flash_sr: 0,
        flash_cr: flash::CR_LOCK,
        flash_ar: 0,
        flash_ecr: 0,
        wrpr_reads: 0,
        flash_key1_seen: false,
        flash_unlocked: false,
        erase_count: 0,
        halfword_writes: 0,
        current_page_halfwords: 0,
        eeprom_reads: 0,
        eeprom_erases: 0,
        eeprom_writes: 0,
        tx: Vec::new(),
        rdr: None,
        rx: VecDeque::new(),
        sender,
        recovery_requests: 0,
        ignored_recovery_polls: 0,
        confirms: Vec::new(),
        refloat_polls: 0,
        other_vesc_frames: 0,
        stop_after_refloat_polls: cfg.stop_after_refloat_polls,
        inject_enter_ota_at_poll: cfg.inject_enter_ota_at_poll,
        stop_reason: None,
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

    let eeprom_seed = [0xffu8; EEPROM_BYTES];
    cpu.mem_write(EEPROM, &eeprom_seed)
        .expect("seed simulated EEPROM");
    cpu.mem_write(ROM, flash_in).expect("load flash image");
    cpu.reg_write(RegisterARM::SP, u64::from(sp))
        .expect("init SP");

    put_u32(&mut cpu, RCC_CR, rcc::CR_HSION | rcc::CR_HSIRDY);
    put_u32(&mut cpu, RCC_CSR, cfg.reset_csr);
    put_u32(&mut cpu, FLASH + u64::from(flash::WRPR), cfg.wrpr);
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

    // Hardware safety trap: ZERO Option Byte reads (`0x1FFF_F800..0x1FFF_F818`).
    cpu.add_mem_hook(
        HookType::MEM_READ,
        OPT_BYTES_START,
        OPT_BYTES_END - 1,
        |uc, _mem_type, addr, _size, _value| {
            fail_hook(uc, format!("forbidden Option Byte read at {addr:#x}"))
        },
    )
    .expect("add option-byte read hook");

    // Hardware safety trap: `.ramcode` executing in SRAM must NEVER read main flash
    // (catches LLVM substituting a flash pointer for the SRAM page buffer).
    cpu.add_mem_hook(
        HookType::MEM_READ,
        ROM,
        ROM + FLASH_SIZE as u64 - 1,
        |uc, _mem_type, addr, _size, _value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            if (RAM..RAM + SRAM_BYTES as u64).contains(&pc_now) {
                return fail_hook(
                    uc,
                    format!(
                        "forbidden main-flash data read at {addr:#x} from SRAM .ramcode pc={pc_now:#x}"
                    ),
                );
            }
            true
        },
    )
    .expect("add ramcode flash-read trap");

    // Track EEPROM reads and forbid out-of-range EEPROM accesses.
    cpu.add_mem_hook(
        HookType::MEM_READ,
        EEPROM,
        EEPROM + 4_095,
        |uc, _mem_type, addr, size, _value| {
            let end = addr + size as u64;
            if end > u64::from(EEPROM_END) {
                return fail_hook(
                    uc,
                    format!("out-of-bounds EEPROM read at {addr:#x} size={size}"),
                );
            }
            uc.get_data_mut().eeprom_reads += 1;
            true
        },
    )
    .expect("add eeprom read hook");

    // Peripheral register read hook.
    cpu.add_mem_hook(
        HookType::MEM_READ,
        0x4000_0000,
        0xe000_ffff,
        |uc, _mem_type, addr, _size, _value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            let st = uc.get_data_mut();
            if st.mode == RunMode::Stage0 && (APP_ROM..ROM + FLASH_SIZE as u64).contains(&pc_now) {
                if st.iwdg_enabled && !st.iwdg_initial_reload_seen {
                    return fail_hook(
                        uc,
                        "IWDG armed without completing initial reload after SR clear".to_owned(),
                    );
                }
                st.in_stage1 = true;
            }
            if addr == TICK {
                let flag = if st.rdr.is_none() || st.ticks.is_multiple_of(12) {
                    0x1_0005
                } else {
                    5
                };
                put_u32(uc, addr, flag);
                return advance_sim_tick(uc, flag & 0x1_0000 != 0);
            } else if addr == u64::from(GPIOC_BASE + GPIO_IDR) {
                let pressed = !st.in_stage1 && st.ticks < st.held_ticks;
                // PC3 is active-low (0 = pressed, bit 3 = released).
                put_u32(uc, addr, if pressed { 0 } else { 1 << 3 });
            } else if addr == UART + u64::from(usart1::ISR) {
                let sr = usart1::ISR_TXE
                    | usart1::ISR_TC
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
                put_u32(uc, addr, u32::from(byte));
            } else if addr == ADC1 + u64::from(adc1::ISR) {
                put_u32(uc, addr, adc1::ISR_ADRDY | adc1::ISR_EOC);
            } else if addr == ADC1 + u64::from(adc1::CR) {
                let cr = st.adc_cr;
                put_u32(uc, addr, cr);
            } else if addr == ADC1 + u64::from(adc1::CFGR2) {
                let cfgr2 = st.adc_cfgr2;
                put_u32(uc, addr, cfgr2);
            } else if addr == ADC1 + u64::from(adc1::DR) {
                st.adc_reads += 1;
                let sample = if st.adc_chselr & adc1::CHSEL_4 != 0 {
                    st.adc_charge_raw
                } else {
                    st.adc_batt_raw
                };
                put_u32(uc, addr, u32::from(sample & 0x0fff));
            } else if addr == FLASH + u64::from(flash::SR) {
                let sr = st.flash_sr;
                put_u32(uc, addr, sr);
            } else if addr == FLASH + u64::from(flash::CR) {
                let cr = if st.flash_unlocked {
                    st.flash_cr
                } else {
                    flash::CR_LOCK
                };
                put_u32(uc, addr, cr);
            } else if addr == FLASH + u64::from(flash::ECR) {
                let ecr = st.flash_ecr;
                put_u32(uc, addr, ecr);
            } else if addr == FLASH + u64::from(flash::WRPR) {
                st.wrpr_reads += 1;
                let wrpr = st.wrpr;
                put_u32(uc, addr, wrpr);
            } else if addr == u64::from(IWDG_SR_ADDR) {
                if st.iwdg_sr_busy_reads > 0 {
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
                // STM32F0/HK32 hardware may return LCKK=0 on read 1 and LCKK=1 on read 2.
                let locked = *count >= 2 && seq == [0x0001_00ff, 0x0000_00ff, 0x0001_00ff];
                if locked {
                    if let Some(port) = gpio_port_for_addr(addr) {
                        st.locked_ports.insert(port, true);
                    }
                }
                put_u32(uc, addr, if locked { 0x0001_00ff } else { 0 });
            }
            true
        },
    )
    .expect("add peripheral read hook");

    // Global memory write hook enforcing all hardware safety traps.
    cpu.add_mem_hook(
        HookType::MEM_WRITE,
        0,
        u64::from(u32::MAX),
        |uc, _mem_type, addr, size, value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            let sp_now = uc.reg_read(RegisterARM::SP).expect("read SP");
            let val32 = value as u32;
            let mode = uc.get_data().mode;
            if mode == RunMode::Stage0 && (APP_ROM..ROM + FLASH_SIZE as u64).contains(&pc_now) {
                uc.get_data_mut().in_stage1 = true;
            }
            let in_stage1 = uc.get_data().in_stage1;

            // Trap 1: Option Bytes & FLASH_OPTKEYR strictly forbidden everywhere.
            if (OPT_BYTES_START..OPT_BYTES_END).contains(&addr) {
                return fail_hook(uc, format!("forbidden Option Byte write at {addr:#x}"));
            }
            if addr == u64::from(FLASH_OPTKEYR) {
                return fail_hook(uc, format!("forbidden FLASH_OPTKEYR write val={val32:#x}"));
            }

            // Trap 2: Stage 1 peripheral isolation rules.
            if in_stage1 {
                if (RCC_BASE..RCC_END).contains(&(addr as u32)) {
                    if addr == RCC_APB2ENR {
                        let allowed =
                            rcc::APB2ENR_USART1 | rcc::APB2ENR_TIM1 | rcc::APB2ENR_ADC1;
                        if val32 & !allowed != 0 {
                            return fail_hook(
                                uc,
                                format!("Stage 1 wrote disallowed RCC_APB2ENR bits: {val32:#x}"),
                            );
                        }
                        if val32 & rcc::APB2ENR_USART1 == 0 {
                            return fail_hook(
                                uc,
                                format!("Stage 1 disabled USART1 clock in RCC_APB2ENR: {val32:#x}"),
                            );
                        }
                        uc.get_data_mut().rcc_apb2enr = val32;
                        return true;
                    }
                    if addr == RCC_AHBENR && val32 == uc.get_data().rcc_ahbenr {
                        // `enable_clocks(AhbClocks::empty(), ...)` performs a no-op modify on AHBENR.
                        return true;
                    }
                    return fail_hook(
                        uc,
                        format!("Stage 1 RCC write forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
                if addr == TICK || addr == TICK_RVR {
                    return fail_hook(
                        uc,
                        format!("Stage 1 SysTick reinit forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
                if addr == UART + u64::from(usart1::CR1) || addr == UART + u64::from(usart1::BRR) {
                    return fail_hook(
                        uc,
                        format!("Stage 1 USART1 reinit forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
            } else if addr == RCC_AHBENR {
                uc.get_data_mut().rcc_ahbenr = val32;
            } else if addr == RCC_APB2ENR {
                uc.get_data_mut().rcc_apb2enr = val32;
            }

            // Trap 3: GPIO SWD preservation, PC5 strictly LOW, and post-LCKR lock enforcement.
            if let Some(port) = gpio_port_for_addr(addr) {
                let offset = (addr as u32) - port;
                if offset == GPIO_ODR {
                    return fail_hook(
                        uc,
                        format!("GPIOx_ODR write forbidden: port={port:#x} val={val32:#x}"),
                    );
                }
                let is_config_reg = matches!(
                    offset,
                    GPIO_MODER
                        | GPIO_OTYPER
                        | GPIO_OSPEEDR
                        | GPIO_PUPDR
                        | GPIO_AFRL
                        | GPIO_AFRH
                        | GPIO_LCKR
                );
                if is_config_reg {
                    if in_stage1 {
                        return fail_hook(
                            uc,
                            format!(
                                "Stage 1 GPIO config write forbidden after LCKR lock: addr={addr:#x} val={val32:#x}"
                            ),
                        );
                    }
                    if uc.get_data().locked_ports.get(&port).copied().unwrap_or(false) {
                        return fail_hook(
                            uc,
                            format!(
                                "GPIO config write on already-locked port {port:#x}: offset={offset:#x} val={val32:#x}"
                            ),
                        );
                    }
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
                                            "PC5 configured to unexpected mode ({pc5_mode:#04b}); expected output"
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
                        if set_mask & swd_1bit_mask(port) != 0
                            || reset_mask & swd_1bit_mask(port) != 0
                        {
                            return fail_hook(
                                uc,
                                format!("SWD BSRR modified on port {port:#x}: {val32:#x}"),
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
                        } else if port == GPIOA_BASE {
                            let st = uc.get_data_mut();
                            if set_mask & PA2_BIT != 0 {
                                st.power_latched = true;
                            }
                            if reset_mask & PA2_BIT != 0 {
                                st.power_off_seen = true;
                            }
                            if in_stage1 && reset_mask & PA1_BIT != 0 {
                                st.stage1_led_on_writes += 1;
                            }
                        } else if port == GPIOD_BASE && in_stage1 && set_mask & PD4_BIT != 0 {
                            uc.get_data_mut().ws2812_writes += 1;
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
                        } else if port == GPIOA_BASE {
                            let st = uc.get_data_mut();
                            if val32 & PA2_BIT != 0 {
                                st.power_off_seen = true;
                            }
                            if in_stage1 && val32 & PA1_BIT != 0 {
                                st.stage1_led_on_writes += 1;
                            }
                        } else if port == GPIOD_BASE && in_stage1 && val32 & PD4_BIT != 0 {
                            uc.get_data_mut().ws2812_writes += 1;
                        }
                    }
                    GPIO_LCKR => {
                        uc.get_data_mut().lckr.get_mut(&addr).unwrap().push(val32);
                    }
                    _ => {}
                }
                return true;
            }

            // SRAM bounds & stack watermark measurement.
            if (RAM..RAM + 4_096).contains(&addr) {
                let st = uc.get_data_mut();
                if addr + size as u64 > RAM + SRAM_BYTES {
                    return fail_hook(
                        uc,
                        format!(
                            "SRAM overflow: addr={addr:#x} size={size} limit={:#x}",
                            RAM + SRAM_BYTES
                        ),
                    );
                }
                match st.mode {
                    RunMode::Migrator | RunMode::MigratorB => {
                        st.migrator_min_sp = st.migrator_min_sp.min(sp_now);
                        if addr < RAM + 256 && sp_now >= RAM + 256 {
                            st.ramcode_max_offset =
                                st.ramcode_max_offset.max(addr + size as u64 - RAM);
                        }
                    }
                    RunMode::Stage0 if in_stage1 => {
                        st.stage1_min_sp = st.stage1_min_sp.min(sp_now);
                    }
                    RunMode::Stage0 => {
                        st.stage0_min_sp = st.stage0_min_sp.min(sp_now);
                        if addr < RAM + 256 && sp_now >= RAM + 256 {
                            st.ramcode_max_offset =
                                st.ramcode_max_offset.max(addr + size as u64 - RAM);
                        }
                    }
                }
                if sp_now < RAM {
                    return fail_hook(uc, format!("stack underflow below SRAM: sp={sp_now:#x}"));
                }
                return true;
            }

            // RCC_CSR flag clear.
            if addr == RCC_CSR && (val32 & rcc::CSR_RMVF != 0) {
                uc.get_data_mut().csr_cleared = true;
                return true;
            }

            // IWDG peripheral.
            if addr == IWDG {
                let st = uc.get_data_mut();
                if st.mode == RunMode::Stage0 && !in_stage1 && val32 == IWDG_KEY_START {
                    if st.iwdg_unlocked
                        || st.iwdg_prescaler.is_some()
                        || st.iwdg_reload.is_some()
                    {
                        return fail_hook(
                            uc,
                            "IWDG_KEY_START must run before unlocking/writing PR and RLR"
                                .to_owned(),
                        );
                    }
                    st.iwdg_enabled = true;
                    st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                } else if st.mode == RunMode::Stage0 && !in_stage1 && val32 == IWDG_KEY_UNLOCK {
                    if !st.iwdg_enabled {
                        return fail_hook(
                            uc,
                            "IWDG_KEY_UNLOCK must follow IWDG_KEY_START".to_owned(),
                        );
                    }
                    st.iwdg_unlocked = true;
                } else if val32 == IWDG_KEY_RELOAD {
                    if st.mode == RunMode::Stage0
                        && !in_stage1
                        && st.iwdg_enabled
                        && st.iwdg_prescaler.is_some()
                    {
                        if st.iwdg_reload.is_none() || !st.iwdg_sr_cleared_seen {
                            return fail_hook(
                                uc,
                                "Stage 0 must write PR+RLR and wait for IWDG_SR clear before initial RELOAD"
                                    .to_owned(),
                            );
                        }
                        st.iwdg_initial_reload_seen = true;
                    }
                    st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                    if matches!(st.mode, RunMode::Migrator | RunMode::MigratorB) {
                        st.migrator_iwdg_pets += 1;
                    } else if st.power_off_seen {
                        st.power_off_iwdg_pets += 1;
                        if st.power_off_iwdg_pets >= 3 {
                            st.stop_reason = Some(StopReason::PowerOff);
                            let _ = uc.emu_stop();
                        }
                    } else if in_stage1 {
                        st.stage1_iwdg_pets += 1;
                    }
                } else {
                    return fail_hook(
                        uc,
                        format!("unexpected IWDG_KR write at pc={pc_now:#x}: {val32:#x}"),
                    );
                }
                return true;
            }
            if addr == IWDG + u64::from(iwdg::PR) {
                let st = uc.get_data_mut();
                if in_stage1 || !st.iwdg_unlocked || st.iwdg_prescaler.is_some() {
                    return fail_hook(
                        uc,
                        format!("invalid IWDG_PR write at pc={pc_now:#x}: {val32:#x}"),
                    );
                }
                if val32 != iwdg::PR_DIV256 {
                    return fail_hook(uc, format!("unexpected IWDG_PR: {val32:#x}"));
                }
                st.iwdg_prescaler = Some(val32);
                st.iwdg_sr_cleared_seen = false;
                st.iwdg_sr_busy_reads = 2;
                return true;
            }
            if addr == IWDG + u64::from(iwdg::RLR) {
                let st = uc.get_data_mut();
                if in_stage1 || !st.iwdg_unlocked || st.iwdg_prescaler.is_none() {
                    return fail_hook(
                        uc,
                        format!("invalid IWDG_RLR write at pc={pc_now:#x}: {val32:#x}"),
                    );
                }
                if val32 != 1335 {
                    return fail_hook(uc, format!("unexpected IWDG_RLR: {val32:#x}"));
                }
                st.iwdg_reload = Some(val32);
                st.iwdg_sr_cleared_seen = false;
                st.iwdg_sr_busy_reads = 2;
                return true;
            }

            // SCB_AIRCR soft reset.
            if addr == SCB_AIRCR {
                if (in_stage1 || matches!(mode, RunMode::Migrator | RunMode::MigratorB))
                    && val32 == SCB_AIRCR_SYSRESETREQ
                {
                    uc.get_data_mut().stop_reason = Some(StopReason::SysResetReq);
                    let _ = uc.emu_stop();
                    return true;
                }
                return fail_hook(
                    uc,
                    format!("unexpected SCB_AIRCR write at pc={pc_now:#x}: {val32:#x}"),
                );
            }

            // TIM1 peripheral (Stage 1 only).
            if (TIM1..TIM1 + 0x400).contains(&addr) {
                if !in_stage1 {
                    return fail_hook(
                        uc,
                        format!("unexpected TIM1 write before Stage 1: addr={addr:#x} val={val32:#x}"),
                    );
                }
                let st = uc.get_data_mut();
                match (addr - TIM1) as u32 {
                    tim1::PSC => st.tim1_psc = Some(val32),
                    tim1::ARR => st.tim1_arr = Some(val32),
                    tim1::CR1 if val32 & tim1::CR1_CEN != 0 => st.tim1_enabled = true,
                    tim1::CCR2 => st.tim1_ccr2_values.push(val32),
                    _ => {}
                }
                return true;
            }

            // ADC1 peripheral (Stage 1 only).
            if (ADC1..ADC1 + 0x400).contains(&addr) {
                if !in_stage1 {
                    return fail_hook(
                        uc,
                        format!("unexpected ADC1 write before Stage 1: addr={addr:#x} val={val32:#x}"),
                    );
                }
                let st = uc.get_data_mut();
                match (addr - ADC1) as u32 {
                    adc1::CFGR2 => {
                        if st.adc_cr & adc1::CR_ADEN != 0 {
                            return fail_hook(
                                uc,
                                format!("ADC_CFGR2 written while ADEN=1: {val32:#x}"),
                            );
                        }
                        st.adc_cfgr2 = val32;
                    }
                    adc1::CR => {
                        if val32 & adc1::CR_ADDIS != 0 {
                            st.adc_cr &= !adc1::CR_ADEN;
                        }
                        if val32 & adc1::CR_ADCAL != 0 {
                            if st.adc_cr & adc1::CR_ADEN != 0 {
                                return fail_hook(
                                    uc,
                                    "ADC_CR.ADCAL started while ADEN=1".to_owned(),
                                );
                            }
                            if st.adc_cfgr2 & adc1::CFGR2_CKMODE_MASK == 0 {
                                return fail_hook(
                                    uc,
                                    "ADC_CR.ADCAL started without synchronous CKMODE clock"
                                        .to_owned(),
                                );
                            }
                            st.adc_calibrated = true;
                        }
                        if val32 & adc1::CR_ADEN != 0 {
                            st.adc_enabled = true;
                            st.adc_cr |= adc1::CR_ADEN;
                        }
                        st.adc_cr &= !(adc1::CR_ADCAL | adc1::CR_ADSTART | adc1::CR_ADDIS);
                    }
                    adc1::CHSELR => st.adc_chselr = val32,
                    _ => {}
                }
                return true;
            }

            // Flash & EEPROM controller registers.
            if (FLASH_CTRL_BASE..FLASH_CTRL_END).contains(&(addr as u32)) {
                match (addr - FLASH) as u32 {
                    flash::ACR => {
                        if in_stage1 {
                            return fail_hook(
                                uc,
                                format!("Stage 1 must not write FLASH_ACR: {val32:#x}"),
                            );
                        }
                    }
                    flash::KEYR => {
                        let st = uc.get_data_mut();
                        if val32 == flash::KEY1 {
                            st.flash_key1_seen = true;
                        } else if val32 == flash::KEY2 {
                            if !st.flash_key1_seen {
                                return fail_hook(
                                    uc,
                                    "FLASH_KEY2 written before FLASH_KEY1".to_owned(),
                                );
                            }
                            st.flash_unlocked = true;
                            st.flash_cr = 0;
                            st.flash_key1_seen = false;
                        } else {
                            st.flash_key1_seen = false;
                        }
                    }
                    flash::SR => {
                        uc.get_data_mut().flash_sr &= !(val32 & flash::SR_CLEAR_ALL);
                    }
                    flash::AR => {
                        uc.get_data_mut().flash_ar = val32;
                    }
                    flash::ECR => {
                        if val32 & flash::ECR_BPG != 0 {
                            return fail_hook(
                                uc,
                                format!("unexpected FLASH_ECR.BPG main-flash byte write: {val32:#x}"),
                            );
                        }
                        if !in_stage1 && val32 != 0 {
                            return fail_hook(
                                uc,
                                format!("unexpected FLASH_ECR write outside Stage 1: {val32:#x}"),
                            );
                        }
                        uc.get_data_mut().flash_ecr = val32;
                    }
                    flash::CR => {
                        if val32 & FLASH_CR_FORBIDDEN_MASK != 0 {
                            return fail_hook(
                                uc,
                                format!("forbidden FLASH_CR bits written: {val32:#x}"),
                            );
                        }
                        if in_stage1 && (val32 & (flash::CR_PER | flash::CR_PG) != 0) {
                            return fail_hook(
                                uc,
                                format!("Stage 1 must not set FLASH_CR PER/PG: {val32:#x}"),
                            );
                        }
                        if val32 & flash::CR_LOCK != 0 {
                            let st = uc.get_data_mut();
                            st.flash_key1_seen = false;
                            st.flash_unlocked = false;
                            st.flash_cr = flash::CR_LOCK;
                            return true;
                        }
                        uc.get_data_mut().flash_cr = val32 & !flash::CR_STRT;
                        if val32 == (flash::CR_PER | flash::CR_STRT) {
                            let (unlocked, allow, wrpr, dest, allowed_range) = {
                                let st = uc.get_data();
                                (
                                    st.flash_unlocked,
                                    st.allow_flash_writes,
                                    st.wrpr,
                                    u64::from(st.flash_ar),
                                    st.writable_flash_range.clone(),
                                )
                            };
                            if !unlocked {
                                return fail_hook(
                                    uc,
                                    "flash erase attempted while FLASH_CR.LOCK is set".to_owned(),
                                );
                            }
                            if !allow {
                                return fail_hook(
                                    uc,
                                    format!("unexpected flash erase when disallowed: {dest:#x}"),
                                );
                            }
                            if !(RAM..RAM + 256).contains(&pc_now) {
                                return fail_hook(
                                    uc,
                                    format!("flash erase not executing from .ramcode: pc={pc_now:#x}"),
                                );
                            }
                            if dest & (PAGE_SIZE as u64 - 1) != 0
                                || !allowed_range.contains(&dest)
                                || !allowed_range.contains(&(dest + PAGE_SIZE as u64 - 1))
                            {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "flash erase outside permitted range {allowed_range:#x?}: {dest:#x}"
                                    ),
                                );
                            }
                            if !wrpr_allows_page(wrpr, dest) {
                                return fail_hook(
                                    uc,
                                    format!("flash erase hit write-protected page: {dest:#x} (WRPR={wrpr:#x})"),
                                );
                            }
                            uc.mem_write(dest, &[0xff; PAGE_SIZE])
                                .expect("erase flash page");
                            let st = uc.get_data_mut();
                            let replace_idx = st.erase_count;
                            st.erase_count += 1;
                            st.current_page_halfwords = 0;
                            if st.cut == Some(FlashCut::Erase { replace: replace_idx }) {
                                st.cut_hit = true;
                                st.stop_reason = Some(StopReason::PowerCut);
                                let _ = uc.emu_stop();
                            }
                        } else if val32 & flash::CR_STRT != 0 {
                            let (unlocked, ecr, dest) = {
                                let st = uc.get_data();
                                (st.flash_unlocked, st.flash_ecr, st.flash_ar)
                            };
                            if !in_stage1 || !unlocked || (ecr & flash::ECR_EEPROM_ER == 0) {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "invalid FLASH_CR.STRT without PER or EEPROM_ER: cr={val32:#x} ecr={ecr:#x}"
                                    ),
                                );
                            }
                            if !(EEPROM_START..EEPROM_END).contains(&dest) {
                                return fail_hook(
                                    uc,
                                    format!("EEPROM erase outside 448 B EEPROM: {dest:#x}"),
                                );
                            }
                            uc.mem_write(u64::from(dest), &[0xff])
                                .expect("erase EEPROM byte");
                            uc.get_data_mut().eeprom_erases += 1;
                        }
                    }
                    _ => {}
                }
                return true;
            }

            // EEPROM region writes (`0x0C00_0000..0x0C00_01C0`).
            if (EEPROM..EEPROM + 4_096).contains(&addr) {
                let st = uc.get_data();
                if !in_stage1 {
                    return fail_hook(
                        uc,
                        format!("forbidden EEPROM write outside Stage 1 at {addr:#x} val={val32:#x}"),
                    );
                }
                if !(u64::from(EEPROM_START)..u64::from(EEPROM_END)).contains(&addr) {
                    return fail_hook(
                        uc,
                        format!("EEPROM write outside 448 B region: {addr:#x}"),
                    );
                }
                if !st.flash_unlocked || (st.flash_ecr & flash::ECR_EEPROM_BPG == 0) || size != 1 {
                    return fail_hook(
                        uc,
                        format!(
                            "invalid EEPROM byte write at {addr:#x}: unlocked={} ecr={:#x} size={size}",
                            st.flash_unlocked, st.flash_ecr
                        ),
                    );
                }
                uc.get_data_mut().eeprom_writes += 1;
                return true;
            }

            // Main flash writes (`0x0800_0000..0x0800_4000`).
            if (ROM..ROM + FLASH_SIZE as u64).contains(&addr) {
                if in_stage1 {
                    return fail_hook(
                        uc,
                        format!("Stage 1 forbidden main flash write at {addr:#x} val={val32:#x}"),
                    );
                }
                let (unlocked, allow, wrpr, cr, allowed_range) = {
                    let st = uc.get_data();
                    (
                        st.flash_unlocked,
                        st.allow_flash_writes,
                        st.wrpr,
                        st.flash_cr,
                        st.writable_flash_range.clone(),
                    )
                };
                if !unlocked {
                    return fail_hook(
                        uc,
                        format!("flash write while FLASH_CR.LOCK set: {addr:#x}"),
                    );
                }
                if !allow {
                    return fail_hook(
                        uc,
                        format!("unexpected flash write when disallowed: {addr:#x}"),
                    );
                }
                if !allowed_range.contains(&addr) || !allowed_range.contains(&(addr + 1)) {
                    return fail_hook(
                        uc,
                        format!(
                            "flash write outside permitted range {allowed_range:#x?}: {addr:#x}"
                        ),
                    );
                }
                if !wrpr_allows_page(wrpr, addr) {
                    return fail_hook(
                        uc,
                        format!("flash write hit write-protected page: {addr:#x} (WRPR={wrpr:#x})"),
                    );
                }
                if !(RAM..RAM + 256).contains(&pc_now) {
                    return fail_hook(
                        uc,
                        format!("flash write not executing from .ramcode: pc={pc_now:#x}"),
                    );
                }
                if cr != flash::CR_PG {
                    return fail_hook(uc, format!("FLASH_CR.PG not set during write: cr={cr:#x}"));
                }
                if size != 2 {
                    return fail_hook(
                        uc,
                        format!("HK32 flash writes must be halfwords: size={size} at {addr:#x}"),
                    );
                }
                let st = uc.get_data_mut();
                st.halfword_writes += 1;
                st.current_page_halfwords += 1;
                let replace_idx = st.erase_count.saturating_sub(1);
                if st.cut
                    == Some(FlashCut::Program {
                        replace: replace_idx,
                        halfwords: st.current_page_halfwords,
                    })
                {
                    st.cut_hit = true;
                    st.stop_reason = Some(StopReason::PowerCut);
                    let _ = uc.emu_stop();
                }
                return true;
            }

            // USART1 TX framing & responders.
            if addr == UART + u64::from(usart1::TDR) {
                let st = uc.get_data_mut();
                st.tx.push(val32 as u8);
                if st.tx.len() < 2 || st.tx.len() != usize::from(st.tx[1]) + SHORT_FRAME_OVERHEAD {
                    return true;
                }
                let frame = std::mem::take(&mut st.tx);
                if vesc_packet(&frame[2..frame.len() - 3]) != frame {
                    return fail_hook(uc, format!("invalid VESC short frame on UART: {frame:02x?}"));
                }
                if frame.len() >= 8 && frame[2..5] == [36, 101, 24] {
                    if !in_stage1 {
                        return fail_hook(
                            uc,
                            format!("Refloat poll sent outside Stage 1: pc={pc_now:#x}"),
                        );
                    }
                    st.refloat_polls += 1;
                    if st.inject_enter_ota_at_poll == Some(st.refloat_polls) {
                        st.queue_rx_bytes(&ENTER_OTA_FRAME);
                    } else {
                        let reply = parked_refloat_reply();
                        st.queue_rx_bytes(&reply);
                    }
                    if st.stop_after_refloat_polls == Some(st.refloat_polls) {
                        st.stop_reason = Some(StopReason::RefloatPollsReached);
                        let _ = uc.emu_stop();
                    }
                } else if frame.len() == REQUEST_LEN && frame[2..7] == FRAME_PREFIX {
                    if in_stage1 {
                        return fail_hook(
                            uc,
                            format!("Stage 0 recovery frame sent from Stage 1: pc={pc_now:#x}"),
                        );
                    }
                    if frame[8] == DONE_PAGE_INDEX {
                        assert_eq!(frame.len(), CONFIRM_LEN);
                        let event = decode_request_payload(&frame[2..13])
                            .expect("valid Stage 0 confirm frame");
                        let Stage0WireEvent::Confirm { version } = event else {
                            return fail_hook(uc, "expected Stage 0 CONFIRM event".to_owned());
                        };
                        st.confirms.push(version.get());
                    } else {
                        st.recovery_requests += 1;
                        let req: [u8; REQUEST_LEN] = frame.try_into().unwrap();
                        if let Some(ref sender) = st.sender {
                            let mut resp = [0u8; RESPONSE_LEN];
                            match sender.respond(&req, &mut resp) {
                                Ok(true) => st.queue_rx_bytes(&resp),
                                Ok(false) => {}
                                Err(err) => {
                                    return fail_hook(
                                        uc,
                                        format!("Stage0Sender rejected request: {err}"),
                                    );
                                }
                            }
                        } else {
                            st.ignored_recovery_polls += 1;
                        }
                    }
                } else {
                    // Valid Stage 1 VESC frames (charging report, IMU poll).
                    st.other_vesc_frames += 1;
                }
            }
            true
        },
    )
    .expect("add write hook");

    if cfg.stop_on_iwdg_expire {
        cpu.add_block_hook(ROM, ROM + FLASH_SIZE as u64 - 1, |uc, _addr, _size| {
            let st = uc.get_data_mut();
            if st.iwdg_enabled && st.wrpr_reads > 0 {
                if st.iwdg_ticks_remaining == 0 {
                    st.stop_reason = Some(StopReason::IwdgExpired);
                    let _ = uc.emu_stop();
                } else {
                    st.iwdg_ticks_remaining -= 1;
                }
            }
        })
        .expect("add IWDG expiration block hook");
    }

    cpu.emu_start(u64::from(pc), 0, 0, cfg.max_insns)
        .expect("emulate Cortex-M0 firmware");

    let mut flash_out = [0u8; FLASH_SIZE];
    cpu.mem_read(ROM, &mut flash_out).expect("read final flash");
    let mut eeprom_out = [0u8; EEPROM_BYTES];
    cpu.mem_read(EEPROM, &mut eeprom_out)
        .expect("read final EEPROM");

    let st = cpu.get_data();
    assert!(
        st.violation.is_none(),
        "MMIO safety trap violation: {}",
        st.violation.as_deref().unwrap_or("")
    );

    EmuResult {
        flash: flash_out,
        eeprom: eeprom_out,
        stop_reason: st.stop_reason,
        stage1_entered: st.in_stage1,
        stage0_stack_bytes: u64::from(INITIAL_MSP) - st.stage0_min_sp,
        stage1_stack_bytes: u64::from(INITIAL_MSP) - st.stage1_min_sp,
        migrator_stack_bytes: u64::from(INITIAL_MSP) - st.migrator_min_sp,
        ramcode_bytes: st.ramcode_max_offset,
        csr_cleared: st.csr_cleared,
        iwdg_enabled: st.iwdg_enabled,
        iwdg_prescaler: st.iwdg_prescaler,
        iwdg_reload: st.iwdg_reload,
        iwdg_sr_cleared_seen: st.iwdg_sr_cleared_seen,
        iwdg_initial_reload_seen: st.iwdg_initial_reload_seen,
        stage1_iwdg_pets: st.stage1_iwdg_pets,
        migrator_iwdg_pets: st.migrator_iwdg_pets,
        power_off_iwdg_pets: st.power_off_iwdg_pets,
        power_latched: st.power_latched,
        power_off_seen: st.power_off_seen,
        gpioa_locked: st.locked_ports.get(&GPIOA_BASE).copied().unwrap_or(false),
        gpiob_locked: st.locked_ports.get(&GPIOB_BASE).copied().unwrap_or(false),
        pc5_output_verified: st.pc5_output_verified,
        tim1_enabled: st.tim1_enabled,
        tim1_psc: st.tim1_psc,
        tim1_arr: st.tim1_arr,
        tim1_ccr2_values: st.tim1_ccr2_values.clone(),
        headlight_enables: st.headlight_enables,
        ws2812_writes: st.ws2812_writes,
        stage1_led_on_writes: st.stage1_led_on_writes,
        adc_reads: st.adc_reads,
        eeprom_reads: st.eeprom_reads,
        eeprom_erases: st.eeprom_erases,
        eeprom_writes: st.eeprom_writes,
        wrpr_reads: st.wrpr_reads,
        erase_count: st.erase_count,
        halfword_writes: st.halfword_writes,
        recovery_requests: st.recovery_requests,
        ignored_recovery_polls: st.ignored_recovery_polls,
        confirms: st.confirms.clone(),
        refloat_polls: st.refloat_polls,
        other_vesc_frames: st.other_vesc_frames,
        cut_hit: st.cut_hit,
        rcc_apb2enr: st.rcc_apb2enr,
    }
}

fn assert_stage1_running_cleanly(res: &EmuResult) {
    assert_eq!(res.stop_reason, Some(StopReason::RefloatPollsReached));
    assert!(res.stage1_entered, "Stage 0 did not jump into Stage 1 app");
    assert!(res.csr_cleared, "Stage 0 did not clear RCC_CSR reset flags");
    assert!(res.power_latched, "Stage 0 did not latch PA2 HIGH");
    assert!(
        !res.power_off_seen,
        "unexpected power-off during Stage 1 run"
    );
    assert!(res.gpioa_locked, "GPIOA_LCKR lock not verified");
    assert!(res.gpiob_locked, "GPIOB_LCKR lock not verified");
    assert!(
        res.pc5_output_verified,
        "PC5 charge MOSFET was not safely initialized LOW as output"
    );
    assert!(res.iwdg_enabled, "IWDG was not armed before Stage 1 jump");
    assert_eq!(res.iwdg_prescaler, Some(iwdg::PR_DIV256));
    assert_eq!(res.iwdg_reload, Some(1335));
    assert!(res.iwdg_sr_cleared_seen);
    assert!(res.iwdg_initial_reload_seen);
    assert!(
        res.stage1_iwdg_pets >= 4,
        "Stage 1 must pet IWDG each loop tick (got {})",
        res.stage1_iwdg_pets
    );
    assert!(
        res.rcc_apb2enr & rcc::APB2ENR_TIM1 == rcc::APB2ENR_TIM1,
        "Stage 1 must enable TIM1 clock in RCC_APB2ENR"
    );
    assert!(res.tim1_enabled, "Stage 1 did not enable TIM1");
    assert_eq!(res.tim1_psc, Some(tim1::PSC_DIV_32));
    assert_eq!(res.tim1_arr, Some(tim1::PERIOD_100HZ));
    assert!(
        res.tim1_ccr2_values
            .iter()
            .any(|&ccr2| ccr2 < tim1::PERIOD_100HZ),
        "Stage 1 did not drive active headlight PWM via TIM1_CCR2: {:?}",
        res.tim1_ccr2_values
    );
    assert!(
        res.headlight_enables > 0,
        "Stage 1 did not enable forward/reverse headlight direction"
    );
    assert!(
        res.ws2812_writes > 0,
        "Stage 1 did not bitbang WS2812 status bar on PD4"
    );
    assert!(
        res.stage1_led_on_writes > 0,
        "Stage 1 did not drive status LED PA1"
    );
    assert!(
        res.eeprom_reads > 0,
        "Stage 1 did not read stored preferences from EEPROM"
    );
    assert!(res.refloat_polls >= 7);
    assert!(
        res.other_vesc_frames >= 1,
        "Stage 1 did not emit IMU/VESC telemetry frame"
    );
    assert!(
        res.ramcode_bytes + res.stage0_stack_bytes <= SRAM_BYTES - 256,
        "Stage 0 RAM (.ramcode {} B + stack {} B) left insufficient margin in {SRAM_BYTES} B SRAM",
        res.ramcode_bytes,
        res.stage0_stack_bytes
    );
    assert!(
        res.stage1_stack_bytes <= SRAM_BYTES - 256,
        "Stage 1 peak stack {} B left insufficient margin in {SRAM_BYTES} B SRAM",
        res.stage1_stack_bytes
    );
}

// ============================================================================
// Existing Fast Host Protocol Tests
// ============================================================================

#[test]
fn stage0_cold_boot_boots_stage1_app_and_verifies_safety() {
    let (stage0, stage1, _, _) = build_stage0_bins();
    assert!(
        stage0.len() <= STAGE0_SIZE,
        "Stage 0 exceeds its protected region"
    );
    let app =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package stage1 app");
    assert_eq!(verify_app(&app).unwrap().get(), 1);
    assert!(STAGE0_SIZE + app.len() <= FLASH_SIZE);
}

#[test]
fn stage0_watchdog_crash_enters_recovery_and_allows_downgrade() {
    let old_v5 = image(5, 5);
    let downgrade_v2 = image(2, 2);
    let mut flash = SimFlash::new(old_v5, None);
    assert_eq!(
        install(&mut flash, &downgrade_v2),
        Stage0Step::Installed(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 2);
    // An absent sender leaves the previous valid image intact; Stage 0's reset policy
    // decides whether to power off after recovery timeout.
    assert_eq!(verify_app(&old_v5).unwrap().get(), 5);
}

#[test]
fn stage0_physical_hold_and_soft_reset_ota_upgrade() {
    let (_, stage1, _, _) = build_stage0_bins();
    let v1 = package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).unwrap();
    let v2 = image(2, 2);
    let mut flash = SimFlash::new(v1, None);
    assert_eq!(
        install(&mut flash, &v2),
        Stage0Step::Installed(ImageVersion::try_new(2).unwrap())
    );
    let v3 = image(3, 3);
    assert_eq!(
        install(&mut flash, &v3),
        Stage0Step::Installed(ImageVersion::try_new(3).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 3);
}

#[test]
fn stage0_interrupted_update_every_erase_program_and_manifest_boundary() {
    let old = image(1, 1);
    let new = image(2, 2);
    let mut cuts = vec![
        Cut::Erase { replace: 0 },
        Cut::Program {
            replace: 0,
            halfword: 16,
        },
    ];
    // Every body page is cut once at erase and once during programming.
    for page in 0..usize::from(BODY_PAGES) {
        let replace = page + 1; // replace 0 invalidates the old manifest
        cuts.push(Cut::Erase { replace });
        cuts.push(Cut::Program {
            replace,
            halfword: 16,
        });
    }
    // Explicit early, middle, final body-page, and manifest commit boundaries.
    let last_body = usize::from(BODY_PAGES) - 1;
    for page in [0usize, 1, 55, last_body] {
        let replace = page + 1;
        cuts.extend([
            Cut::Erase { replace },
            Cut::Program {
                replace,
                halfword: 16,
            },
            Cut::Program {
                replace,
                halfword: HALFWORDS_PER_PAGE - 1,
            },
        ]);
    }
    // Manifest commit is the second replace of page 111, after all body pages.
    let commit = usize::from(BODY_PAGES) + 1;
    cuts.extend([
        Cut::Erase { replace: commit },
        Cut::Program {
            replace: commit,
            halfword: 10,
        },
        Cut::Program {
            replace: commit,
            halfword: HALFWORDS_PER_PAGE - 1,
        },
    ]);
    for cut in cuts {
        let torn = interrupted(&old, &new, cut);
        assert_eq!(verify_app(&torn), None, "torn image verified after {cut:?}");
    }
    for cut in [
        Cut::Erase { replace: 0 },
        Cut::Program {
            replace: 1,
            halfword: 16,
        },
        Cut::Program {
            replace: 56,
            halfword: 16,
        },
        Cut::Program {
            replace: usize::from(BODY_PAGES),
            halfword: 16,
        },
        Cut::Program {
            replace: commit,
            halfword: 10,
        },
    ] {
        let torn = interrupted(&old, &new, cut);
        assert_eq!(verify_app(&torn), None);
        let mut recovery = SimFlash::new(torn, None);
        assert_eq!(
            install(&mut recovery, &new),
            Stage0Step::Installed(ImageVersion::try_new(2).unwrap())
        );
        assert_eq!(verify_app(&recovery.slot).unwrap().get(), 2);
    }
}

#[test]
fn stage0_one_shot_migration_from_legacy_slot_a() {
    let (stage0, stage1, migrator, _) = build_stage0_bins();
    assert!(stage0.len() <= STAGE0_SIZE);
    assert!(!migrator.is_empty());
    let initial = package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).unwrap();
    let mut flash = SimFlash::new(initial, None);
    let next = image(2, 2);
    assert_eq!(
        install(&mut flash, &next),
        Stage0Step::Installed(ImageVersion::try_new(2).unwrap())
    );
    assert_eq!(verify_app(&flash.slot).unwrap().get(), 2);
    assert_eq!(APP_BODY_SIZE / PAGE_SIZE, usize::from(MANIFEST_PAGE_INDEX));
}

// ============================================================================
// Real-Binary Unicorn Cortex-M0 Hardware Emulation Tests
// ============================================================================

#[test]
fn unicorn_stage0_cold_boot_boots_stage1_app_and_measures_stack() {
    let (stage0, stage1, _, _) = build_stage0_bins();
    let app_v1 =
        package_stage0_app(ImageVersion::try_new(1).unwrap(), &stage1).expect("package v1");
    let flash = build_flash_image(&stage0, &app_v1);

    let res = run_unicorn(&flash, EmuConfig::stage0_cold_boot());
    assert_stage1_running_cleanly(&res);
    assert_eq!(res.erase_count, 0, "cold boot must not erase flash");
    assert_eq!(res.halfword_writes, 0, "cold boot must not program flash");
    assert_eq!(res.recovery_requests, 0);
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
    let (stage0, stage1, _, _) = build_stage0_bins();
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
    let (stage0, stage1, _, _) = build_stage0_bins();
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
    let (stage0, stage1, _, _) = build_stage0_bins();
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

fn build_adv2_bench_stage0_bins() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    static BINS: OnceLock<(Vec<u8>, Vec<u8>, Vec<u8>)> = OnceLock::new();
    BINS.get_or_init(|| {
        let root = target_root();
        let cache = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref())
            .join("lcm-stage0-emu-adv2-bench-cache");
        for (name, features) in [
            ("lcm-stage0", "pintv,bench-ota"),
            ("lcm-stage1-app", "adv2,bench-ota"),
        ] {
            let status = Command::new("cargo")
                .current_dir(&root)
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
                    features,
                    "--bin",
                    name,
                    "--target-dir",
                ])
                .arg(&cache)
                .args(["--", "-Cllvm-args=-inline-threshold=40"])
                .status()
                .expect("run cargo rustc for bench-ota Stage 0 firmware");
            assert!(status.success(), "failed to build {name} ({features})");
        }
        let release = cache.join("thumbv6m-none-eabi/release");
        for name in ["lcm-stage0", "lcm-stage1-app"] {
            let status = Command::new("arm-none-eabi-objcopy")
                .args(["-O", "binary"])
                .arg(release.join(name))
                .arg(release.join(format!("{name}.bin")))
                .status()
                .expect("run arm-none-eabi-objcopy");
            assert!(status.success(), "objcopy failed for {name}");
        }
        let stage0 = fs::read(release.join("lcm-stage0.bin")).expect("read bench Stage 0");
        let stage1 = fs::read(release.join("lcm-stage1-app.bin")).expect("read ADV2 bench Stage 1");
        let stage0_padded = pad_stage0(&stage0);
        let stage0_padded_path = release.join("lcm-stage0-bench-padded.bin");
        fs::write(&stage0_padded_path, stage0_padded).expect("write padded bench Stage 0");

        let migrate_cache = cache.join("migrate");
        let migrate_release = migrate_cache.join("thumbv6m-none-eabi/release");
        let rustflags = env::var("RUSTFLAGS").unwrap_or_default();
        let status = Command::new("cargo")
            .current_dir(&root)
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
                "lcm-stage0-migrate-b",
                "--target-dir",
            ])
            .arg(&migrate_cache)
            .args(["--", "-Cllvm-args=-inline-threshold=40"])
            .env("LCM_STAGE0_MIGRATE_BIN", &stage0_padded_path)
            .env(
                "RUSTFLAGS",
                format!("{rustflags} --cfg stage0_migrate_image").trim(),
            )
            .status()
            .expect("run bench Slot B migrator cargo rustc");
        assert!(status.success(), "failed to build bench Slot B migrator");
        let migrator_bin = migrate_release.join("lcm-stage0-migrate-b.bin");
        let status = Command::new("arm-none-eabi-objcopy")
            .args(["-O", "binary"])
            .arg(migrate_release.join("lcm-stage0-migrate-b"))
            .arg(&migrator_bin)
            .status()
            .expect("run arm-none-eabi-objcopy for bench Slot B migrator");
        assert!(status.success(), "objcopy failed for bench Slot B migrator");
        let migrator_b = fs::read(migrator_bin).expect("read bench Slot B migrator");
        (stage0, stage1, migrator_b)
    })
    .clone()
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
