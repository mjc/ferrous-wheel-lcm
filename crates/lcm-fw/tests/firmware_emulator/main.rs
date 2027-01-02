//! Native Cortex-M0 bootloader recovery integration tests, Unicorn hardware
//! emulation tests against the real linked `thumbv6m-none-eabi` binaries,
//! and torn-update checks.
#![cfg(not(target_os = "none"))]
#![forbid(unsafe_code)]
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    reason = "integration test harness"
)]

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
    EEPROM_END, EEPROM_START, FLASH_BASE, FLASH_SIZE, FLASH_SIZE_U32, INITIAL_MSP, OPT_BYTES_BASE,
    OPT_BYTES_WORD_END, PAGE_SIZE, PERIPH_START, SRAM_BASE,
};
use hk32f030m::regs::{
    ADC1_BASE, FLASH_CR_FORBIDDEN_MASK, FLASH_CTRL_BASE, FLASH_CTRL_END, FLASH_OPTKEYR, GPIO_AFRH,
    GPIO_AFRL, GPIO_BASE, GPIO_BRR, GPIO_BSRR, GPIO_IDR, GPIO_LCKR, GPIO_LCKR_ALL_PINS,
    GPIO_LCKR_LOCK_KEY, GPIO_MODER, GPIO_ODR, GPIO_OSPEEDR, GPIO_OTYPER, GPIO_PUPDR,
    HK32_SWD_MODER_AF, IWDG_BASE, IWDG_KEY_RELOAD, IWDG_KEY_START, IWDG_KEY_UNLOCK, IWDG_SR_ADDR,
    Pin, RCC_BASE, RCC_END, SCB_AIRCR_SYSRESETREQ, SWD_MODER_AF, SYST_CSR, SYST_RVR, TIM1_BASE,
    USART1_BASE,
};

use hk32f030m::regs::{GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE};

use hk32f030m::regs::{
    GpioPort, adc1, flash, iwdg, rcc, swd_1bit_mask, swd_2bit_mask, swd_afrh_mask, swd_afrl_mask,
    tim1, usart1,
};

use lcm_protocol::ImageVersion;
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_SLOT_SIZE, APP_WRITABLE_MASK, BL_BASE, BL_SIZE,
    BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC, BOOTLOADER_SIZE, CONFIRM_LEN, DONE_PAGE_INDEX,
    ENTER_OTA_FRAME, FRAME_PREFIX, LEGACY_APP_BODY_SIZE, LEGACY_APP_SLOT_SIZE,
    LEGACY_BOOTLOADER_SIZE, MANIFEST_ENTRY_PC_OFFSET, MANIFEST_PAGE_INDEX, REQUEST_LEN,
    RESPONSE_LEN, SHIM_SIZE, SLOT_B_BASE, seal_bl_image, verify_bl_slot,
};

use lcm_protocol::update::{InstallStep, Installer, Message, PageIndex, Sender, Storage};

use lcm_protocol::update::{decode_request_payload, package_app, verify_app};
use refloat_protocol::{
    Decivolts, FootpadState, LcmBrightness, LcmExtension, LcmFlags, LcmPollReply, LcmSample,
    RefloatState, Relay, encode_lcm_poll_reply_frame_into,
};
use unicorn_engine::unicorn_const::{Arch, ArmCpuModel, HookType, Mode, Prot};
use unicorn_engine::{RegisterARM, Unicorn};
use vesc_protocol::SHORT_FRAME_OVERHEAD;

use vesc_protocol::seal_short_frame;

const BODY_PAGES: u8 = MANIFEST_PAGE_INDEX;
const HALFWORDS_PER_PAGE: usize = PAGE_SIZE / 2;
/// Fill byte for the legacy manifest page (physical page 127) in migrator fixtures.
const LEGACY_MANIFEST_FILL: u8 = 0x5a;

const fn widen_u32(value: u32) -> u64 {
    let [b0, b1, b2, b3] = value.to_le_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, 0, 0, 0, 0])
}

const fn widen_usize(value: usize) -> u64 {
    const {
        assert!(std::mem::size_of::<usize>() <= std::mem::size_of::<u64>());
    }
    let src = value.to_le_bytes();
    let mut dst = [0u8; 8];
    let mut i = 0;
    while i < src.len() {
        dst[i] = src[i];
        i += 1;
    }
    u64::from_le_bytes(dst)
}

