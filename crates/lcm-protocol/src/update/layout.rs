//! Flash layout constants and validated page indices for firmware update.

use core::ops::Range;

use hk32f030m::memory::{MAIN_FLASH_PAGES_U8, PAGE_SIZE_U32};
use hk32f030m::{FLASH_BASE, FLASH_SIZE, MainFlashPage, PAGE_SIZE, VECTORS_LEN};
use vesc_protocol::{SHORT_FRAME_OVERHEAD, comm::COMM_CUSTOM_APP_DATA};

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
pub const SHIM_SIZE_U32: u32 = widen_u8_to_u32(SHIM_PAGES_U8) * PAGE_SIZE_U32;
/// Updatable Stage-1 bootloader Slot A base address (`0x0800_0100`).
pub const BL_BASE: u32 = FLASH_BASE + SHIM_SIZE_U32;
/// Updatable Stage-1 bootloader Slot A size in bytes (`1,792 B`).
pub const BL_SIZE: usize = widen_u8(BL_PAGES_U8) * PAGE_SIZE;
/// Updatable Stage-1 bootloader Slot A size as `u32` (`1,792`).
pub const BL_SIZE_U32: u32 = widen_u8_to_u32(BL_PAGES_U8) * PAGE_SIZE_U32;
/// Fixed fallback Slot B address for the staged bootloader updater (`0x0800_0800`).
pub const SLOT_B_BASE: u32 = APP_BASE;
/// Fixed 16-byte header length shared by Slot A (`FWBL`) and Slot B (`FWB2`).
pub const BL_HEADER_LEN: usize = 16;
/// Slot A and Slot B header length as `u32` (`16`).
pub const BL_HEADER_LEN_U32: u32 = 16;
/// Slot A (`lcm-bootloader`) 4-byte magic.
pub const BL_SLOT_A_MAGIC: &[u8; 4] = b"FWBL";
/// Slot B (`lcm-bl-updater`) 4-byte magic.
pub const BL_SLOT_B_MAGIC: &[u8; 4] = b"FWB2";

const fn widen_u8_to_u32(value: u8) -> u32 {
    u32::from_le_bytes([value, 0, 0, 0])
}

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
pub const BOOTLOADER_SIZE_U32: u32 = widen_u8_to_u32(BOOTLOADER_PAGES_U8) * PAGE_SIZE_U32;
/// Application base address.
pub const APP_BASE: u32 = FLASH_BASE + BOOTLOADER_SIZE_U32;
/// Size of the single application slot, including its manifest page.
pub const APP_SLOT_SIZE: usize = FLASH_SIZE - BOOTLOADER_SIZE;
/// Maximum application body size.
pub const APP_BODY_SIZE: usize = APP_SLOT_SIZE - PAGE_SIZE;
/// Maximum application body size as a `u32`.
pub const APP_BODY_SIZE_U32: u32 = widen_u8_to_u32(MANIFEST_PAGE_INDEX) * PAGE_SIZE_U32;
/// Active-low `FLASH_WRPR` bitmask covering bootloader pages (`BOOTLOADER_PAGES_U8 / 4` sectors of 512 B).
pub const BOOTLOADER_WRPR_MASK: u32 = (1u32 << (BOOTLOADER_PAGES_U8 / 4)) - 1;
/// Active-low `FLASH_WRPR` bitmask covering writable application slot pages.
pub const APP_WRITABLE_MASK: u32 = !BOOTLOADER_WRPR_MASK;
/// Number of application pages, including the manifest page.
pub const APP_PAGES_U8: u8 = MAIN_FLASH_PAGES_U8 - BOOTLOADER_PAGES_U8;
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
pub const REQUEST_LEN: usize = REQUEST_PAYLOAD_LEN + SHORT_FRAME_OVERHEAD;
/// Page response frame length: a request frame plus one flash page of data.
pub const RESPONSE_LEN: usize = REQUEST_LEN + PAGE_SIZE;
/// Completion confirmation frame length.
pub const CONFIRM_LEN: usize = REQUEST_PAYLOAD_LEN + SHORT_FRAME_OVERHEAD;
/// bootloader request and confirmation payload length, excluding the short-frame header.
pub const REQUEST_PAYLOAD_LEN: usize = 11;
const ENTER_OTA_PAYLOAD_LEN: usize = 5;
/// App command to reboot into bootloader recovery.
pub const ENTER_OTA_FRAME: [u8; ENTER_OTA_PAYLOAD_LEN + SHORT_FRAME_OVERHEAD] = {
    // `seal_short_frame` overwrites the zeroed start, length, CRC and end bytes.
    let mut f = [0, 0, COMM_CUSTOM_APP_DATA, 0xf5, b'P', b'V', 0xfd, 0, 0, 0];
    assert!(vesc_protocol::seal_short_frame(&mut f));
    f
};

