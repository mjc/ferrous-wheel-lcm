//! Flash layout constants and validated page indices for firmware update.

use core::ops::Range;

use hk32f030m::{FLASH_BASE, FLASH_SIZE, MainFlashPage, PAGE_SIZE, VECTORS_LEN};
use vesc_protocol::comm::COMM_CUSTOM_APP_DATA;

/// Number of flash pages reserved for bootloader (20 pages = 2,560 B; must be a multiple of 4 for `FLASH_WRPR`).
pub const BOOTLOADER_PAGES_U8: u8 = 20;

const fn widen_u8(value: u8) -> usize {
    #[cfg(target_pointer_width = "16")]
    {
        usize::from_le_bytes([value, 0])
    }
    #[cfg(target_pointer_width = "32")]
    {
        usize::from_le_bytes([value, 0, 0, 0])
    }
    #[cfg(target_pointer_width = "64")]
    {
        usize::from_le_bytes([value, 0, 0, 0, 0, 0, 0, 0])
    }
}

/// bootloader size in bytes.
pub const BOOTLOADER_SIZE: usize = widen_u8(BOOTLOADER_PAGES_U8) * PAGE_SIZE;
/// bootloader size as a flash-address-sized value.
pub const BOOTLOADER_SIZE_U32: u32 = u32::from_le_bytes([BOOTLOADER_PAGES_U8, 0, 0, 0]) * 128;
/// Application base address.
pub const APP_BASE: u32 = FLASH_BASE + BOOTLOADER_SIZE_U32;
/// Size of the single application slot, including its manifest page.
pub const APP_SLOT_SIZE: usize = FLASH_SIZE - BOOTLOADER_SIZE;
/// Maximum application body size.
pub const APP_BODY_SIZE: usize = APP_SLOT_SIZE - PAGE_SIZE;
/// Maximum application body size as a `u32`.
pub const APP_BODY_SIZE_U32: u32 = u32::from_le_bytes([MANIFEST_PAGE_INDEX, 0, 0, 0]) * 128;
/// Active-low `FLASH_WRPR` bitmask covering bootloader pages (`BOOTLOADER_PAGES_U8 / 4` sectors of 512 B).
pub const BOOTLOADER_WRPR_MASK: u32 = (1u32 << (BOOTLOADER_PAGES_U8 / 4)) - 1;
/// Active-low `FLASH_WRPR` bitmask covering writable application slot pages.
pub const APP_WRITABLE_MASK: u32 = !BOOTLOADER_WRPR_MASK;
/// Number of application pages, including the manifest page.
pub const APP_PAGES_U8: u8 = 128 - BOOTLOADER_PAGES_U8;
/// Index of the final manifest page.
pub const MANIFEST_PAGE_INDEX: u8 = APP_PAGES_U8 - 1;
/// Completion page sentinel.
pub const DONE_PAGE_INDEX: u8 = 0xff;
/// Minimum body size: vector table, 8-byte marker, plus one Thumb instruction.
pub const MIN_APP_LEN: usize = VECTORS_LEN + 8 + 2;
/// bootloader binary identity marker.
pub const BOOTLOADER_MARKER: &[u8; 8] = b"PVSTG003";
/// app and application identity marker.
pub const APP_MARKER: &[u8; 8] = b"PVAPP003";
/// Application manifest magic.
pub const MANIFEST_MAGIC: &[u8; 8] = b"PVAPP003";
/// Wire protocol prefix.
pub const FRAME_PREFIX: [u8; 5] = [COMM_CUSTOM_APP_DATA, 0xf5, b'P', b'V', 3];
/// Page request frame length.
pub const REQUEST_LEN: usize = 16;
/// Page response frame length.
pub const RESPONSE_LEN: usize = 144;
/// Completion confirmation frame length.
pub const CONFIRM_LEN: usize = 16;
/// bootloader request and confirmation payload length, excluding the short-frame header.
pub const REQUEST_PAYLOAD_LEN: usize = 11;
/// App command to reboot into bootloader recovery.
pub const ENTER_OTA_FRAME: [u8; 10] = {
    let mut f = [0, 5, COMM_CUSTOM_APP_DATA, 0xf5, b'P', b'V', 0xfd, 0, 0, 3];
    assert!(vesc_protocol::seal_short_frame(&mut f));
    f
};

