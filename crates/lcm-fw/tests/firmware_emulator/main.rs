//! Native Cortex-M0 bootloader recovery integration tests, Unicorn hardware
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

use lcm_protocol::ImageVersion;
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE, APP_SLOT_SIZE, APP_WRITABLE_MASK, BOOTLOADER_SIZE, CONFIRM_LEN,
    DONE_PAGE_INDEX, ENTER_OTA_FRAME, FRAME_PREFIX, MANIFEST_PAGE_INDEX, REQUEST_LEN, RESPONSE_LEN,
};

use lcm_protocol::update::{InstallStep, Installer, Message, PageIndex, Sender, Storage};

use lcm_protocol::update::{decode_request_payload, package_app, verify_app};
use unicorn_engine::unicorn_const::{Arch, ArmCpuModel, HookType, Mode, Prot};
use unicorn_engine::{RegisterARM, Unicorn};
use vesc_protocol::SHORT_FRAME_OVERHEAD;

use vesc_protocol::seal_short_frame;

const BODY_PAGES: u8 = MANIFEST_PAGE_INDEX;
const HALFWORDS_PER_PAGE: usize = PAGE_SIZE / 2;

const ROM: u64 = FLASH_BASE as u64;
const APP_ROM: u64 = APP_BASE as u64;
const EEPROM: u64 = EEPROM_START as u64;
const EEPROM_BYTES: usize = hk32f030m::EEPROM_SIZE;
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
/// Active-low `FLASH_WRPR` protecting bootloader pages while keeping app slot pages writable.
const BOOTLOADER_WRPR_PROTECTED: u32 = APP_WRITABLE_MASK;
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
            ) && let Some(parent) = ancestor.parent()
            {
                return parent.to_path_buf();
            }
        }
    }
    root.join("target")
}

type FirmwareBinaries = (Vec<u8>, Vec<u8>);

fn build_firmware() -> FirmwareBinaries {
    static BINS: OnceLock<FirmwareBinaries> = OnceLock::new();
    BINS.get_or_init(|| {
        let root = target_root();
        let cache = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref())
            .join("lcm-bootloader-emu-cache");
        for name in ["lcm-bootloader", "lcm-app"] {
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
                .expect("run cargo rustc for bootloader firmware");
            assert!(status.success(), "failed to build {name}");
        }
        let release = cache.join("thumbv6m-none-eabi/release");
        for name in ["lcm-bootloader", "lcm-app"] {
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
        let bootloader =
            fs::read(release.join("lcm-bootloader.bin")).expect("read bootloader binary");
        let app = fs::read(release.join("lcm-app.bin")).expect("read app binary");
        assert!(
            bootloader.len() <= BOOTLOADER_SIZE,
            "lcm-bootloader.bin ({} B) exceeds BOOTLOADER_SIZE ({BOOTLOADER_SIZE} B)",
            bootloader.len()
        );
        (bootloader, app)
    })
    .clone()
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

fn build_flash_image(bootloader: &[u8], app_slot: &[u8; APP_SLOT_SIZE]) -> [u8; FLASH_SIZE] {
    let mut flash = [0xffu8; FLASH_SIZE];
    flash[..bootloader.len()].copy_from_slice(bootloader);
    flash[BOOTLOADER_SIZE..BOOTLOADER_SIZE + APP_SLOT_SIZE].copy_from_slice(app_slot);
    flash
}

fn build_adv2_bench_firmware() -> FirmwareBinaries {
    static BINS: OnceLock<FirmwareBinaries> = OnceLock::new();
    BINS.get_or_init(|| {
        let root = target_root();
        let cache = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref())
            .join("lcm-bootloader-emu-adv2-bench-cache");
        for (name, features) in [
            ("lcm-bootloader", "pintv,bench-ota"),
            ("lcm-app", "adv2,bench-ota"),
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
                .expect("run cargo rustc for bench-ota bootloader firmware");
            assert!(status.success(), "failed to build {name} ({features})");
        }
        let release = cache.join("thumbv6m-none-eabi/release");
        for name in ["lcm-bootloader", "lcm-app"] {
            let status = Command::new("arm-none-eabi-objcopy")
                .args(["-O", "binary"])
                .arg(release.join(name))
                .arg(release.join(format!("{name}.bin")))
                .status()
                .expect("run arm-none-eabi-objcopy");
            assert!(status.success(), "objcopy failed for {name}");
        }
        let bootloader =
            fs::read(release.join("lcm-bootloader.bin")).expect("read bench bootloader");
        let app = fs::read(release.join("lcm-app.bin")).expect("read ADV2 bench app");
        (bootloader, app)
    })
    .clone()
}

mod boot_tests;
mod machine;
mod sim_tests;
