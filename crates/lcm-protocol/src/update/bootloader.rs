//! Self-contained header format and verification for Stage-1 bootloader slots.
//!
//! Both Slot A (`b"FWBL"` at `BL_BASE = 0x0800_0100`) and Slot B (`b"FWB2"` at
//! `SLOT_B_BASE = 0x0800_0800`) share the same 16-byte header so the immutable
//! Stage-0 micro-shim (`lcm-shim`) uses a single verifier for both slots.

use hk32f030m::{MainFlashPage, MainFlashPageRange, PAGE_SIZE, hal::flash::AlignedSlot};
use vesc_protocol::LeWriter;

use super::layout::{
    APP_BODY_SIZE, BL_BASE, BL_HEADER_LEN, BL_SIZE, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC,
    BOOTLOADER_PAGES_U8, BodyPage, MANIFEST_PAGE_INDEX, SHIM_PAGES_U8, SLOT_B_BASE,
};

/// Byte offset of the little-endian FNV-1a 32-bit checksum inside the 16-byte header.
pub const BL_FNV_OFFSET: usize = 12;
/// Byte length of the FNV-1a 32-bit checksum field (immediately at the end of the header).
pub const BL_FNV_LEN: usize = 4;
/// Byte offset of the Thumb entry address in the bootloader header.
pub const BL_ENTRY_PC_OFFSET: usize = 4;
/// Byte offset of the little-endian bootloader image length in the header.
pub const BL_BODY_LEN_OFFSET: usize = 8;
/// Byte offset of the bootloader version field in the header.
pub const BL_VERSION_OFFSET: usize = 10;
/// Byte offset of the first writable application page index in the header.
pub const BL_APP_START_PAGE_OFFSET: usize = 11;
/// 32-bit FNV-1a offset basis.
pub const FNV1A_OFFSET_BASIS: u32 = 0x811c_9dc5;
/// 32-bit FNV-1a prime multiplier.
pub const FNV1A_PRIME: u32 = 0x0100_0193;
/// Current monotonic bootloader format/release version.
pub const BL_VERSION_CURRENT: u8 = 1;
/// Minimum valid image length: 16-byte header plus one 16-bit Thumb instruction.
pub const BL_MIN_LEN: usize = BL_HEADER_LEN + 2;
const BL_HEADER_LEN_U32: u32 = u32::from_le_bytes([16, 0, 0, 0]);
const _: () = assert!(BL_HEADER_LEN == 16);
const BL_MIN_LEN_U32: u32 = BL_HEADER_LEN_U32 + 2;

/// The layout of a headered boot image selected by its flash base.
pub enum BootSlot<const BASE: u32> {}

/// The resident bootloader in Slot A.
pub type ResidentBootloader = BootSlot<BL_BASE>;
/// The temporary updater staged in the application area.
pub type StagedUpdater = BootSlot<SLOT_B_BASE>;

struct Layout {
    magic: &'static [u8; 4],
    capacity: usize,
    commit_page: MainFlashPage,
    body_pages: MainFlashPageRange,
}

impl<const BASE: u32> BootSlot<BASE> {
    const LAYOUT: Layout = {
        let (magic, capacity, commit_page, first, end) = match BASE {
            BL_BASE => (
                BL_SLOT_A_MAGIC,
                BL_SIZE,
                SHIM_PAGES_U8,
                SHIM_PAGES_U8 + 1,
                BOOTLOADER_PAGES_U8,
            ),
            SLOT_B_BASE => (
                BL_SLOT_B_MAGIC,
                APP_BODY_SIZE,
                BOOTLOADER_PAGES_U8 + MANIFEST_PAGE_INDEX,
                BOOTLOADER_PAGES_U8,
                BOOTLOADER_PAGES_U8 + MANIFEST_PAGE_INDEX,
            ),
            _ => panic!("unsupported boot slot base"),
        };
        let (Some(commit_page), Some(body_pages)) = (
            MainFlashPage::from_index(commit_page),
            MainFlashPageRange::from_indices(first, end),
        ) else {
            panic!("invalid boot slot page layout");
        };
        assert!(capacity.is_multiple_of(PAGE_SIZE));
        assert!(body_pages.len() + if BASE == BL_BASE { 1 } else { 0 } == capacity / PAGE_SIZE);
        Layout {
            magic,
            capacity,
            commit_page,
            body_pages,
        }
    };