pub(super) const FIELDS_LEN: usize = 20;
pub(super) const CRC_OFFSET: usize = PAGE_SIZE - 2;
pub(super) const DATA_OFFSET: usize = 13;
pub(super) const VECTORS_LEN_U32: u32 = 192;
pub(super) const CODE_OFFSET_U32: u32 = VECTORS_LEN_U32 + 8;
pub(super) const MIN_APP_LEN_U32: u32 = CODE_OFFSET_U32 + 2;

const _: () = assert!(BOOTLOADER_PAGES_U8.is_multiple_of(4));
const _: () = assert!(BOOTLOADER_SIZE == 2_560);
const _: () = assert!(APP_SLOT_SIZE == 13_824);
const _: () = assert!(APP_BODY_SIZE == 13_696);
const _: () = assert!(APP_BODY_SIZE / PAGE_SIZE == widen_u8(MANIFEST_PAGE_INDEX));
const _: () = assert!(VECTORS_LEN == 192);

/// A validated page index inside the application slot. It cannot name bootloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct PageIndex(u8);

impl PageIndex {
    /// First application page.
    pub const FIRST: Self = Self(0);
    /// Manifest page index.
    pub const MANIFEST: Self = Self(MANIFEST_PAGE_INDEX);

    /// Validate a raw application page index.
    #[must_use]
    pub const fn try_new(index: u8) -> Option<Self> {
        if index < APP_PAGES_U8 {
            Some(Self(index))
        } else {
            None
        }
    }

    /// Return the application-relative page index.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0
    }

    /// Byte range of this page in the application slot.
    #[must_use]
    pub const fn byte_range(self) -> Range<usize> {
        let start = widen_u8(self.0) * PAGE_SIZE;
        start..start + PAGE_SIZE
    }

    /// Byte offset of this page in the application slot.
    #[must_use]
    pub const fn offset(self) -> usize {
        widen_u8(self.0) * PAGE_SIZE
    }

    /// Map to physical flash, past every bootloader page.
    #[must_use]
    pub const fn flash_page(self) -> MainFlashPage {
        // `self.0 < APP_PAGES_U8` (108) and `BOOTLOADER_PAGES_U8` is 20, so the sum
        // is always in `20..128`; masking with `0x7f` lets the compiler prove
        // `from_index` cannot fail without pulling in panic machinery.
        match MainFlashPage::from_index(BOOTLOADER_PAGES_U8.wrapping_add(self.0) & 0x7f) {
            Some(p) => p,
            None => unreachable!(),
        }
    }
}

/// A validated application body page, excluding the manifest page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct BodyPage(u8);

impl BodyPage {
    /// First body page.
    pub const FIRST: Self = Self(0);

    /// Validate a raw body page index.
    #[must_use]
    pub const fn try_new(index: u8) -> Option<Self> {
        if index < MANIFEST_PAGE_INDEX {
            Some(Self(index))
        } else {
            None
        }
    }

    /// Return the raw body page index.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0
    }

    /// Return the application page index.
    #[must_use]
    pub const fn as_page_index(self) -> PageIndex {
        PageIndex(self.0)
    }

    /// Advance to the next body page, if one exists.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        Self::try_new(self.0 + 1)
    }
}

/// Flash access restricted to the single application slot.
pub trait Storage {
    /// Read the current application slot.
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE];
    /// Replace one validated application page and verify readback.
    fn replace_page(&mut self, page: PageIndex, data: &[u8; PAGE_SIZE]) -> bool;
}
