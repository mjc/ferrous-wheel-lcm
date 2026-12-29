//! Manifest parsing, encoding, and full-slot verification for Rev 3 Stage 0.

use hk32f030m::{INITIAL_MSP, PAGE_SIZE, VECTORS_LEN};
use vesc_protocol::{BeReader, BeWriter, LeReader, LeWriter};

use super::layout::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_SLOT_SIZE, CODE_OFFSET_U32, CRC_OFFSET,
    FIELDS_LEN, MANIFEST_MAGIC, MIN_APP_LEN_U32, STAGE1_APP_MARKER,
};
use crate::crc_from;
use crate::recovery::ImageVersion;

/// Validated metadata decoded from a Rev 3 manifest page.
#[derive(Clone, Copy)]
pub(super) struct ParsedManifest {
    pub(super) version: ImageVersion,
    pub(super) size: u16,
    pub(super) crc: u16,
}

#[inline(never)]
pub(super) fn parse_manifest(page: &[u8; PAGE_SIZE]) -> Option<ParsedManifest> {
    let (fields, _) = page.split_first_chunk::<FIELDS_LEN>()?;
    let mut reader = LeReader::new(fields);
    if reader.read_array::<8>().ok()? != *MANIFEST_MAGIC || reader.read_u32().ok()? != APP_BASE {
        return None;
    }
    let version = ImageVersion::try_new(reader.read_u32().ok()?)?;
    let raw_size = reader.read_u32().ok()?;
    if !(MIN_APP_LEN_U32..=APP_BODY_SIZE_U32).contains(&raw_size) {
        return None;
    }
    let size = u16::try_from(raw_size).ok()?;
    let (_, crc_tail) = page.split_first_chunk::<CRC_OFFSET>()?;
    let mut crc_reader = BeReader::new(crc_tail);
    let crc = crc_reader.read_u16().ok()?;
    Some(ParsedManifest { version, size, crc })
}

#[inline(never)]
pub(super) fn verify_components(
    body: &[u8; APP_BODY_SIZE],
    fields: &[u8; FIELDS_LEN],
    crc: u16,
    size: u16,
) -> bool {
    let mut vec_reader = LeReader::new(body);
    let (Ok(msp), Ok(reset)) = (vec_reader.read_u32(), vec_reader.read_u32()) else {
        return false;
    };
    if msp != INITIAL_MSP {
        return false;
    }
    let Some((_, after_vectors)) = body.split_first_chunk::<VECTORS_LEN>() else {
        return false;
    };
    let Some((marker, _)) = after_vectors.split_first_chunk::<8>() else {
        return false;
    };
    if marker != STAGE1_APP_MARKER {
        return false;
    }
    let reset_offset = (reset & !1).wrapping_sub(APP_BASE);
    if reset & 1 == 0
        || reset_offset < CODE_OFFSET_U32
        || reset_offset > u32::from(size).wrapping_sub(2)
    {
        return false;
    }
    crc_from(crc_from(0, fields), body) == crc
}

#[inline(never)]
pub(super) fn fill_manifest_page(scratch: &mut [u8; PAGE_SIZE], parsed: ParsedManifest) {
    scratch.fill(0xff);
    let (fields, tail) = scratch.split_at_mut(FIELDS_LEN);
    let mut writer = LeWriter::new(fields);
    let _ = writer.write_bytes(MANIFEST_MAGIC);
    let _ = writer.write_u32(APP_BASE);
    let _ = writer.write_u32(parsed.version.get());
    let _ = writer.write_u32(u32::from(parsed.size));
    let (_, crc_tail) = tail.split_at_mut(CRC_OFFSET - FIELDS_LEN);
    let mut crc_writer = BeWriter::new(crc_tail);
    let _ = crc_writer.write_u16(parsed.crc);
}

/// Validate the app manifest, vectors and CRC, returning its nonzero version.
#[inline(never)]
#[must_use]
pub fn verify_app(slot: &[u8; APP_SLOT_SIZE]) -> Option<ImageVersion> {
    let (body, manifest_page) = slot.split_first_chunk::<APP_BODY_SIZE>()?;
    let (manifest, _) = manifest_page.split_first_chunk::<PAGE_SIZE>()?;
    let parsed = parse_manifest(manifest)?;
    let (fields, _) = manifest.split_first_chunk::<FIELDS_LEN>()?;
    verify_components(body, fields, parsed.crc, parsed.size).then_some(parsed.version)
}
