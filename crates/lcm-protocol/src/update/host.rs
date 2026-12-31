//! Host-side bootloader packaging and page responder.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{BeWriter, LeWriter, parse_short_frame};

use super::bootloader::{is_slot_b_header, verify_bl_slot};
use super::layout::{
    APP_BASE, APP_BODY_SIZE, APP_CODE_OFFSET_U32, APP_SLOT_SIZE, BL_SLOT_B_MAGIC, CRC_OFFSET,
    FIELDS_LEN, MANIFEST_MAGIC, MIN_APP_LEN, REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN,
    SLOT_B_BASE,
};
use super::manifest::verify_app;
use super::transfer::{Message, decode_request_payload, encode_response_into};
use crate::ImageVersion;
use crate::crc_from;

/// Errors returned while preparing or responding to a bootloader transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateError {
    /// Application body length is outside the supported bounds.
    InvalidBodyLength,
    /// Application image fails its manifest, entry address or checksum validation.
    InvalidImage,
    /// Request framing or checksum is invalid.
    InvalidRequest,
    /// Requested page lies outside the application slot.
    PageOutOfRange,
}

impl core::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::InvalidBodyLength => "invalid application body length",
            Self::InvalidImage => "invalid application image",
            Self::InvalidRequest => "invalid bootloader request",
            Self::PageOutOfRange => "out of range bootloader page",
        })
    }
}

impl core::error::Error for UpdateError {}

/// Build a padded single-slot application with a committed `PVAPP004` manifest.
///
/// For `FWB2` Slot B bootloader updater images, `entry_pc` is extracted from
/// the validated 16-byte header. For normal `PVAPP004` apps, `entry_pc` defaults
/// to `APP_BASE + APP_CODE_OFFSET + 1`.
pub fn package_app(
    version: ImageVersion,
    app_body: &[u8],
) -> Result<[u8; APP_SLOT_SIZE], UpdateError> {
    let mut slot = [0xff; APP_SLOT_SIZE];
    package_app_into(version, app_body, &mut slot)?;
    Ok(slot)
}

/// Build a padded single-slot application directly into the supplied buffer.
pub fn package_app_into(
    version: ImageVersion,
    app_body: &[u8],
    out: &mut [u8; APP_SLOT_SIZE],
) -> Result<(), UpdateError> {
    let entry_pc = if is_slot_b_header(app_body) {
        verify_bl_slot(app_body, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE)
            .ok_or(UpdateError::InvalidImage)?
    } else {
        APP_BASE + APP_CODE_OFFSET_U32 + 1
    };
    package_app_with_entry_into(version, app_body, entry_pc, out)
}

/// Build a padded single-slot application with an explicit Thumb `entry_pc`.
pub fn package_app_with_entry(
    version: ImageVersion,
    app_body: &[u8],
    entry_pc: u32,
) -> Result<[u8; APP_SLOT_SIZE], UpdateError> {
    let mut slot = [0xff; APP_SLOT_SIZE];
    package_app_with_entry_into(version, app_body, entry_pc, &mut slot)?;
    Ok(slot)
}

/// Build a padded single-slot application with an explicit Thumb `entry_pc`
/// directly into the supplied buffer.
pub fn package_app_with_entry_into(
    version: ImageVersion,
    app_body: &[u8],
    entry_pc: u32,
    out: &mut [u8; APP_SLOT_SIZE],
) -> Result<(), UpdateError> {
    if !(MIN_APP_LEN..=APP_BODY_SIZE).contains(&app_body.len()) {
        return Err(UpdateError::InvalidBodyLength);
    }
    out[..app_body.len()].copy_from_slice(app_body);
    out[app_body.len()..].fill(0xff);
    let size = u32::try_from(app_body.len()).map_err(|_| UpdateError::InvalidBodyLength)?;
    {
        let mut writer = LeWriter::new(&mut out[APP_BODY_SIZE..APP_BODY_SIZE + FIELDS_LEN]);
        let _ = writer.write_bytes(MANIFEST_MAGIC);
        let _ = writer.write_u32(APP_BASE);
        let _ = writer.write_u32(version.get());
        let _ = writer.write_u32(size);
        let _ = writer.write_u32(entry_pc);
    }
    let (body, manifest) = out.split_at_mut(APP_BODY_SIZE);
    let crc = crc_from(crc_from(0, &manifest[..FIELDS_LEN]), body);
    let mut crc_writer = BeWriter::new(&mut manifest[CRC_OFFSET..]);
    let _ = crc_writer.write_u16(crc);
    Ok(())
}

/// Host-side responder for the bootloader request stream.
pub struct Sender<'a> {
    image: &'a [u8; APP_SLOT_SIZE],
}

impl<'a> Sender<'a> {
    /// Prepare one validated app image for transfer.
    pub fn new(image: &'a [u8; APP_SLOT_SIZE]) -> Result<Self, UpdateError> {
        verify_app(image).ok_or(UpdateError::InvalidImage)?;
        Ok(Self { image })
    }

    /// Fill a response to a valid request or confirmation.
    pub fn respond(
        &self,
        request: &[u8; REQUEST_LEN],
        response: &mut [u8; RESPONSE_LEN],
    ) -> Result<bool, UpdateError> {
        let payload = parse_short_frame(request).ok_or(UpdateError::InvalidRequest)?;
        let request_payload: &[u8; REQUEST_PAYLOAD_LEN] = payload
            .try_into()
            .map_err(|_| UpdateError::InvalidRequest)?;
        let event = decode_request_payload(request_payload).ok_or(UpdateError::InvalidRequest)?;
        let Message::Request { page: index, .. } = event else {
            return Ok(false);
        };
        let page_bytes: &[u8; PAGE_SIZE] = self
            .image
            .get(index.byte_range())
            .ok_or(UpdateError::PageOutOfRange)?
            .try_into()
            .map_err(|_| UpdateError::PageOutOfRange)?;
        if !encode_response_into(request_payload, page_bytes, response) {
            return Err(UpdateError::InvalidRequest);
        }
        Ok(true)
    }
}
