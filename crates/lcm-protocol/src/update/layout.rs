//! Flash layout constants and validated page indices for firmware update.

use core::ops::Range;

use hk32f030m::{FLASH_BASE, FLASH_SIZE, MainFlashPage, PAGE_SIZE, VECTORS_LEN};
use vesc_protocol::comm::COMM_CUSTOM_APP_DATA;

/// Number of flash pages reserved for the immutable Stage-0 micro-shim (`2 * 128 = 256 B`).
pub const SHIM_PAGES_U8: u8 = 2;
/// Number of flash pages reserved for the updatable Stage-1 bootloader Slot A (`14 * 128 = 1,792 B`).
pub const BL_PAGES_U8: u8 = 14;
/// Total flash pages reserved before the application slot (`SHIM_PAGES_U8 + BL_PAGES_U8 = 16 pages = 2,048 B`, 4 WRPR sectors).
pub const BOOTLOADER_PAGES_U8: u8 = SHIM_PAGES_U8 + BL_PAGES_U8;

/// Immutable Stage-0 micro-shim base address (`0x0800_0000`).
pub const SHIM_BASE: u32 = FLASH_BASE;
/// Immutable Stage-0 micro-shim slot size in bytes (`256 B`).
pub const SHIM_SIZE: usize = widen_u8(SHIM_PAGES_U8) * PAGE_SIZE;
/// Immutable Stage-0 micro-shim slot size as `u32` (`256`).
pub const SHIM_SIZE_U32: u32 = u32::from_le_bytes([SHIM_PAGES_U8, 0, 0, 0]) * 128;
/// Updatable Stage-1 bootloader Slot A base address (`0x0800_0100`).
pub const BL_BASE: u32 = FLASH_BASE + SHIM_SIZE_U32;
/// Updatable Stage-1 bootloader Slot A size in bytes (`1,792 B`).
pub const BL_SIZE: usize = widen_u8(BL_PAGES_U8) * PAGE_SIZE;
/// Updatable Stage-1 bootloader Slot A size as `u32` (`1,792`).
pub const BL_SIZE_U32: u32 = u32::from_le_bytes([BL_PAGES_U8, 0, 0, 0]) * 128;
/// Fixed fallback Slot B address for the staged bootloader updater (`0x0800_0800`).
pub const SLOT_B_BASE: u32 = APP_BASE;
/// Fixed 16-byte header length shared by Slot A (`FWBL`) and Slot B (`FWB2`).
pub const BL_HEADER_LEN: usize = 16;
/// Slot A (`lcm-bootloader`) 4-byte magic.
pub const BL_SLOT_A_MAGIC: &[u8; 4] = b"FWBL";
/// Slot B (`lcm-bl-updater`) 4-byte magic.
pub const BL_SLOT_B_MAGIC: &[u8; 4] = b"FWB2";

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
/// Minimum body size: 8-byte `PVAPP004` marker plus one Thumb instruction.
pub const MIN_APP_LEN: usize = APP_MARKER_LEN + 2;
/// Byte length of the vector-less application marker (`b"PVAPP004"`).
pub const APP_MARKER_LEN: usize = 8;
/// Offset of the application base address in manifest fields.
pub const MANIFEST_APP_BASE_OFFSET: usize = 8;
/// Offset of the release image version in manifest fields.
pub const MANIFEST_VERSION_OFFSET: usize = 12;
/// Offset of the application body size in manifest fields.
pub const MANIFEST_BODY_SIZE_OFFSET: usize = 16;
/// Offset of the application entry point in manifest fields.
pub const MANIFEST_ENTRY_PC_OFFSET: usize = 20;
/// Number of bytes in the fixed manifest fields block.
pub const MANIFEST_FIELDS_LEN: usize = 24;
/// Offset of the manifest CRC-16 at the end of its flash page.
pub const MANIFEST_CRC_OFFSET: usize = PAGE_SIZE - 2;
/// Byte offset where executable Thumb code begins inside a `PVAPP004` app body.
pub const APP_CODE_OFFSET: usize = APP_MARKER_LEN;
/// Immutable Stage-0 micro-shim identity marker placed immediately after its vector table.
pub const SHIM_MARKER: &[u8; 8] = b"PVSHM004";
/// Legacy bootloader binary identity marker (kept for compatibility checks).
pub const BOOTLOADER_MARKER: &[u8; 8] = b"PVSTG003";
/// Vector-less application identity marker.
pub const APP_MARKER: &[u8; 8] = b"PVAPP004";
/// Application manifest magic.
pub const MANIFEST_MAGIC: &[u8; 8] = b"PVAPP004";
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

pub(super) const DATA_OFFSET: usize = 13;
/// Byte offset of executable Thumb code after the eight-byte app marker.
pub const APP_CODE_OFFSET_U32: u32 = 8;
pub(super) const MIN_APP_LEN_U32: u32 = APP_CODE_OFFSET_U32 + 2;

const _: () = assert!(SHIM_PAGES_U8 == 2);
const _: () = assert!(BOOTLOADER_PAGES_U8.is_multiple_of(4));
const _: () = assert!(SHIM_SIZE == 256 && BL_SIZE == 1_792);
const _: () = assert!(BOOTLOADER_SIZE == 2_048);
const _: () = assert!(APP_SLOT_SIZE == 14_336);
const _: () = assert!(APP_BODY_SIZE == 14_208);
const _: () = assert!(APP_BODY_SIZE / PAGE_SIZE == widen_u8(MANIFEST_PAGE_INDEX));
const _: () = assert!(VECTORS_LEN == 192);
const _: () = assert!(APP_CODE_OFFSET == 8);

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
    #[cfg(test)]
    #[must_use]
    pub const fn offset(self) -> usize {
        widen_u8(self.0) * PAGE_SIZE
    }

    /// Map to physical flash, past every bootloader page.
    #[must_use]
    pub const fn flash_page(self) -> MainFlashPage {
        // `self.0 < APP_PAGES_U8` (112) and `BOOTLOADER_PAGES_U8` is 16, so the sum
        // is always in `16..128`; masking with `0x7f` lets the compiler prove
        // `from_index` cannot fail without pulling in panic machinery.
        match MainFlashPage::from_index(BOOTLOADER_PAGES_U8.wrapping_add(self.0) & 0x7f) {
            Some(p) => p,
            #[expect(
                clippy::unreachable,
                reason = "index masked with 0x7f is always in 0..128"
            )]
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

    /// Iterate over each application body page in transfer order.
    #[inline]
    pub fn all() -> impl ExactSizeIterator<Item = Self> {
        (0..MANIFEST_PAGE_INDEX).map(Self)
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
    /// Invalidate a page and verify readback. Simple memory-backed models can
    /// implement this as replacement. Flash backends can erase directly.
    fn erase_page(&mut self, page: PageIndex) -> bool {
        self.replace_page(page, &[0xff; PAGE_SIZE])
    }
    /// Replace one validated application page and verify readback.
    fn replace_page(&mut self, page: PageIndex, data: &[u8; PAGE_SIZE]) -> bool;
}
