//! Host-side bootloader packaging and page responder.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{BeWriter, LeWriter, parse_short_frame};

use super::layout::{
    APP_BASE, APP_BODY_SIZE, APP_SLOT_SIZE, CRC_OFFSET, FIELDS_LEN, MANIFEST_MAGIC, MIN_APP_LEN,
    REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN,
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
    /// Application image fails its manifest, vector or checksum validation.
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

/// Build a padded single-slot application with a committed manifest.
pub fn package_app(
    version: ImageVersion,
    app_body: &[u8],
) -> Result<[u8; APP_SLOT_SIZE], UpdateError> {
    if !(MIN_APP_LEN..=APP_BODY_SIZE).contains(&app_body.len()) {
        return Err(UpdateError::InvalidBodyLength);
    }
    let mut slot = [0xff; APP_SLOT_SIZE];
    slot[..app_body.len()].copy_from_slice(app_body);
    let size = u32::try_from(app_body.len()).map_err(|_| UpdateError::InvalidBodyLength)?;
    {
        let mut writer = LeWriter::new(&mut slot[APP_BODY_SIZE..APP_BODY_SIZE + FIELDS_LEN]);
        let _ = writer.write_bytes(MANIFEST_MAGIC);
        let _ = writer.write_u32(APP_BASE);
        let _ = writer.write_u32(version.get());
        let _ = writer.write_u32(size);
    }
    let (body, manifest) = slot.split_at_mut(APP_BODY_SIZE);
    let crc = crc_from(crc_from(0, &manifest[..FIELDS_LEN]), body);
    let mut crc_writer = BeWriter::new(&mut manifest[CRC_OFFSET..]);
    let _ = crc_writer.write_u16(crc);
    Ok(slot)
}

/// Host-side responder for the bootloader request stream.
pub struct Sender {
    image: [u8; APP_SLOT_SIZE],
}

impl Sender {
    /// Prepare one validated app image for transfer.
    pub fn new(image: [u8; APP_SLOT_SIZE]) -> Result<Self, UpdateError> {
        verify_app(&image).ok_or(UpdateError::InvalidImage)?;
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