const ROM: u64 = FLASH_BASE as u64;
const APP_ROM: u64 = APP_BASE as u64;
const EEPROM: u64 = EEPROM_START as u64;
const EEPROM_BYTES: usize = hk32f030m::EEPROM_SIZE;
const RAM: u64 = SRAM_BASE as u64;
const SRAM_BYTES: u64 = widen_u32(hk32f030m::SRAM_END - hk32f030m::SRAM_BASE);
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
const TICK: u64 = widen_u32(SYST_CSR);
const TICK_RVR: u64 = widen_u32(SYST_RVR);
const SCB_AIRCR: u64 = widen_u32(hk32f030m::regs::SCB_AIRCR);
const OPT_BYTES_START: u64 = widen_u32(OPT_BYTES_BASE);
const OPT_BYTES_END: u64 = widen_u32(OPT_BYTES_WORD_END);
/// Active-low `FLASH_WRPR` protecting bootloader pages while keeping app slot pages writable.
const BOOTLOADER_WRPR_PROTECTED: u32 = APP_WRITABLE_MASK;
const IWDG_SIM_RELOAD_TICKS: u32 = 3_000;
const PA1_BIT: u32 = Pin::<GPIOA_BASE, 1>::new().bit();
const PA2_BIT: u32 = Pin::<GPIOA_BASE, 2>::new().bit();
const PC5_BIT: u32 = Pin::<GPIOC_BASE, 5>::new().bit();
const PC6_BIT: u32 = Pin::<GPIOC_BASE, 6>::new().bit();
const PC7_BIT: u32 = Pin::<GPIOC_BASE, 7>::new().bit();
const PD4_BIT: u32 = Pin::<GPIOD_BASE, 4>::new().bit();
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
            ) && let Some(parent) = ancestor.parent()
            {
                return parent.to_path_buf();
            }
        }
    }
    root.join("target")
}

struct FirmwareBinaries {
    shim: Vec<u8>,
    bootloader: Vec<u8>,
    updater: Vec<u8>,
    app: Vec<u8>,
}

fn build_firmware() -> &'static FirmwareBinaries {
    static BINS: OnceLock<FirmwareBinaries> = OnceLock::new();
    BINS.get_or_init(|| compile_firmware("lcm-shim-emu-cache"))
}

const FIRMWARE_LLVM_ARGS: &str = include_str!("../../firmware-llvm-args.txt");

fn firmware_llvm_args() -> impl Iterator<Item = &'static str> {
    FIRMWARE_LLVM_ARGS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

fn compile_one(
    root: &Path,
    cache: &Path,
    name: &str,
    extra: &[&str],
    env_kv: Option<(&str, &Path)>,
) -> PathBuf {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root)
        .args([
            "rustc",
            "--locked",
            "-p",
            "lcm-fw",
            "--target",
            "thumbv6m-none-eabi",
            "--release",
            "--bin",
            name,
        ])
        .args(extra)
        .arg("--target-dir")
        .arg(cache)
        .arg("--")
        .args(firmware_llvm_args());
    if let Some((k, v)) = env_kv {
        cmd.env(k, v);
    }
    let status = cmd.status().expect("run cargo rustc for firmware");
    assert!(status.success(), "failed to build {name}");
    let release = cache.join("thumbv6m-none-eabi/release");
    let elf = release.join(name);
    let bin = release.join(format!("{name}.bin"));
    let status = Command::new("arm-none-eabi-objcopy")
        .args(["-O", "binary"])
        .arg(&elf)
        .arg(&bin)
        .status()
        .expect("run arm-none-eabi-objcopy");
    assert!(status.success(), "objcopy failed for {name}");
    bin
}

fn legacy_migrator_slot() -> &'static [u8; LEGACY_APP_SLOT_SIZE] {
    // Parallel migration tests share one ELF and its objcopy output.
    static SLOT: OnceLock<[u8; LEGACY_APP_SLOT_SIZE]> = OnceLock::new();
    SLOT.get_or_init(|| build_migrator_legacy_slot(build_firmware()))
}

