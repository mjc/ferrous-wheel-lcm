//! Immutable Stage-0 shim, Stage-1 bootloader (`FWBL`), Slot B updater (`FWB2`),
//! and vector-less `PVAPP004` application packaging.

use crate::chip::{FLASH_BASE, FLASH_SIZE};
use crate::firmware::audit::{self, Policy};
use anyhow::{Context, Result, ensure};
use hk32f030m::{INITIAL_MSP, SHIM_VECTORS_LEN};
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE, APP_CODE_OFFSET, APP_MARKER, APP_SLOT_SIZE, BL_BASE, BL_MIN_LEN,
    BL_SIZE, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC, BOOTLOADER_SIZE, ImageVersion, SHIM_BASE,
    SHIM_MARKER, SHIM_SIZE, SLOT_B_BASE, is_slot_b_header, seal_bl_image, verify_app,
    verify_bl_slot,
};

/// Byte length of the loader/app identity marker.
pub const MARKER_LEN: usize = APP_MARKER.len();
/// Byte offset where executable Thumb code begins in a vector-less `PVAPP004` app.
pub const CODE_OFFSET: usize = APP_CODE_OFFSET;
const SHIM_CODE_OFFSET: usize = SHIM_VECTORS_LEN + MARKER_LEN;
const MIN_SHIM_LEN: usize = SHIM_CODE_OFFSET + 2;
const MIN_APP_LEN: usize = CODE_OFFSET + 2;

fn validate_role_vectors(
    raw: &[u8],
    base: u32,
    max_len: usize,
    marker: &[u8; 8],
    label: &str,
) -> Result<()> {
    ensure!(
        (MIN_SHIM_LEN..=max_len).contains(&raw.len()),
        "{label} must contain {MIN_SHIM_LEN}..={max_len} bytes (got {})",
        raw.len()
    );
    ensure!(
        raw.get(SHIM_VECTORS_LEN..SHIM_CODE_OFFSET) == Some(marker.as_slice()),
        "{label} marker mismatch at offset {SHIM_VECTORS_LEN}"
    );
    let msp = u32::from_le_bytes(raw[..4].try_into().context("truncated initial MSP")?);
    ensure!(
        msp == INITIAL_MSP,
        "invalid {label} initial MSP {msp:#010x}, expected {INITIAL_MSP:#010x}"
    );
    let code_start = base
        .checked_add(u32::try_from(SHIM_CODE_OFFSET)?)
        .context("code start overflow")?;
    let code_end = base
        .checked_add(u32::try_from(raw.len() - 2)?)
        .context("code end overflow")?;
    for (idx, chunk) in raw[4..SHIM_VECTORS_LEN]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
    {
        let vec = u32::from_le_bytes(*chunk);
        let target = vec & !1;
        ensure!(
            vec & 1 == 1 && (code_start..=code_end).contains(&target),
            "invalid {label} vector entry {} ({vec:#010x}, expected Thumb in {code_start:#010x}..={code_end:#010x})",
            idx + 1
        );
    }
    Ok(())
}

/// Validate an immutable Stage-0 micro-shim binary (`lcm-shim`, 256 B max).
pub fn validate_shim(raw: &[u8]) -> Result<()> {
    validate_role_vectors(raw, SHIM_BASE, SHIM_SIZE, SHIM_MARKER, "shim")?;
    audit::verify_binary(Policy::Standalone, SHIM_BASE, raw)?;
    Ok(())
}

/// Validate a sealed Stage-1 Slot A bootloader binary (`FWBL` at `0x0800_0100`).
pub fn validate_bootloader(raw: &[u8]) -> Result<()> {
    ensure!(
        (BL_MIN_LEN..=BL_SIZE).contains(&raw.len()),
        "bootloader must contain {BL_MIN_LEN}..={BL_SIZE} bytes (got {})",
        raw.len()
    );
    ensure!(
        verify_bl_slot(raw, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE).is_some(),
        "bootloader FWBL header or FNV-1a checksum invalid"
    );
    audit::verify_binary(Policy::Standalone, BL_BASE, raw)?;
    Ok(())
}

/// Seal a freshly linked Slot A bootloader binary (`FWBL`) with `body_len` and `fnv32`.
pub fn seal_bootloader(raw: &mut [u8]) -> Result<()> {
    seal_bl_image(raw, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)
        .context("failed to seal FWBL bootloader header")?;
    validate_bootloader(raw)
}

/// Seal a freshly linked Slot B updater binary (`FWB2`) with `body_len` and `fnv32`.
pub fn seal_bl_updater(raw: &mut [u8]) -> Result<()> {
    seal_bl_image(raw, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE)
        .context("failed to seal FWB2 bootloader updater header")?;
    validate_bl_updater(raw)
}

/// Validate a sealed Slot B bootloader updater binary (`FWB2` at `0x0800_0800`).
pub fn validate_bl_updater(raw: &[u8]) -> Result<()> {
    ensure!(
        (BL_MIN_LEN..=APP_BODY_SIZE).contains(&raw.len()),
        "bl-updater must contain {BL_MIN_LEN}..={APP_BODY_SIZE} bytes (got {})",
        raw.len()
    );
    ensure!(
        verify_bl_slot(raw, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE).is_some(),
        "bl-updater FWB2 header or FNV-1a checksum invalid"
    );
    audit::verify_binary(Policy::Standalone, SLOT_B_BASE, raw)?;
    Ok(())
}

