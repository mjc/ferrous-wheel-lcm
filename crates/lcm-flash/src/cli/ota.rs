//! Over-the-air inactive-slot updater and offline export.

use super::package_slots;
use crate::programmer::{self, ble, uart};
use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand};
use lcm_protocol::recovery::{ImageVersion, SlotId};
use std::path::PathBuf;
use vescpkg_client::DeviceArgs;

/// Arguments for `lcm-flash ota`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct OtaArgs {
    /// Selected OTA transport.
    #[command(subcommand)]
    pub command: OtaCommand,
}

/// Supported `lcm-flash ota` subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum OtaCommand {
    /// Export both audited slot images for the VESC Tool bridge tab, without the loader or key.
    Export {
        /// Private factory bundle for this device.
        bundle: PathBuf,
        /// New non-zero firmware version.
        version: u32,
        /// Slot A application binary.
        app_a: PathBuf,
        /// Slot B application binary.
        app_b: PathBuf,
        /// New .lcm output file.
        output: PathBuf,
    },
    /// Update one inactive application slot over BLE via the `lcm-bridge` VESC package.
    Ble(BleOtaArgs),
    /// Update only the inactive application over direct 115200-baud UART (or `unix:` socket).
    Uart {
        /// Private bundle image containing the device key.
        bundle: PathBuf,
        /// Target firmware version (RFC 1982 forward-increasing, non-zero).
        version: u32,
        /// Slot 0 (A) application binary.
        app_a: PathBuf,
        /// Slot 1 (B) application binary.
        app_b: PathBuf,
        /// Serial port path or `unix:<socket>` endpoint.
        port: String,
    },
}

/// Arguments for `lcm-flash ota ble`.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct BleOtaArgs {
    /// Target VESC device route (BLE name/address, USB serial, or saved profile).
    #[command(flatten)]
    pub device: DeviceArgs,
    /// Target inactive slot (`0` or `1`).
    #[arg(long)]
    pub slot: u8,
    /// Do not send the bench-ota UART reboot trigger (use if holding PC3 manually).
    #[arg(long)]
    pub no_reboot: bool,
    /// Private bundle image containing the device key.
    pub bundle: PathBuf,
    /// Target firmware version (RFC 1982 forward-increasing, non-zero).
    pub version: u32,
    /// Slot 0 (A) application binary.
    pub app_a: PathBuf,
    /// Slot 1 (B) application binary.
    pub app_b: PathBuf,
}

pub(crate) fn run(args: OtaArgs) -> Result<()> {
    match args.command {
        OtaCommand::Export {
            bundle,
            version,
            app_a,
            app_b,
            output,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let (_, images) = package_slots(&bundle, version, &app_a, &app_b)?;
            programmer::save_new_file(&output, images.as_flattened())?;
            println!(
                "Exported slots A and B for v{} to {}",
                version.get(),
                output.display()
            );
        }
        OtaCommand::Ble(ble_args) => {
            let slot = SlotId::try_from_u8(ble_args.slot).context("slot must be 0 or 1")?;
            let version = ImageVersion::try_new(ble_args.version)
                .context("image version must be non-zero")?;
            let target = ble_args
                .device
                .try_into_target()
                .map_err(|err| anyhow!("invalid VESC device target: {err}"))?;
            let (_, images) =
                package_slots(&ble_args.bundle, version, &ble_args.app_a, &ble_args.app_b)?;
            ble::update(&target, slot, version, &images, !ble_args.no_reboot)?;
        }
        OtaCommand::Uart {
            bundle,
            version,
            app_a,
            app_b,
            port,
        } => {
            let version =
                ImageVersion::try_new(version).context("image version must be non-zero")?;
            let (key, images) = package_slots(&bundle, version, &app_a, &app_b)?;
            uart::update(&port, &key, &images)?;
            println!("Loader reported installation. Verify the running board separately.");
        }
    }
    Ok(())
}
