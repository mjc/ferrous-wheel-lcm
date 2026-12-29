//! Revision 3 single-slot recovery protocol for the compact bootloader.
//!
//! The bootloader occupies the first `BOOTLOADER_PAGES_U8` flash pages (20 pages = 2,560 B).
//! The remaining flash is one application slot whose manifest page is written
//! only after the body verifies.

#[cfg(not(target_os = "none"))]
mod host;
mod layout;
mod manifest;
#[cfg(test)]
mod tests;
mod transfer;

pub use crate::ImageVersion;
#[cfg(not(target_os = "none"))]
pub use host::{Sender, UpdateError, package_app};
pub use layout::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_MARKER, APP_PAGES_U8, APP_SLOT_SIZE,
    APP_WRITABLE_MASK, BOOTLOADER_MARKER, BOOTLOADER_PAGES_U8, BOOTLOADER_SIZE,
    BOOTLOADER_SIZE_U32, BOOTLOADER_WRPR_MASK, BodyPage, CONFIRM_LEN, DONE_PAGE_INDEX,
    ENTER_OTA_FRAME, FRAME_PREFIX, MANIFEST_MAGIC, MANIFEST_PAGE_INDEX, MIN_APP_LEN, PageIndex,
    REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN, Storage,
};
pub use manifest::verify_app;
pub use transfer::{InstallStep, Installer, Message, decode_request_payload, encode_response_into};