/// Validate a raw vector-less `PVAPP004` application (or `FWB2` updater) binary linked at `APP_BASE`.
pub fn validate_app(raw: &[u8]) -> Result<()> {
    if is_slot_b_header(raw) {
        return validate_bl_updater(raw);
    }
    ensure!(
        (MIN_APP_LEN..=APP_BODY_SIZE).contains(&raw.len()),
        "application must contain {MIN_APP_LEN}..={APP_BODY_SIZE} bytes (got {})",
        raw.len()
    );
    ensure!(
        raw.get(..CODE_OFFSET) == Some(APP_MARKER.as_slice()),
        "application marker mismatch at offset 0 (expected PVAPP004)"
    );
    audit::verify_binary(Policy::App, APP_BASE, raw)?;
    Ok(())
}

/// Audit and package an application (or `FWB2` updater) body into the 14,336-byte slot.
pub fn package_app(version: ImageVersion, raw_app: &[u8]) -> Result<[u8; APP_SLOT_SIZE]> {
    let mut slot = [0xff; APP_SLOT_SIZE];
    package_app_into(version, raw_app, &mut slot)?;
    Ok(slot)
}

/// Audit and package an application (or `FWB2` updater) into an existing slot buffer.
pub fn package_app_into(
    version: ImageVersion,
    raw_app: &[u8],
    out: &mut [u8; APP_SLOT_SIZE],
) -> Result<()> {
    validate_app(raw_app)?;
    lcm_protocol::update::package_app_into(version, raw_app, out).context("package application")?;
    ensure!(
        verify_app(out) == Some(version),
        "packaged application failed verification"
    );
    Ok(())
}

/// Build a padded 16 KiB factory image: `lcm-shim` + Slot A `lcm-bootloader` + `lcm-app`.
pub fn create_bundle(
    shim_bin: &[u8],
    bootloader_bin: &[u8],
    version: ImageVersion,
    app_bin: &[u8],
) -> Result<Vec<u8>> {
    validate_shim(shim_bin)?;
    validate_bootloader(bootloader_bin)?;
    let mut image = vec![0xff; FLASH_SIZE];
    image[..shim_bin.len()].copy_from_slice(shim_bin);
    let bl_off = usize::try_from(BL_BASE - FLASH_BASE)?;
    image[bl_off..bl_off + bootloader_bin.len()].copy_from_slice(bootloader_bin);
    let app_slot: &mut [u8; APP_SLOT_SIZE] = (&mut image[BOOTLOADER_SIZE..])
        .try_into()
        .context("invalid app slot length")?;
    package_app_into(version, app_bin, app_slot)?;
    validate_bundle(&image)?;
    Ok(image)
}

/// Validate a complete 16 KiB factory image (`lcm-shim` + `FWBL` + `PVAPP004`/`FWB2` slot).
pub fn validate_bundle(bytes: &[u8]) -> Result<ImageVersion> {
    ensure!(
        bytes.len() == FLASH_SIZE,
        "factory bundle must be exactly {FLASH_SIZE} bytes"
    );
    let shim = &bytes[..SHIM_SIZE];
    validate_shim(trim_erased_tail(shim))?;
    let bl_off = usize::try_from(BL_BASE - FLASH_BASE)?;
    let bl_region = &bytes[bl_off..BOOTLOADER_SIZE];
    let declared_len = bl_region
        .get(8..10)
        .and_then(|s| <[u8; 2]>::try_from(s).ok())
        .map(|b| usize::from(u16::from_le_bytes(b)))
        .filter(|&len| (BL_MIN_LEN..=BL_SIZE).contains(&len))
        .unwrap_or(bl_region.len());
    validate_bootloader(&bl_region[..declared_len])?;
    let slot: &[u8; APP_SLOT_SIZE] = bytes[BOOTLOADER_SIZE..]
        .try_into()
        .context("invalid app slot length")?;
    let version = verify_app(slot).context("app slot manifest or checksum invalid")?;
    audit::verify_binary(
        Policy::App,
        APP_BASE,
        &bytes[BOOTLOADER_SIZE..BOOTLOADER_SIZE + APP_BODY_SIZE],
    )?;
    Ok(version)
}

fn trim_erased_tail(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|&byte| byte != 0xff)
        .map_or(0, |idx| ((idx + 2) & !1).min(bytes.len()));
    &bytes[..end]
}

#[cfg(test)]
pub(crate) fn test_app_image(len: usize) -> Vec<u8> {
    let mut out = vec![0xffu8; len];
    out[..CODE_OFFSET].copy_from_slice(APP_MARKER);
    out[CODE_OFFSET..CODE_OFFSET + 2].copy_from_slice(&[0xfe, 0xe7]);
    out
}

#[cfg(test)]
pub(crate) fn test_shim_image(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    out[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    let entry = SHIM_BASE + u32::try_from(SHIM_CODE_OFFSET).unwrap() + 1;
    for vector in out[4..SHIM_VECTORS_LEN].as_chunks_mut::<4>().0 {
        vector.copy_from_slice(&entry.to_le_bytes());
    }
    out[SHIM_VECTORS_LEN..SHIM_CODE_OFFSET].copy_from_slice(SHIM_MARKER);
    out[SHIM_CODE_OFFSET..SHIM_CODE_OFFSET + 2].copy_from_slice(&[0xfe, 0xe7]);
    out
}

#[cfg(test)]
pub(crate) fn test_bl_image(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let hdr = lcm_protocol::update::BlHeader {
        magic: *BL_SLOT_A_MAGIC,
        entry_pc: BL_BASE + u32::try_from(lcm_protocol::update::BL_HEADER_LEN).unwrap() + 1,
        body_len: 0,
        bl_version: 1,
        app_start_page: lcm_protocol::update::BOOTLOADER_PAGES_U8,
        fnv32: 0,
    };
    out[..lcm_protocol::update::BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    out[lcm_protocol::update::BL_HEADER_LEN..BL_MIN_LEN].copy_from_slice(&[0xfe, 0xe7]);
    seal_bootloader(&mut out).unwrap();
    out
}
