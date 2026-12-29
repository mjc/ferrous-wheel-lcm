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
            ) && let Some(parent) = ancestor.parent()
            {
                return parent.to_path_buf();
            }
        }
    }
    root.join("target")
}

type Stage0Bins = (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);

fn build_stage0_bins() -> Stage0Bins {
    static BINS: OnceLock<Stage0Bins> = OnceLock::new();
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

mod boot_tests;
mod machine;
mod migration_tests;
mod sim_tests;
