//! Rev 3 Stage 0 loader and single-slot application packaging.

use crate::chip::{FLASH_BASE, FLASH_SIZE};
use crate::firmware::audit::{self, Policy};
use crate::firmware::dual_slot::{APP_MARKER, CODE_OFFSET};
use anyhow::{Context, Result, ensure};
use hk32f030m::{INITIAL_MSP, VECTORS_LEN};
use lcm_protocol::recovery::{
    APP_BODY_SIZE as LEGACY_APP_BODY_SIZE, SlotId, Slots, VerifiedImages, package_slot,
};
use lcm_protocol::stage0::{
    APP_BASE, APP_BODY_SIZE, APP_SLOT_SIZE, ImageVersion, STAGE0_MARKER, STAGE0_SIZE,
    STAGE1_APP_MARKER, package_stage0_app, verify_app,
};

const MIN_CODE_LEN: usize = CODE_OFFSET + 2;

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

/// Validate a raw Stage 1 + App binary linked at `stage0::APP_BASE`.
pub fn validate_stage1_app(raw: &[u8]) -> Result<()> {
    validate_role_vectors(
        raw,
        APP_BASE,
        APP_BODY_SIZE,
        STAGE1_APP_MARKER,
        "Stage 1 + App",
    )?;
    audit::verify_binary(Policy::Stage1App, APP_BASE, raw)?;
    Ok(())
}

fn extract_embedded_stage0<'a>(raw: &'a [u8], label: &str) -> Result<&'a [u8; STAGE0_SIZE]> {
    let mut candidates =
        raw.windows(STAGE0_MARKER.len())
            .enumerate()
            .filter_map(|(marker_pos, window)| {
                if window != STAGE0_MARKER {
                    return None;
                }
                let embed_start = marker_pos.checked_sub(VECTORS_LEN)?;
                let embed_end = embed_start.checked_add(STAGE0_SIZE)?;
                let slice = raw.get(embed_start..embed_end)?;
                let msp = u32::from_le_bytes(slice.get(..4)?.try_into().ok()?);
                if msp != INITIAL_MSP {
                    return None;
                }
                slice.try_into().ok()
            });
    let embedded: &'a [u8; STAGE0_SIZE] = candidates.next().ok_or_else(|| {
        anyhow::anyhow!(
            "{label} does not contain a full {STAGE0_SIZE}-byte embedded Stage 0 image with INITIAL_MSP and `PVSTG003`"
        )
    })?;
    ensure!(
        candidates.next().is_none(),
        "{label} contains ambiguous duplicate embedded Stage 0 images"
    );
    Ok(embedded)
}

/// Validate a one-shot legacy slot migrator linked at `slot.base()`.
pub fn validate_migrator(slot: SlotId, raw: &[u8]) -> Result<()> {
    let label = match slot {
        SlotId::A => "Slot A migrator",
        SlotId::B => "Slot B migrator",
    };
    validate_role_vectors(raw, slot.base(), LEGACY_APP_BODY_SIZE, APP_MARKER, label)?;
    let embedded = extract_embedded_stage0(raw, label)?;
    validate_stage0_loader(trim_erased_tail(embedded))
        .with_context(|| format!("{label} embedded Stage 0 image failed validation"))?;
    audit::verify_binary(Policy::Standalone, slot.base(), raw)?;
    Ok(())
}

/// Validate and package both legacy slot migrators into an 8,192-byte legacy `.lcm` payload,
/// verifying byte-for-byte equality of both embedded Stage 0 spans against `expected_stage0`.
pub fn package_migrator_slots(
    expected_stage0: &[u8],
    version: ImageVersion,
    a: &[u8],
    b: &[u8],
) -> Result<Slots> {
    ensure!(
        version.get() >= 2,
        "migrator version must be >= 2 to upgrade factory v1 slots (got {})",
        version.get()
    );
    validate_stage0_loader(expected_stage0)?;
    let mut expected_padded = [0xffu8; STAGE0_SIZE];
    expected_padded[..expected_stage0.len()].copy_from_slice(expected_stage0);

    validate_migrator(SlotId::A, a)?;
    validate_migrator(SlotId::B, b)?;
    ensure!(
        extract_embedded_stage0(a, "Slot A migrator")? == &expected_padded,
        "Slot A migrator embedded Stage 0 bytes do not match the verified Stage 0 binary"
    );
    ensure!(
        extract_embedded_stage0(b, "Slot B migrator")? == &expected_padded,
        "Slot B migrator embedded Stage 0 bytes do not match the verified Stage 0 binary"
    );
    let slot_a = package_slot(SlotId::A, version, a)
        .ok_or_else(|| anyhow::anyhow!("failed to package Slot A migrator"))?;
    let slot_b = package_slot(SlotId::B, version, b)
        .ok_or_else(|| anyhow::anyhow!("failed to package Slot B migrator"))?;
    let slots: Slots = [slot_a, slot_b];
    VerifiedImages::verify(&slots).context("packaged migrator slots failed verification")?;
    Ok(slots)
}

/// Audit and package a Stage 1 + App body into the 13,824-byte Rev 3 slot.
pub fn package_app(version: ImageVersion, raw_stage1: &[u8]) -> Result<[u8; APP_SLOT_SIZE]> {
    validate_stage1_app(raw_stage1)?;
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
