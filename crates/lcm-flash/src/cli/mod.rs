//! Command-line parser and dispatch for `lcm-flash`.

pub mod build;
pub mod probe;
pub mod update;

use crate::chip::{FLASH_BASE, FLASH_SIZE};
use crate::firmware::{self, audit};
use crate::programmer::{self, swd};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Top-level `lcm-flash` CLI arguments.
#[derive(Debug, Parser)]
#[command(
    name = "lcm-flash",
    bin_name = if std::env::var_os("CARGO_VESC_LCM").is_some() { "cargo vesc lcm" } else { "lcm-flash" },
    version,
    about = "HK32F030MF4P6 LCM programmer, static safety auditor, factory image builder, and OTA updater. Isolate motor and charger before SWD access.",
    arg_required_else_help = true
)]
pub struct Cli {
    /// Selected `lcm-flash` subcommand.
    #[command(subcommand)]
    pub command: Command,
}

/// Supported `lcm-flash` subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Build and audit LCM firmware images.
    Build(build::BuildArgs),
    /// Check the LCM firmware size budgets for every supported board.
    Size,
    /// Audit any `.bin` or Intel `.hex` firmware offline for Option-Byte writes or GPIO/SWD reconfiguration.
    Audit(AuditArgs),
    /// Flash standalone HK32F030M firmware (`.bin` or Intel `.hex`) over SWD with Option-Byte and SWD-pin guards.
    Flash(FlashArgs),
    /// Discover, inspect, back up, verify, or restore main flash over ST-Link SWD.
    Probe(probe::ProbeArgs),
    /// Package or install LCM firmware.
    Update(update::UpdateArgs),
}

/// Arguments for `lcm-flash audit`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct AuditArgs {
    /// Firmware image (`.bin` or Intel `.hex`).
    pub image: PathBuf,
    /// Check an application image linked at `0x0800_0800`.
    #[arg(long)]
    pub app: bool,
}

/// Arguments for `lcm-flash flash`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct FlashArgs {
    /// Parse, validate vectors, run the Thumb-1 safety audit, and stage all 128 pages offline without hardware.
    #[arg(long, conflicts_with_all = ["probe", "current", "recover", "confirmed"])]
    pub dry_run: bool,
    /// Exact ST-Link `VID:PID:SERIAL` from `lcm-flash probe list` (required unless `--dry-run`).
    #[arg(long, required_unless_present = "dry_run")]
    pub probe: Option<String>,
    /// Existing 16 KiB backup that must match this board before erase (required unless `--dry-run` or `--recover`).
    #[arg(
        long,
        required_unless_present_any = ["dry_run", "recover"],
        conflicts_with = "recover"
    )]
    pub current: Option<PathBuf>,
    /// Recover from an interrupted write (skips pre-erase match; keeps all Option-Byte and readback checks).
    #[arg(long)]
    pub recover: bool,
    /// Confirm an isolated bench LCM and allow replacement of main flash.
    #[arg(long = "write", required_unless_present = "dry_run")]
    pub confirmed: bool,
    /// Standalone firmware image (`.bin` or Intel `.hex`, strictly inside `0x0800_0000..0x0800_4000`).
    pub image: PathBuf,
}

impl FlashArgs {
    fn write_mode(&self) -> Result<probe::WriteMode<'_>> {
        write_mode(self.recover, self.current.as_deref())
    }
}

/// Shared probe selector arguments for read-only SWD commands.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ReadProbeArgs {
    /// Exact ST-Link `VID:PID:SERIAL` from `lcm-flash probe list` (auto-selected when exactly one is attached).
    #[arg(long)]
    pub probe: Option<String>,
}

/// Shared authorization arguments for destructive SWD main-flash writes.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct WriteArgs {
    /// Exact ST-Link `VID:PID:SERIAL` from `lcm-flash probe list`.
    #[arg(long)]
    pub probe: String,
    /// Existing 16 KiB backup that must match this board before erase.
    #[arg(long, required_unless_present = "recover", conflicts_with = "recover")]
    pub current: Option<PathBuf>,
    /// Recover from an interrupted write (skips pre-erase match; keeps all Option-Byte and readback checks).
    #[arg(long)]
    pub recover: bool,
    /// Confirm an isolated bench LCM and allow replacement of main flash.
    #[arg(long = "write", required = true)]
    pub confirmed: bool,
}