    /// Base address of the bootable image in main flash.
    pub const BASE: u32 = BASE;
    /// The magic at the start of the bootable image.
    pub const MAGIC: &'static [u8; 4] = Self::LAYOUT.magic;
    /// Maximum number of bytes covered by the boot image header.
    pub const CAPACITY: usize = Self::LAYOUT.capacity;
    /// Page that is invalidated before writing the body and restored last.
    pub const COMMIT_PAGE: MainFlashPage = Self::LAYOUT.commit_page;

    /// Iterate over the writable body pages in address order.
    pub fn body_pages() -> impl ExactSizeIterator<Item = SlotBodyPage<BASE>> {
        Self::LAYOUT.body_pages.into_iter().map(SlotBodyPage)
    }

    /// Validate a boot image and return its Thumb entry address.
    #[must_use]
    pub fn verify(image: &[u8]) -> Option<u32> {
        verify_bl_slot(image, Self::MAGIC, BASE, Self::CAPACITY)
    }

    /// Seal a newly linked boot image for this slot.
    #[must_use]
    pub fn seal(image: &mut [u8]) -> Option<BlHeader> {
        seal_bl_image(image, Self::MAGIC, BASE, Self::CAPACITY)
    }
}

/// A body page in the given slot, excluding its commit page.
#[derive(Clone, Copy)]
pub struct SlotBodyPage<const BASE: u32>(MainFlashPage);

impl<const BASE: u32> SlotBodyPage<BASE> {
    /// The validated physical flash page.
    #[must_use]
    pub const fn flash_page(self) -> MainFlashPage {
        self.0
    }
}

impl From<BodyPage> for SlotBodyPage<SLOT_B_BASE> {
    fn from(page: BodyPage) -> Self {
        Self(page.as_page_index().flash_page())
    }
}

/// Decoded 16-byte Stage-1 bootloader header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlHeader {
    /// Slot magic (`b"FWBL"` for Slot A or `b"FWB2"` for Slot B).
    pub magic: [u8; 4],
    /// Thumb entry address (bit 0 set) inside `[base + 16, base + body_len - 2]`.
    pub entry_pc: u32,
    /// Total image length in bytes starting at the header (including the 16-byte header).
    pub body_len: u16,
    /// Monotonic bootloader version reported to the host.
    pub bl_version: u8,
    /// First writable app page index (currently `16` for `0x0800_0800`).
    pub app_start_page: u8,
    /// Little-endian FNV-1a 32-bit checksum over `img[0..12]` then `img[16..body_len]`.
    pub fnv32: u32,
}

impl BlHeader {
    /// Parse a 16-byte header without checking checksum or slot bounds.
    #[inline]
    #[must_use]
    pub const fn parse(bytes: &[u8; BL_HEADER_LEN]) -> Self {
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        let entry_pc = u32::from_le_bytes([bytes[BL_ENTRY_PC_OFFSET], 0, 0, 0])
            | (u32::from_le_bytes([bytes[BL_ENTRY_PC_OFFSET + 1], 0, 0, 0]) << 8)
            | (u32::from_le_bytes([bytes[BL_ENTRY_PC_OFFSET + 2], 0, 0, 0]) << 16)
            | (u32::from_le_bytes([bytes[BL_ENTRY_PC_OFFSET + 3], 0, 0, 0]) << 24);
        let body_len = u16::from_le_bytes([bytes[BL_BODY_LEN_OFFSET], 0])
            | (u16::from_le_bytes([bytes[BL_BODY_LEN_OFFSET + 1], 0]) << 8);
        let bl_version = bytes[BL_VERSION_OFFSET];
        let app_start_page = bytes[BL_APP_START_PAGE_OFFSET];
        let fnv32 = u32::from_le_bytes([bytes[BL_FNV_OFFSET], 0, 0, 0])
            | (u32::from_le_bytes([bytes[BL_FNV_OFFSET + 1], 0, 0, 0]) << 8)
            | (u32::from_le_bytes([bytes[BL_FNV_OFFSET + 2], 0, 0, 0]) << 16)
            | (u32::from_le_bytes([bytes[BL_FNV_OFFSET + 3], 0, 0, 0]) << 24);
        Self {
            magic,
            entry_pc,
            body_len,
            bl_version,
            app_start_page,
            fnv32,
        }
    }

