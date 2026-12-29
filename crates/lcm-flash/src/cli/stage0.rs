//! Rev 3 Stage 0 packaging and installation commands.

use crate::{
    firmware::stage0,
    programmer::{self, ble, swd, uart},
};
use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand};
use lcm_protocol::recovery::{ImageVersion, SlotId};
use std::path::PathBuf;
use vescpkg_client::DeviceArgs;

/// Arguments for `lcm-flash stage0`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Stage0Args {
    /// Selected Stage 0 operation.
    #[command(subcommand)]
    pub command: Stage0Command,
}

/// Stage 0 package, bundle, BLE and UART operations.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Stage0Command {
    /// Export one audited 13,824-byte `.lcm` application slot.
    Export {
        /// New non-zero firmware version.
        version: u32,
        /// Stage 1 + App binary linked at the Stage 0 application base.
        stage1_app: PathBuf,
        /// New `.lcm` output file.
        output: PathBuf,
    },
    /// Export an audited 8,192-byte legacy `.lcm` containing Slot A and Slot B migrators.
    MigrateExport {
        /// Reference Rev 3 Stage 0 loader binary that both migrators must embed byte-for-byte.
        stage0: PathBuf,
        /// New legacy slot version (>= 2, strictly newer than the currently installed slots).
        version: u32,
        /// One-shot migrator binary linked at legacy Slot A (`0x0800_2000`).
        migrate_a: PathBuf,
        /// One-shot migrator binary linked at legacy Slot B (`0x0800_3000`).
        migrate_b: PathBuf,
        /// New legacy `.lcm` output file.
        output: PathBuf,
    },
    /// Build a validated 16 KiB first-install image containing Stage 0 and its app.
    Bundle {
        /// Raw Rev 3 Stage 0 loader binary.
        stage0: PathBuf,
        /// New non-zero firmware version.
        version: u32,
        /// Stage 1 + App binary linked at the Stage 0 application base.
        stage1_app: PathBuf,
        /// New full-chip image output file.
        output: PathBuf,
    },
    /// Install one Stage 0 app slot over BLE through lcm-bridge.
    Ble(Stage0BleArgs),
    /// Install an audited one-shot Stage 0 migrator into a legacy inactive slot over BLE.
    MigrateBle(Stage0MigrateBleArgs),
    /// Clear an armed or failed Rev 3 Stage 0 session on lcm-bridge.
    Reset(Stage0ResetArgs),
    /// Install one Stage 0 app slot over direct UART or a `unix:` socket.
    Uart {
        /// New non-zero firmware version.
        version: u32,
        /// Stage 1 + App binary linked at the Stage 0 application base.
        stage1_app: PathBuf,
        /// Serial port path or `unix:<socket>` endpoint.
        port: String,
    },
}

/// BLE Stage 0 OTA arguments.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Stage0BleArgs {
    /// VESC BLE or USB target selector.
    #[command(flatten)]
    pub device: DeviceArgs,
    /// Leave the loader entry trigger to an external reset/control path.
    #[arg(long)]
    pub no_reboot: bool,
    /// New non-zero firmware version.
    pub version: u32,
    /// Stage 1 + App binary linked at the Stage 0 application base.
    pub stage1_app: PathBuf,
}

/// BLE one-shot Stage 0 migrator arguments.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Stage0MigrateBleArgs {
    /// VESC BLE or USB target selector.
    #[command(flatten)]
    pub device: DeviceArgs,
    /// Target inactive legacy slot (`0` = Slot A, `1` = Slot B).
    #[arg(long)]
    pub slot: u8,
    /// Do not send the bench-ota UART reboot trigger (use if holding PC3 manually).
    #[arg(long)]
    pub no_reboot: bool,
    /// Reference Rev 3 Stage 0 loader binary that both migrators must embed byte-for-byte.
    pub stage0: PathBuf,
    /// New legacy slot version (>= 2, strictly newer than the currently installed slots).
    pub version: u32,
    /// One-shot migrator binary linked at legacy Slot A (`0x0800_2000`).
    pub migrate_a: PathBuf,
    /// One-shot migrator binary linked at legacy Slot B (`0x0800_3000`).
    pub migrate_b: PathBuf,
}

/// BLE Stage 0 reset arguments.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct Stage0ResetArgs {
    /// VESC BLE or USB target selector.
    #[command(flatten)]
    pub device: DeviceArgs,
}

