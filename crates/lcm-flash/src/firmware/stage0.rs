//! Rev 3 Stage 0 loader and single-slot application packaging.

use crate::chip::{FLASH_BASE, FLASH_SIZE};
use crate::firmware::audit::{self, Policy};
use anyhow::{Context, Result, ensure};
use hk32f030m::{INITIAL_MSP, VECTORS_LEN};
use lcm_protocol::stage0::{
    APP_BASE, APP_BODY_SIZE, APP_SLOT_SIZE, ImageVersion, STAGE0_MARKER, STAGE0_SIZE,
    STAGE1_APP_MARKER, package_stage0_app, verify_app,
};

pub use lcm_protocol::stage0::crc32_ieee;

/// Byte length of the loader/app identity marker immediately following the vector table.
pub const MARKER_LEN: usize = STAGE0_MARKER.len();
/// Byte offset where executable Thumb code begins after the vectors and marker.
pub const CODE_OFFSET: usize = VECTORS_LEN + MARKER_LEN;
const MIN_CODE_LEN: usize = CODE_OFFSET + 2;

fn validate_role_vectors(
    raw: &[u8],
    base: u32,
    max_len: usize,
    marker: &[u8; 8],
    label: &str,
) -> Result<()> {
    ensure!(
        (MIN_CODE_LEN..=max_len).contains(&raw.len()),
        "{label} must contain {MIN_CODE_LEN}..={max_len} bytes (got {})",
        raw.len()
    );
    ensure!(
        raw.get(VECTORS_LEN..CODE_OFFSET) == Some(marker.as_slice()),
        "{label} marker mismatch at offset {VECTORS_LEN}"
    );
    let msp = u32::from_le_bytes(raw[..4].try_into().context("truncated initial MSP")?);
    ensure!(
        msp == INITIAL_MSP,
        "invalid {label} initial MSP {msp:#010x}, expected {INITIAL_MSP:#010x}"
    );
    let code_start = base
        .checked_add(u32::try_from(CODE_OFFSET)?)
        .context("code start overflow")?;
    let code_end = base
        .checked_add(u32::try_from(raw.len() - 2)?)
        .context("code end overflow")?;
    for (idx, chunk) in raw[4..VECTORS_LEN].as_chunks::<4>().0.iter().enumerate() {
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

/// Validate a raw Stage 0 loader binary before bundling or installation.
pub fn validate_stage0_loader(raw: &[u8]) -> Result<()> {
    validate_role_vectors(
        raw,
        FLASH_BASE,
        STAGE0_SIZE,
        STAGE0_MARKER,
        "Stage 0 loader",
    )?;
    audit::verify_binary(Policy::Standalone, FLASH_BASE, raw)?;
    Ok(())
}

/// Validate a raw application binary linked at `stage0::APP_BASE`.
pub fn validate_app(raw: &[u8]) -> Result<()> {
    validate_role_vectors(
        raw,
        APP_BASE,
        APP_BODY_SIZE,
        STAGE1_APP_MARKER,
        "application",
    )?;
    audit::verify_binary(Policy::App, APP_BASE, raw)?;
    Ok(())
}

/// Audit and package a application body into the 13,824-byte Rev 3 slot.
pub fn package_app(version: ImageVersion, raw_app: &[u8]) -> Result<[u8; APP_SLOT_SIZE]> {
    validate_app(raw_app)?;
    let slot = package_stage0_app(version, raw_app).context("package App application")?;
    ensure!(
        verify_app(&slot) == Some(version),
        "packaged Stage 0 application failed verification"
    );
    Ok(slot)
}

/// Build a padded 16 KiB Stage 0 loader plus application-slot image.
pub fn create_bundle(stage0_bin: &[u8], version: ImageVersion, app_bin: &[u8]) -> Result<Vec<u8>> {
    validate_stage0_loader(stage0_bin)?;
    let app = package_app(version, app_bin)?;
    let mut image = vec![0xff; FLASH_SIZE];
    image[..stage0_bin.len()].copy_from_slice(stage0_bin);
    image[STAGE0_SIZE..].copy_from_slice(&app);
    validate_bundle(&image)?;
    Ok(image)
}

/// Validate a complete 16 KiB Stage 0 first-install image and return its app version.
pub fn validate_bundle(bytes: &[u8]) -> Result<ImageVersion> {
    ensure!(
        bytes.len() == FLASH_SIZE,
        "Stage 0 bundle must be exactly {FLASH_SIZE} bytes"
    );
    let stage0 = &bytes[..STAGE0_SIZE];
    validate_stage0_loader(trim_erased_tail(stage0))?;
    let slot: &[u8; APP_SLOT_SIZE] = bytes[STAGE0_SIZE..]
        .try_into()
        .context("invalid Stage 0 app slot length")?;
    let version = verify_app(slot).context("Stage 0 app slot manifest or checksum invalid")?;
    audit::verify_binary(Policy::Standalone, FLASH_BASE, stage0)?;
    audit::verify_binary(
        Policy::App,
        APP_BASE,
        &bytes[STAGE0_SIZE..STAGE0_SIZE + APP_BODY_SIZE],
    )?;
    Ok(version)
}

fn trim_erased_tail(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|&byte| byte != 0xff)
        .map_or(0, |idx| idx + 1);
    &bytes[..end]
}

#[cfg(test)]
pub(crate) fn test_image(base: u32, marker: [u8; MARKER_LEN], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    out[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    let entry = base + u32::try_from(CODE_OFFSET).unwrap() + 1;
    for vector in out[4..VECTORS_LEN].as_chunks_mut::<4>().0 {
        vector.copy_from_slice(&entry.to_le_bytes());
    }
    out[VECTORS_LEN..CODE_OFFSET].copy_from_slice(&marker);
    out[CODE_OFFSET..CODE_OFFSET + 2].copy_from_slice(&[0xfe, 0xe7]);
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_ieee_check_value() {
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    }
}