    /// Parse a 16-byte header from four 4-byte-aligned little-endian words.
    #[inline]
    #[must_use]
    pub const fn from_le_words(words: &[u32; BL_HEADER_LEN / 4]) -> Self {
        let w2 = words[2].to_le_bytes();
        Self {
            magic: words[0].to_le_bytes(),
            entry_pc: u32::from_le(words[1]),
            body_len: u16::from_le_bytes([w2[0], w2[1]]),
            bl_version: w2[2],
            app_start_page: w2[3],
            fnv32: u32::from_le(words[3]),
        }
    }

    /// Encode this header into a 16-byte array.
    #[must_use]
    pub fn encode(self) -> [u8; BL_HEADER_LEN] {
        let mut out = [0u8; BL_HEADER_LEN];
        let mut w = LeWriter::new(&mut out);
        let _ = w.write_bytes(&self.magic);
        let _ = w.write_u32(self.entry_pc);
        let _ = w.write_u16(self.body_len);
        let _ = w.write_u8(self.bl_version);
        let _ = w.write_u8(self.app_start_page);
        let _ = w.write_u32(self.fnv32);
        out
    }

    #[inline]
    const fn validate_magic_and_len(self, expected_magic: &[u8; 4], max_len: u32) -> Option<u32> {
        let magic_ok = u32::from_le_bytes(self.magic) == u32::from_le_bytes(*expected_magic);
        let [len_lo, len_hi] = self.body_len.to_le_bytes();
        let len = u32::from_le_bytes([len_lo, len_hi, 0, 0]);
        if magic_ok && len >= BL_MIN_LEN_U32 && len <= max_len {
            Some(len)
        } else {
            None
        }
    }

    #[inline]
    const fn validate_entry(self, base: u32, len: u32) -> bool {
        // `entry_pc` must be odd (Thumb) so `entry_pc & !1 == entry_pc - 1`, letting us
        // check `base + BL_HEADER_LEN <= entry_pc - 1 <= base + len - 2` in one subtract.
        let offset = self
            .entry_pc
            .wrapping_sub(base.wrapping_add(BL_HEADER_LEN_U32 + 1));
        (self.entry_pc & 1) == 1 && offset <= len - BL_MIN_LEN_U32
    }

    /// Validate magic, length bounds, and Thumb `entry_pc` against `[base, base + max_len)`.
    #[inline]
    #[must_use]
    pub const fn validate_bounds(self, expected_magic: &[u8; 4], base: u32, max_len: u32) -> bool {
        match self.validate_magic_and_len(expected_magic, max_len) {
            Some(len) => self.validate_entry(base, len),
            None => false,
        }
    }
}

#[inline(always)]
const fn fnv1a_step(hash: u32, byte: u8) -> u32 {
    (hash ^ u32::from_le_bytes([byte, 0, 0, 0])).wrapping_mul(FNV1A_PRIME)
}

/// Hash a headered bootloader image in one traversal, skipping the `fnv32` field (`12..16`).
#[inline(always)]
fn bl_image_fnv1a(image: &[u8]) -> u32 {
    let mut offset = 0;
    core::iter::from_fn(|| {
        if offset == BL_FNV_OFFSET {
            offset = BL_HEADER_LEN;
        }
        let byte = *image.get(offset)?;
        offset += 1;
        Some(byte)
    })
    .fold(FNV1A_OFFSET_BASIS, fnv1a_step)
}

/// Update a 32-bit FNV-1a hash with `bytes`.
#[inline]
#[must_use]
pub const fn fnv1a_update(mut hash: u32, bytes: &[u8]) -> u32 {
    let mut i = 0usize;
    while i < bytes.len() {
        hash = fnv1a_step(hash, bytes[i]);
        i += 1;
    }
    hash
}

