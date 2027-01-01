//! Manifest parsing, encoding, and full-slot verification for vector-less `PVAPP004` images
//! and Slot B (`FWB2`) bootloader updater images.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{BeWriter, LeWriter};

use super::bootloader::{is_slot_b_header, verify_bl_slot};
use super::layout::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET_U32, APP_MARKER, APP_MARKER_LEN,
    APP_SLOT_SIZE, BL_SLOT_B_MAGIC, MANIFEST_APP_BASE_OFFSET, MANIFEST_BODY_SIZE_OFFSET,
    MANIFEST_CRC_OFFSET, MANIFEST_ENTRY_PC_OFFSET, MANIFEST_FIELDS_LEN, MANIFEST_MAGIC,
    MANIFEST_VERSION_OFFSET, MIN_APP_LEN_U32, SLOT_B_BASE,
};
use crate::ImageVersion;
use crate::crc_from;

/// Why a manifest's fixed fields could not be parsed safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestParseError {
    /// The image marker does not match `PVAPP004`.
    InvalidMagic,
    /// The manifest names a different application slot base.
    InvalidBase,
    /// The release version is zero or invalid.
    InvalidVersion,
    /// The declared body length is outside the application body.
    InvalidLength,
    /// The Thumb entry is even, before executable code, or lacks a full halfword in the image.
    InvalidEntry,
}

/// A manifest whose image length, version, Thumb entry, and CRC fields are structurally valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Manifest {
    version: ImageVersion,
    image_len: u16,
    entry_pc: u32,
    crc: u16,
}

impl Manifest {
    /// The release version carried by this manifest.
    #[must_use]
    pub const fn version(self) -> ImageVersion {
        self.version
    }

    /// The declared image length in bytes, including its body header and code.
    #[must_use]
    pub const fn image_len(self) -> u16 {
        self.image_len
    }

    /// The validated Thumb entry address.
    #[must_use]
    pub const fn entry_pc(self) -> u32 {
        self.entry_pc
    }

    /// The expected CRC-16 over the original manifest fields and full padded body.
    #[must_use]
    pub const fn crc(self) -> u16 {
        self.crc
    }
}

/// Validate a `PVAPP004` manifest's magic, slot base, body length, and Thumb entry bounds,
/// returning `(image_len, entry_pc)`.
#[inline(always)]
pub fn validate_manifest_header(page: &[u8; PAGE_SIZE]) -> Result<(u16, u32), ManifestParseError> {
    let (field_chunks, _) = page.as_chunks::<MANIFEST_FIELDS_LEN>();
    let fields = &field_chunks[0];
    if read_u32(fields, MANIFEST_APP_BASE_OFFSET) != APP_BASE {
        return Err(ManifestParseError::InvalidBase);
    }
    if read_u32(fields, 4) != read_magic(4) || read_u32(fields, 0) != read_magic(0) {
        return Err(ManifestParseError::InvalidMagic);
    }
    let raw_len = read_u32(fields, MANIFEST_BODY_SIZE_OFFSET);
    if !(MIN_APP_LEN_U32..=APP_BODY_SIZE_U32).contains(&raw_len) {
        return Err(ManifestParseError::InvalidLength);
    }
    let image_len = u16::try_from(raw_len).map_err(|_| ManifestParseError::InvalidLength)?;
    let entry_pc = read_u32(fields, MANIFEST_ENTRY_PC_OFFSET);
    if entry_pc & 1 == 0
        || entry_pc <= APP_BASE + APP_CODE_OFFSET_U32
        || entry_pc >= APP_BASE + raw_len
    {
        return Err(ManifestParseError::InvalidEntry);
    }
    Ok((image_len, entry_pc))
}

/// Read and validate the nonzero image version from a `PVAPP004` manifest page.
#[inline(always)]
pub fn manifest_version(page: &[u8; PAGE_SIZE]) -> Result<ImageVersion, ManifestParseError> {
    let (field_chunks, _) = page.as_chunks::<MANIFEST_FIELDS_LEN>();
    ImageVersion::try_new(read_u32(&field_chunks[0], MANIFEST_VERSION_OFFSET))
        .ok_or(ManifestParseError::InvalidVersion)
}

/// Decode and validate the fixed fields in a `PVAPP004` manifest page.
#[inline(always)]
pub fn parse_manifest(page: &[u8; PAGE_SIZE]) -> Result<Manifest, ManifestParseError> {
    let (image_len, entry_pc) = validate_manifest_header(page)?;
    let crc = u16::from_be_bytes([page[MANIFEST_CRC_OFFSET], page[MANIFEST_CRC_OFFSET + 1]]);
    let version = manifest_version(page)?;
    Ok(Manifest {
        version,
        image_len,
        entry_pc,
        crc,
    })
}

fn read_magic(offset: usize) -> u32 {
    read_u32(MANIFEST_MAGIC, offset)
}

#[inline(always)]
fn read_u32<const N: usize>(bytes: &[u8; N], offset: usize) -> u32 {
    u32::from_le_bytes(bytes.as_chunks::<4>().0[offset / 4])
}

#[inline(never)]
pub(super) fn verify_components(
    body: &[u8; APP_BODY_SIZE],
    fields: &[u8; MANIFEST_FIELDS_LEN],
    parsed: Manifest,
) -> bool {
    let valid = if is_slot_b_header(body) {
        verify_bl_slot(
            body,
            BL_SLOT_B_MAGIC,
            SLOT_B_BASE,
            usize::from(parsed.image_len),
        ) == Some(parsed.entry_pc)
    } else {
        &body[..APP_MARKER_LEN] == APP_MARKER
    };
    valid && crc_from(crc_from(0, fields), body) == parsed.crc
}

#[inline(never)]
pub(super) fn fill_manifest_page(scratch: &mut [u8; PAGE_SIZE], parsed: Manifest) {
    scratch.fill(0xff);
    let (fields, tail) = scratch.split_at_mut(MANIFEST_FIELDS_LEN);
    let mut writer = LeWriter::new(fields);
    let _ = writer.write_bytes(MANIFEST_MAGIC);
    let _ = writer.write_u32(APP_BASE);
    let _ = writer.write_u32(parsed.version().get());
    let _ = writer.write_u32(u32::from(parsed.image_len()));
    let _ = writer.write_u32(parsed.entry_pc());
    let (_, crc_tail) = tail.split_at_mut(MANIFEST_CRC_OFFSET - MANIFEST_FIELDS_LEN);
    let mut crc_writer = BeWriter::new(crc_tail);
    let _ = crc_writer.write_u16(parsed.crc());
}

/// Validate the app manifest, marker (or `FWB2` Slot B header), `entry_pc`, and CRC,
/// returning its nonzero version.
#[inline(never)]
#[must_use]
pub fn verify_app(slot: &[u8; APP_SLOT_SIZE]) -> Option<ImageVersion> {
    let (body_chunks, manifest_page) = slot.as_chunks::<APP_BODY_SIZE>();
    let body = &body_chunks[0];
    let (manifest_chunks, _) = manifest_page.as_chunks::<PAGE_SIZE>();
    let manifest = &manifest_chunks[0];
    let parsed = parse_manifest(manifest).ok()?;
    let (field_chunks, _) = manifest.as_chunks::<MANIFEST_FIELDS_LEN>();
    let fields = &field_chunks[0];
    verify_components(body, fields, parsed).then_some(parsed.version())
}
