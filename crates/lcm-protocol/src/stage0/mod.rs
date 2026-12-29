//! Revision 3 single-slot recovery protocol for the compact Stage 0 loader.
//!
//! Stage 0 occupies the first `STAGE0_PAGES_U8` flash pages (20 pages = 2,560 B).
//! The remaining flash is one application slot whose manifest page is written
//! only after the body verifies.

#[cfg(not(target_os = "none"))]
mod host;
mod layout;
mod manifest;
#[cfg(test)]
mod tests;
mod transfer;

pub use crate::recovery::ImageVersion;
#[cfg(not(target_os = "none"))]
pub use host::{Stage0Error, Stage0Sender, package_stage0_app};
pub use layout::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_PAGES_U8, APP_SLOT_SIZE, APP_WRITABLE_MASK,
    CONFIRM_LEN, DONE_PAGE_INDEX, ENTER_OTA_FRAME, FRAME_PREFIX, MANIFEST_MAGIC,
    MANIFEST_PAGE_INDEX, MIN_APP_LEN, REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN,
    STAGE0_MARKER, STAGE0_PAGES_U8, STAGE0_SIZE, STAGE0_SIZE_U32, STAGE0_WRPR_MASK,
    STAGE1_APP_MARKER, Stage0BodyPage, Stage0PageIndex, Stage0Storage,
};
pub use manifest::verify_app;
pub use transfer::{
    Stage0Step, Stage0Transfer, Stage0WireEvent, decode_request_payload, encode_response_into,
};

/// Compute bitwise IEEE 802.3 CRC-32 without a lookup table (shared by bridge and host CLI).
#[must_use]
pub const fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    let mut i = 0;
    while i < bytes.len() {
        crc ^= u32::from_le_bytes([bytes[i], 0, 0, 0]);
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        i += 1;
    }
    !crc
}