/// Compute the 32-bit FNV-1a checksum over a headered bootloader image
/// (skipping `fnv32` bytes `12..16`).
#[must_use]
pub fn bootloader_fnv1a(image: &[u8]) -> Option<u32> {
    (image.len() >= BL_HEADER_LEN).then(|| bl_image_fnv1a(image))
}

#[inline(always)]
fn verify_bl_slot_impl<H: Copy>(
    header: H,
    parse: impl Fn(H) -> BlHeader,
    image: &[u8],
    expected_magic: &[u8; 4],
    base: u32,
    max_len: usize,
) -> Option<u32> {
    let max_u32 = u32::try_from(max_len).unwrap_or(u32::MAX);
    let len = parse(header).validate_magic_and_len(expected_magic, max_u32)?;
    let (slice, _) = image.split_at_checked(usize::try_from(len).ok()?)?;
    let hash = bl_image_fnv1a(slice);
    // Re-read the header after hashing so `fnv32` and `entry_pc` do not stay live
    // across the Thumb-1 FNV loop and spill to SRAM in the stackless Stage-0 shim.
    let hdr = parse(header);
    (hash == hdr.fnv32 && hdr.validate_entry(base, len)).then_some(hdr.entry_pc)
}

/// Validate a headered Slot A or Slot B image in memory and return its Thumb `entry_pc`.
#[inline]
#[must_use]
pub fn verify_bl_slot(
    image: &[u8],
    expected_magic: &[u8; 4],
    base: u32,
    max_len: usize,
) -> Option<u32> {
    let header = image.first_chunk::<BL_HEADER_LEN>()?;
    verify_bl_slot_impl(
        header,
        BlHeader::parse,
        image,
        expected_magic,
        base,
        max_len,
    )
}

/// Validate a 4-byte-aligned headered Slot A or Slot B image in main flash and
/// return its Thumb `entry_pc` using word-aligned header loads.
#[inline]
#[must_use]
pub fn verify_bl_slot_aligned(
    slot: AlignedSlot<'_>,
    expected_magic: &[u8; 4],
    base: u32,
) -> Option<u32> {
    verify_bl_slot_impl(
        slot.header(),
        BlHeader::from_le_words,
        slot.image(),
        expected_magic,
        base,
        slot.image().len(),
    )
}

/// Stamp the computed `body_len` and `fnv32` into a linked Slot A or Slot B binary.
///
/// The linker emits a placeholder 16-byte header containing `magic`, `entry_pc`,
/// `bl_version`, and `app_start_page`. This helper fills `body_len` and `fnv32`
/// so the final binary passes [`verify_bl_slot`].
pub fn seal_bl_image(
    image: &mut [u8],
    expected_magic: &[u8; 4],
    base: u32,
    max_len: usize,
) -> Option<BlHeader> {
    if !(BL_MIN_LEN..=max_len).contains(&image.len()) {
        return None;
    }
    let len_u16 = u16::try_from(image.len()).ok()?;
    let header = image.first_chunk::<BL_HEADER_LEN>()?;
    let mut hdr = BlHeader::parse(header);
    hdr.body_len = len_u16;
    hdr.fnv32 = 0;
    let max_u32 = u32::try_from(max_len).unwrap_or(u32::MAX);
    if !hdr.validate_bounds(expected_magic, base, max_u32) {
        return None;
    }
    image[..BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    hdr.fnv32 = bl_image_fnv1a(image);
    image[..BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    Some(hdr)
}

/// Helper to check whether a `PVAPP004` body slice is a Slot B (`FWB2`) updater image.
#[must_use]
pub fn is_slot_b_header(body: &[u8]) -> bool {
    body.get(..4) == Some(StagedUpdater::MAGIC.as_slice())
}

const _: () = assert!(BL_HEADER_LEN == 16);
const _: () = assert!(BL_FNV_OFFSET + BL_FNV_LEN == BL_HEADER_LEN);
const _: () = assert!(BL_SIZE.is_multiple_of(PAGE_SIZE));
