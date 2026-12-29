//! Rev 3 Stage 0 loader and single-slot application packaging.

use crate::chip::{FLASH_BASE, FLASH_SIZE};
use crate::firmware::audit::{self, Policy};
use anyhow::{Context, Result, ensure};
use hk32f030m::{INITIAL_MSP, VECTORS_LEN};
use lcm_protocol::stage0::{
    APP_BASE, APP_BODY_SIZE, APP_SLOT_SIZE, ImageVersion, STAGE0_MARKER, STAGE0_SIZE,
    package_stage0_app, verify_app,
};

/// IEEE 802.3 CRC-32 used by the Rev 3 staging bridge.
#[must_use]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Validate a raw Stage 0 loader binary before bundling or installation.
pub fn validate_stage0_loader(raw: &[u8]) -> Result<()> {
    ensure!(
        !raw.is_empty() && raw.len() <= STAGE0_SIZE,
        "Stage 0 loader must contain 1..={STAGE0_SIZE} bytes (got {})",
        raw.len()
    );
    ensure!(
        raw.len() >= VECTORS_LEN + STAGE0_MARKER.len(),
        "Stage 0 loader is too short for its marker"
    );
    ensure!(
        &raw[VECTORS_LEN..VECTORS_LEN + STAGE0_MARKER.len()] == STAGE0_MARKER,
        "Stage 0 loader marker is missing at offset {VECTORS_LEN}"
    );
    let msp = u32::from_le_bytes(raw[..4].try_into().context("truncated initial MSP")?);
    let reset = u32::from_le_bytes(raw[4..8].try_into().context("truncated reset vector")?);
    ensure!(
        msp == INITIAL_MSP,
        "invalid initial MSP {msp:#010x}, expected {INITIAL_MSP:#010x}"
    );
    let target = reset & !1;
    ensure!(
        reset & 1 == 1
            && (FLASH_BASE + u32::try_from(VECTORS_LEN)?..FLASH_BASE + u32::try_from(STAGE0_SIZE)?)
                .contains(&target),
        "invalid Stage 0 reset vector {reset:#010x}"
    );
    audit::verify_binary(Policy::Standalone, FLASH_BASE, raw)?;
    Ok(())
}

/// Audit and package a Stage 1 + App body into the 13,824-byte Rev 3 slot.
pub fn package_app(version: ImageVersion, raw_stage1: &[u8]) -> Result<[u8; APP_SLOT_SIZE]> {
    audit::verify_binary(Policy::Stage1App, APP_BASE, raw_stage1)?;
    let slot = package_stage0_app(version, raw_stage1).context("package Stage 1 application")?;
    ensure!(
        verify_app(&slot) == Some(version),
        "packaged Stage 0 application failed verification"
    );
    Ok(slot)
}

/// Build a padded 16 KiB Stage 0 loader plus application-slot image.
pub fn create_bundle(
    stage0_bin: &[u8],
    version: ImageVersion,
    stage1_bin: &[u8],
) -> Result<Vec<u8>> {
    validate_stage0_loader(stage0_bin)?;
    let app = package_app(version, stage1_bin)?;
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
        Policy::Stage1App,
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
mod tests {
    use super::*;

    #[test]
    fn crc_matches_ieee_check_value() {
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    }
}