fn build_migrator_legacy_slot(bins: &FirmwareBinaries) -> [u8; LEGACY_APP_SLOT_SIZE] {
    let root = target_root();
    let cache =
        target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref()).join("lcm-shim-emu-cache");
    let release = cache.join("thumbv6m-none-eabi/release");
    fs::create_dir_all(&release).expect("create migrator release dir");
    let shim_path = release.join("lcm-shim.bin");
    let bl_path = release.join("lcm-bootloader.bin");
    fs::write(&shim_path, &bins.shim).expect("write shim for migrator");
    fs::write(&bl_path, &bins.bootloader).expect("write bootloader for migrator");
    let mut cmd = Command::new("cargo");
    cmd.current_dir(&root)
        .args([
            "rustc",
            "--locked",
            "-p",
            "lcm-fw",
            "--target",
            "thumbv6m-none-eabi",
            "--release",
            "--bin",
            "lcm-shim-migrator",
            "--features",
            "shim-migrator",
            "--target-dir",
        ])
        .arg(&cache)
        .arg("--")
        .args(firmware_llvm_args())
        .env("LCM_SHIM_IMAGE_PATH", &shim_path)
        .env("LCM_BL_IMAGE_PATH", &bl_path);
    let status = cmd.status().expect("build lcm-shim-migrator");
    assert!(status.success(), "failed to build lcm-shim-migrator");
    let elf = release.join("lcm-shim-migrator");
    let bin = release.join("lcm-shim-migrator.bin");
    let status = Command::new("arm-none-eabi-objcopy")
        .args(["-O", "binary"])
        .arg(&elf)
        .arg(&bin)
        .status()
        .expect("objcopy lcm-shim-migrator");
    assert!(status.success(), "objcopy failed for lcm-shim-migrator");
    let raw = fs::read(&bin).expect("read migrator bin");
    assert!(
        raw.len() <= LEGACY_APP_BODY_SIZE,
        "migrator ({} B) exceeds legacy {LEGACY_APP_BODY_SIZE} B body",
        raw.len()
    );
    let mut slot = [0xffu8; LEGACY_APP_SLOT_SIZE];
    slot[..raw.len()].copy_from_slice(&raw);
    // Stand in for the legacy manifest so tests can tell an erased page from an untouched one.
    slot[LEGACY_APP_SLOT_SIZE - PAGE_SIZE..].fill(LEGACY_MANIFEST_FILL);
    slot
}

fn compile_firmware(cache_name: &str) -> FirmwareBinaries {
    let root = target_root();
    let cache = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref()).join(cache_name);
    let shim_path = compile_one(&root, &cache, "lcm-shim", &[], None);
    let bl_path = compile_one(&root, &cache, "lcm-bootloader", &[], None);
    let mut bootloader = fs::read(&bl_path).expect("read bootloader binary");
    seal_bl_image(&mut bootloader, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)
        .expect("seal FWBL bootloader");
    fs::write(&bl_path, &bootloader).expect("write sealed bootloader");
    let updater_path = compile_one(
        &root,
        &cache,
        "lcm-bl-updater",
        &["--features", "bl-updater"],
        Some(("LCM_BL_IMAGE_PATH", &bl_path)),
    );
    let mut updater = fs::read(&updater_path).expect("read updater binary");
    seal_bl_image(&mut updater, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE)
        .expect("seal FWB2 updater");
    let app_path = compile_one(&root, &cache, "lcm-app", &[], None);
    let shim = fs::read(&shim_path).expect("read shim binary");
    let app = fs::read(&app_path).expect("read app binary");
    assert!(
        shim.len() <= SHIM_SIZE,
        "lcm-shim.bin ({} B) exceeds SHIM_SIZE ({SHIM_SIZE} B)",
        shim.len()
    );
    assert!(
        bootloader.len() <= BL_SIZE,
        "lcm-bootloader.bin ({} B) exceeds BL_SIZE ({BL_SIZE} B)",
        bootloader.len()
    );
    FirmwareBinaries {
        shim,
        bootloader,
        updater,
        app,
    }
}

fn vesc_packet(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; payload.len() + SHORT_FRAME_OVERHEAD];
    out[2..2 + payload.len()].copy_from_slice(payload);
    assert!(seal_short_frame(&mut out));
    out
}

fn refloat_reply(voltage: u16, riding: bool) -> Vec<u8> {
    let flags = LcmFlags {
        state: if riding {
            RefloatState::Running
        } else {
            RefloatState::FaultStartup
        },
        footpad: if riding {
            FootpadState::Both
        } else {
            FootpadState::None
        },
        handtest: false,
    };
    let brightness = LcmBrightness::parse([90, 15, 50]).expect("valid brightness");
    let sample = LcmSample::try_new(
        flags,
        0,
        if riding { 40 } else { 0 },
        if riding { 3200 } else { 0 },
        0,
        Decivolts::try_new(voltage).expect("valid voltage"),
        LcmExtension::Lighting {
            brightness,
            relay: Relay::EMPTY,
        },
    )
    .expect("valid sample");
    let reply = LcmPollReply::Active(sample);
    let mut out = vec![0u8; reply.encoded_frame_len()];
    let written = encode_lcm_poll_reply_frame_into(&reply, &mut out).expect("encode poll reply");
    assert_eq!(written, out.len());
    out
}

fn build_flash_image(
    shim: &[u8],
    bootloader: &[u8],
    app_slot: &[u8; APP_SLOT_SIZE],
) -> [u8; FLASH_SIZE] {
    let mut flash = [0xffu8; FLASH_SIZE];
    flash[..shim.len()].copy_from_slice(shim);
    flash[SHIM_SIZE..SHIM_SIZE + bootloader.len()].copy_from_slice(bootloader);
    flash[BOOTLOADER_SIZE..BOOTLOADER_SIZE + APP_SLOT_SIZE].copy_from_slice(app_slot);
    flash
}

mod boot_tests;
mod display_tests;
mod machine;
mod sim_tests;
