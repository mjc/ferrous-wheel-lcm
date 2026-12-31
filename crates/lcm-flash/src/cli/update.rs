//! Firmware update installation commands and first-install bundle creation.

use crate::{
    firmware::update,
    programmer::{self, ble, swd, uart},
};
use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand};
use lcm_protocol::update::ImageVersion;
use std::path::PathBuf;
use vescpkg_client::DeviceArgs;

/// Arguments for `lcm-flash update`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct UpdateArgs {
    /// Selected update operation.
    #[command(subcommand)]
    pub command: UpdateCommand,
}

/// Build update files or install an app.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum UpdateCommand {
    /// Build a validated 16 KiB first-install image containing the shim, bootloader, and app.
    Bundle {
        /// Raw Stage-0 micro-shim binary (`lcm-shim.bin`, `0x0800_0000`).
        shim: PathBuf,
        /// Sealed Stage-1 Slot A bootloader binary (`lcm-bootloader.bin`, `0x0800_0100`).
        bootloader: PathBuf,
        /// New non-zero firmware version.
        version: u32,
        /// Raw vector-less app binary linked at `0x0800_0800`.
        app: PathBuf,
        /// New full-chip image output file.
        output: PathBuf,
    },
    /// Install the app through the Update Bridge over BLE or USB.
    Ble(BleArgs),
    /// Clear an armed or failed firmware update session on the Update Bridge.
    Reset(ResetArgs),
    /// Install the app over direct UART or a `unix:` socket.
    Uart {
        /// New non-zero firmware version.
        version: u32,
        /// Raw app binary linked at `0x0800_0800`.
        app: PathBuf,
        /// Serial port path or `unix:<socket>` endpoint.
        port: String,
    },
}

/// Bridge update arguments.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct BleArgs {
    /// VESC BLE or USB target selector.
    #[command(flatten)]
    pub device: DeviceArgs,
    /// Wait for the LCM to enter recovery without requesting a restart.
    #[arg(long)]
    pub no_reboot: bool,
    /// New non-zero firmware version.
    pub version: u32,
    /// Raw app binary linked at `0x0800_0800`.
    pub app: PathBuf,
}

/// Bridge session reset arguments.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ResetArgs {
    /// VESC BLE or USB target selector.
    #[command(flatten)]
    pub device: DeviceArgs,
}

pub(crate) fn run(args: UpdateArgs) -> Result<()> {
    match args.command {
        UpdateCommand::Bundle {
            shim: shim_path,
            bootloader: loader_path,
            version,
            app,
            output,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let shim = std::fs::read(&shim_path)
                .with_context(|| format!("read {}", shim_path.display()))?;
            let loader = std::fs::read(&loader_path)
                .with_context(|| format!("read {}", loader_path.display()))?;
            let raw = std::fs::read(&app).with_context(|| format!("read {}", app.display()))?;
            let image = update::create_bundle(&shim, &loader, version, &raw)?;
            let image: &[u8; crate::chip::FLASH_SIZE] = image
                .as_slice()
                .try_into()
                .context("factory bundle has unexpected flash size")?;
            swd::plan(image)?;
            programmer::save_new_file(&output, image)?;
            println!(
                "Created 16 KiB bootloader bundle for {} at {}. SHA-256 {}",
                super::build::image_tag(version),
                output.display(),
                programmer::digest(image)
            );
        }
        UpdateCommand::Ble(args) => {
            let version =
                ImageVersion::try_new(args.version).context("image version must be non-zero")?;
            let target = args
                .device
                .try_into_target()
                .map_err(|err| anyhow!("invalid VESC device target: {err}"))?;
            let raw =
                std::fs::read(&args.app).with_context(|| format!("read {}", args.app.display()))?;
            let image = update::package_app(version, &raw)?;
            ble::update(&target, version, &image, !args.no_reboot)?;
        }
        UpdateCommand::Reset(args) => {
            let target = args
                .device
                .try_into_target()
                .map_err(|err| anyhow!("invalid VESC device target: {err}"))?;
            ble::reset(&target)?;
            println!("Cleared firmware update bridge session.");
        }
        UpdateCommand::Uart { version, app, port } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let raw = std::fs::read(&app).with_context(|| format!("read {}", app.display()))?;
            let image = update::package_app(version, &raw)?;
            uart::update(&port, &image)?;
        }
    }
    Ok(())
}
