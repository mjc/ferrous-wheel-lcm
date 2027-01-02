//! Revision 4 immutable-shim + dual-slot bootloader recovery protocol.
//!
//! Flash layout (16 KiB = 128 x 128 B pages):
//! - Pages `0..2` (`0x0800_0000..0x0800_0100`, 256 B): immutable Stage-0 micro-shim (`lcm-shim`).
//! - Pages `2..16` (`0x0800_0100..0x0800_0800`, 1,792 B): updatable Stage-1 bootloader Slot A (`FWBL`).
//! - Pages `16..127` (`0x0800_0800..0x0800_3F80`, 14,208 B): vector-less app body (`PVAPP004`)
//!   or temporary Slot B bootloader updater (`FWB2`).
//! - Page `127` (`0x0800_3F80..0x0800_4000`, 128 B): app manifest page written last.

mod bootloader;
#[cfg(not(target_os = "none"))]
mod host;
mod layout;
mod manifest;
mod shim;
#[cfg(test)]
mod tests;
mod transfer;

/// Numeric image ID used for the current named firmware release.
pub const V0_0_2_IMAGE_ID: u32 = 2;
/// Human-readable tag used in packaged filenames for [`V0_0_2_IMAGE_ID`].
pub const V0_0_2_IMAGE_TAG: &str = "v0.0.2";

pub use crate::ImageVersion;
pub use bootloader::{
    BL_APP_START_PAGE_OFFSET, BL_BODY_LEN_OFFSET, BL_ENTRY_PC_OFFSET, BL_FNV_LEN, BL_FNV_OFFSET,
    BL_MIN_LEN, BL_VERSION_CURRENT, BL_VERSION_OFFSET, BlHeader, BootSlot, FNV1A_OFFSET_BASIS,
    FNV1A_PRIME, ResidentBootloader, SlotBodyPage, StagedUpdater, bootloader_fnv1a,
    is_slot_b_header, seal_bl_image, verify_bl_slot, verify_bl_slot_aligned,
};
#[cfg(not(target_os = "none"))]
pub use host::{Sender, UpdateError, package_app, package_app_into, package_app_with_entry_into};
pub use layout::{
    APP_BASE, APP_BODY_SIZE, APP_BODY_SIZE_U32, APP_CODE_OFFSET, APP_CODE_OFFSET_U32, APP_ENTRY_PC,
    APP_MARKER, APP_MARKER_LEN, APP_PAGES_U8, APP_SLOT_SIZE, APP_WRITABLE_MASK, BL_BASE,
    BL_HEADER_LEN, BL_HEADER_LEN_U32, BL_PAGES_U8, BL_SIZE, BL_SIZE_U32, BL_SLOT_A_MAGIC,
    BL_SLOT_B_MAGIC, BOOTLOADER_MARKER, BOOTLOADER_PAGES_U8, BOOTLOADER_SIZE, BOOTLOADER_SIZE_U32,
    BOOTLOADER_WRPR_MASK, BodyPage, CONFIRM_LEN, DONE_PAGE_INDEX, ENTER_OTA_FRAME, FRAME_PREFIX,
    LEGACY_APP_BASE, LEGACY_APP_BODY_SIZE, LEGACY_APP_BODY_SIZE_U32, LEGACY_APP_SLOT_SIZE,
    LEGACY_BOOTLOADER_PAGES_U8, LEGACY_BOOTLOADER_SIZE, MANIFEST_APP_BASE_OFFSET,
    MANIFEST_BODY_SIZE_OFFSET, MANIFEST_CRC_OFFSET, MANIFEST_ENTRY_PC_OFFSET, MANIFEST_FIELDS_LEN,
    MANIFEST_MAGIC, MANIFEST_PAGE_INDEX, MANIFEST_VERSION_OFFSET, MIN_APP_LEN, PageIndex,
    REQUEST_LEN, REQUEST_PAYLOAD_LEN, RESPONSE_LEN, SHIM_BASE, SHIM_MARKER, SHIM_PAGES_U8,
    SHIM_SIZE, SHIM_SIZE_U32, SLOT_B_BASE, Storage,
};
pub use manifest::{
    Manifest, ManifestParseError, manifest_version, parse_manifest, validate_manifest_header,
    verify_app,
};
pub use shim::{ShimImageError, validate_shim_image};
pub use transfer::{
    InstallStep, Installer, Message, decode_request_payload, encode_page_response_into,
};