pub(super) const DATA_OFFSET: usize = 13;
/// Byte offset of executable Thumb code after the eight-byte app marker.
pub const APP_CODE_OFFSET_U32: u32 = 8;
/// Default Thumb entry address of a `PVAPP004` app: the first code byte with bit 0 set.
pub const APP_ENTRY_PC: u32 = APP_BASE + APP_CODE_OFFSET_U32 + 1;
pub(super) const MIN_APP_LEN_U32: u32 = APP_CODE_OFFSET_U32 + 2;

/// Flash pages reserved by the legacy `PVSTG003` bootloader (`20 * 128 = 2,560 B`).
pub const LEGACY_BOOTLOADER_PAGES_U8: u8 = 20;
/// Legacy `PVSTG003` bootloader size in bytes (`2,560 B`).
pub const LEGACY_BOOTLOADER_SIZE: usize = widen_u8(LEGACY_BOOTLOADER_PAGES_U8) * PAGE_SIZE;
/// Legacy `PVAPP003` application base address (`0x0800_0A00`).
pub const LEGACY_APP_BASE: u32 =
    FLASH_BASE + widen_u8_to_u32(LEGACY_BOOTLOADER_PAGES_U8) * PAGE_SIZE_U32;
/// Legacy application slot size, including its manifest page (`13,824 B`).
pub const LEGACY_APP_SLOT_SIZE: usize = FLASH_SIZE - LEGACY_BOOTLOADER_SIZE;
/// Maximum legacy application body size, excluding its manifest page (`13,696 B`).
pub const LEGACY_APP_BODY_SIZE: usize = LEGACY_APP_SLOT_SIZE - PAGE_SIZE;
/// Maximum legacy application body size as `u32` (`13,696`).
pub const LEGACY_APP_BODY_SIZE_U32: u32 =
    widen_u8_to_u32(MAIN_FLASH_PAGES_U8 - LEGACY_BOOTLOADER_PAGES_U8 - 1) * PAGE_SIZE_U32;

/// Whether a `u32` constant below 256 equals its `usize` counterpart.
const fn small_u32_eq_usize(value: u32, expected: usize) -> bool {
    let [low, b1, b2, b3] = value.to_le_bytes();
    b1 == 0 && b2 == 0 && b3 == 0 && widen_u8(low) == expected
}

const _: () = assert!(SHIM_PAGES_U8 == 2);
const _: () = assert!(BOOTLOADER_PAGES_U8.is_multiple_of(4));
const _: () = assert!(SHIM_SIZE == 256 && BL_SIZE == 1_792);
const _: () = assert!(BOOTLOADER_SIZE == 2_048);
const _: () = assert!(APP_SLOT_SIZE == 14_336);
const _: () = assert!(APP_BODY_SIZE == 14_208);
const _: () = assert!(APP_BODY_SIZE / PAGE_SIZE == widen_u8(MANIFEST_PAGE_INDEX));
const _: () = assert!(VECTORS_LEN == 192);
const _: () = assert!(APP_CODE_OFFSET == 8);
const _: () = assert!(small_u32_eq_usize(APP_CODE_OFFSET_U32, APP_MARKER_LEN));
const _: () = assert!(small_u32_eq_usize(BL_HEADER_LEN_U32, BL_HEADER_LEN));
const _: () = assert!(REQUEST_LEN == 16 && CONFIRM_LEN == 16 && RESPONSE_LEN == 144);
const _: () = assert!(MAIN_FLASH_PAGES_U8.is_power_of_two());
const _: () = assert!(LEGACY_BOOTLOADER_SIZE == 2_560 && LEGACY_APP_BASE == 0x0800_0a00);
const _: () = assert!(LEGACY_APP_SLOT_SIZE == 13_824);
const _: () = assert!(LEGACY_APP_BODY_SIZE == 13_696 && LEGACY_APP_BODY_SIZE_U32 == 13_696);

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
        // is always in `16..128`; masking with `MAIN_FLASH_PAGES_U8 - 1` lets the compiler
        // prove `from_index` cannot fail without pulling in panic machinery.
        match MainFlashPage::from_index(
            BOOTLOADER_PAGES_U8.wrapping_add(self.0) & (MAIN_FLASH_PAGES_U8 - 1),
        ) {
            Some(p) => p,
            #[expect(
                clippy::unreachable,
                reason = "index masked with MAIN_FLASH_PAGES_U8 - 1 is always in 0..128"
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