pub(crate) fn run(args: Stage0Args) -> Result<()> {
    match args.command {
        Stage0Command::Export {
            version,
            stage1_app,
            output,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let raw = std::fs::read(&stage1_app)
                .with_context(|| format!("read {}", stage1_app.display()))?;
            let image = stage0::package_app(version, &raw)?;
            programmer::save_new_file(&output, &image)?;
            println!(
                "Exported {} bytes for v{} to {}",
                image.len(),
                version.get(),
                output.display()
            );
        }
        Stage0Command::MigrateExport {
            stage0: stage0_path,
            version,
            migrate_a,
            migrate_b,
            output,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let expected_stage0 = std::fs::read(&stage0_path)
                .with_context(|| format!("read {}", stage0_path.display()))?;
            let a = std::fs::read(&migrate_a)
                .with_context(|| format!("read {}", migrate_a.display()))?;
            let b = std::fs::read(&migrate_b)
                .with_context(|| format!("read {}", migrate_b.display()))?;
            let slots = stage0::package_migrator_slots(&expected_stage0, version, &a, &b)?;
            let mut combined = Vec::with_capacity(slots[0].len() + slots[1].len());
            combined.extend_from_slice(&slots[0]);
            combined.extend_from_slice(&slots[1]);
            programmer::save_new_file(&output, &combined)?;
            println!(
                "Exported {} bytes of audited migrator slots for v{} to {}",
                combined.len(),
                version.get(),
                output.display()
            );
        }
        Stage0Command::Bundle {
            stage0: loader_path,
            version,
            stage1_app,
            output,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let loader = std::fs::read(&loader_path)
                .with_context(|| format!("read {}", loader_path.display()))?;
            let raw = std::fs::read(&stage1_app)
                .with_context(|| format!("read {}", stage1_app.display()))?;
            let image = stage0::create_bundle(&loader, version, &raw)?;
            swd::plan(&image)?;
            programmer::save_new_file(&output, &image)?;
            println!(
                "Created 16 KiB Stage 0 bundle for v{} at {}. SHA-256 {}",
                version.get(),
                output.display(),
                programmer::digest(&image)
            );
        }
        Stage0Command::Ble(args) => {
            let version =
                ImageVersion::try_new(args.version).context("image version must be non-zero")?;
            let target = args
                .device
                .try_into_target()
                .map_err(|err| anyhow!("invalid VESC device target: {err}"))?;
            let raw = std::fs::read(&args.stage1_app)
                .with_context(|| format!("read {}", args.stage1_app.display()))?;
            let image = stage0::package_app(version, &raw)?;
            ble::update_stage0(&target, version, &image, !args.no_reboot)?;
        }
        Stage0Command::MigrateBle(args) => {
            let slot = SlotId::try_from_u8(args.slot).context("slot must be 0 or 1")?;
            let version =
                ImageVersion::try_new(args.version).context("image version must be non-zero")?;
            let target = args
                .device
                .try_into_target()
                .map_err(|err| anyhow!("invalid VESC device target: {err}"))?;
            let expected_stage0 = std::fs::read(&args.stage0)
                .with_context(|| format!("read {}", args.stage0.display()))?;
            let a = std::fs::read(&args.migrate_a)
                .with_context(|| format!("read {}", args.migrate_a.display()))?;
            let b = std::fs::read(&args.migrate_b)
                .with_context(|| format!("read {}", args.migrate_b.display()))?;
            let slots = stage0::package_migrator_slots(&expected_stage0, version, &a, &b)?;
            ble::update(&target, slot, version, &slots, !args.no_reboot)?;
        }
        Stage0Command::Reset(args) => {
            let target = args
                .device
                .try_into_target()
                .map_err(|err| anyhow!("invalid VESC device target: {err}"))?;
            ble::reset_stage0(&target)?;
            println!("Cleared Rev 3 Stage 0 bridge session.");
        }
        Stage0Command::Uart {
            version,
            stage1_app,
            port,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let raw = std::fs::read(&stage1_app)
                .with_context(|| format!("read {}", stage1_app.display()))?;
            let image = stage0::package_app(version, &raw)?;
            uart::update_stage0(&port, &image)?;
        }
    }
    Ok(())
}