impl WriteArgs {
    fn write_mode(&self) -> Result<probe::WriteMode<'_>> {
        write_mode(self.recover, self.current.as_deref())
    }
}

fn write_mode<'a>(recover: bool, current: Option<&'a Path>) -> Result<probe::WriteMode<'a>> {
    if recover {
        Ok(probe::WriteMode::Recover)
    } else {
        Ok(probe::WriteMode::ReplaceFromBackup(
            current.context("pass --current <backup.bin> before erasing")?,
        ))
    }
}

/// Parse CLI arguments and execute the selected subcommand, returning the exit code.
pub fn run_os_args<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = OsString>,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let exit_code = u8::try_from(error.exit_code()).unwrap_or(2);
            let _ = error.print();
            return ExitCode::from(exit_code);
        }
    };

    match dispatch(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(command: Command) -> Result<()> {
    match command {
        Command::Audit(args) => run_audit(&args),
        Command::Build(args) => build::run_build(args),
        Command::Size => build::run_size(),
        Command::Flash(args) => run_flash(&args),
        Command::Probe(args) => probe::run(args),
        Command::Update(args) => update::run(args),
    }
}

fn run_audit(args: &AuditArgs) -> Result<()> {
    if args.app {
        let raw = read_file(&args.image)?;
        firmware::update::validate_app(&raw)?;
        println!(
            "application audit passed ({} bytes). SHA-256 {}",
            raw.len(),
            programmer::digest(&raw)
        );
    } else {
        let loaded = firmware::load_main_flash(&args.image)?;
        firmware::validate_standalone_vectors(&loaded.bytes)?;
        audit::verify_binary(
            audit::Policy::Standalone,
            FLASH_BASE,
            &loaded.bytes[..loaded.used_len],
        )?;
        println!(
            "Standalone audit passed ({} bytes populated). SHA-256 {}",
            loaded.used_len,
            programmer::digest(&loaded.bytes)
        );
    }
    Ok(())
}

fn run_flash(args: &FlashArgs) -> Result<()> {
    let mode = match (args.dry_run, args.probe.as_deref()) {
        (true, None) => FlashMode::DryRun,
        (false, Some(probe)) => FlashMode::Write { probe },
        (true, Some(_)) => bail!("--dry-run cannot be combined with --probe"),
        (false, None) => bail!("pass --probe VID:PID:SERIAL to select an ST-Link"),
    };
    let loaded = firmware::load_main_flash(&args.image)?;
    firmware::validate_standalone_vectors(&loaded.bytes)?;
    audit::verify_binary(
        audit::Policy::Standalone,
        FLASH_BASE,
        &loaded.bytes[..loaded.used_len],
    )?;
    swd::plan(&loaded.bytes)?;
    let FlashMode::Write {
        probe: probe_selector,
    } = mode
    else {
        println!(
            "HK32F030MF4P6 dry run passed: 128 pages at {FLASH_BASE:#010x} ({} bytes populated). SHA-256 {}\nOffline plan only. No device accessed.",
            loaded.used_len,
            programmer::digest(&loaded.bytes)
        );
        return Ok(());
    };
    probe::write_main(
        probe_selector,
        args.write_mode()?,
        args.confirmed,
        &loaded.bytes,
    )
}

enum FlashMode<'a> {
    DryRun,
    Write { probe: &'a str },
}

pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("read {}", path.display()))
}

pub(crate) fn read_full_flash(path: &Path) -> Result<[u8; FLASH_SIZE]> {
    let bytes = read_file(path)?;
    ensure!(
        bytes.len() == FLASH_SIZE,
        "{} must be a full 16 KiB image",
        path.display()
    );
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("validated full flash length did not convert to array"))
}

#[cfg(test)]
mod tests;
