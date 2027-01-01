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

/// Validated metadata decoded from a `PVAPP004` manifest page.
#[derive(Clone, Copy)]
pub(super) struct ParsedManifest {
    pub(super) version: ImageVersion,
    pub(super) size: u16,
    pub(super) entry_pc: u32,
    pub(super) crc: u16,
}

#[inline(never)]
pub(super) fn parse_manifest(page: &[u8; PAGE_SIZE]) -> Option<ParsedManifest> {
    let fields = &page[..MANIFEST_FIELDS_LEN];
    if fields[..APP_MARKER_LEN] != *MANIFEST_MAGIC
        || u32::from_le_bytes([
            fields[MANIFEST_APP_BASE_OFFSET],
            fields[MANIFEST_APP_BASE_OFFSET + 1],
            fields[MANIFEST_APP_BASE_OFFSET + 2],
            fields[MANIFEST_APP_BASE_OFFSET + 3],
        ]) != APP_BASE
    {
        return None;
    }
    let version = ImageVersion::try_new(u32::from_le_bytes([
        fields[MANIFEST_VERSION_OFFSET],
        fields[MANIFEST_VERSION_OFFSET + 1],
        fields[MANIFEST_VERSION_OFFSET + 2],
        fields[MANIFEST_VERSION_OFFSET + 3],
    ]))?;
    let raw_size = u32::from_le_bytes([
        fields[MANIFEST_BODY_SIZE_OFFSET],
        fields[MANIFEST_BODY_SIZE_OFFSET + 1],
        fields[MANIFEST_BODY_SIZE_OFFSET + 2],
        fields[MANIFEST_BODY_SIZE_OFFSET + 3],
    ]);
    if !(MIN_APP_LEN_U32..=APP_BODY_SIZE_U32).contains(&raw_size) {
        return None;
    }
    let entry_pc = u32::from_le_bytes([
        fields[MANIFEST_ENTRY_PC_OFFSET],
        fields[MANIFEST_ENTRY_PC_OFFSET + 1],
        fields[MANIFEST_ENTRY_PC_OFFSET + 2],
        fields[MANIFEST_ENTRY_PC_OFFSET + 3],
    ]);
    let size = u16::try_from(raw_size).unwrap_or(u16::MAX);
    let crc = u16::from_be_bytes([page[MANIFEST_CRC_OFFSET], page[MANIFEST_CRC_OFFSET + 1]]);
    Some(ParsedManifest {
        version,
        size,
        entry_pc,
        crc,
    })
}

#[inline(never)]
pub(super) fn verify_components(
    body: &[u8; APP_BODY_SIZE],
    fields: &[u8; MANIFEST_FIELDS_LEN],
    parsed: ParsedManifest,
) -> bool {
    let body_ok = if is_slot_b_header(body) {
        verify_bl_slot(body, BL_SLOT_B_MAGIC, SLOT_B_BASE, usize::from(parsed.size))
            == Some(parsed.entry_pc)
    } else {
        let marker = &body[..APP_MARKER_LEN];
        if marker != APP_MARKER {
            return false;
        }
        let entry_offset = (parsed.entry_pc & !1).wrapping_sub(APP_BASE);
        (parsed.entry_pc & 1) == 1
            && entry_offset >= APP_CODE_OFFSET_U32
            && entry_offset <= u32::from(parsed.size).wrapping_sub(2)
    };
    if !body_ok {
        return false;
    }
    crc_from(crc_from(0, fields), body) == parsed.crc
}

#[inline(never)]
pub(super) fn fill_manifest_page(scratch: &mut [u8; PAGE_SIZE], parsed: ParsedManifest) {
    scratch.fill(0xff);
    let (fields, tail) = scratch.split_at_mut(MANIFEST_FIELDS_LEN);
    let mut writer = LeWriter::new(fields);
    let _ = writer.write_bytes(MANIFEST_MAGIC);
    let _ = writer.write_u32(APP_BASE);
    let _ = writer.write_u32(parsed.version.get());
    let _ = writer.write_u32(u32::from(parsed.size));
    let _ = writer.write_u32(parsed.entry_pc);
    let (_, crc_tail) = tail.split_at_mut(MANIFEST_CRC_OFFSET - MANIFEST_FIELDS_LEN);
    let mut crc_writer = BeWriter::new(crc_tail);
    let _ = crc_writer.write_u16(parsed.crc);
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
    let parsed = parse_manifest(manifest)?;
    let (field_chunks, _) = manifest.as_chunks::<MANIFEST_FIELDS_LEN>();
    let fields = &field_chunks[0];
    verify_components(body, fields, parsed).then_some(parsed.version)
}
