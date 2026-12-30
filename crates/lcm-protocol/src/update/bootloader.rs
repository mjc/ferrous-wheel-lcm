//! Self-contained header format and verification for Stage-1 bootloader slots.
//!
//! Both Slot A (`b"FWBL"` at `BL_BASE = 0x0800_0200`) and Slot B (`b"FWB2"` at
//! `SLOT_B_BASE = 0x0800_0A00`) share the same 16-byte header so the immutable
//! Stage-0 micro-shim (`lcm-shim`) uses a single verifier for both slots.

use hk32f030m::PAGE_SIZE;
use vesc_protocol::{LeReader, LeWriter};

use super::layout::{BL_BASE, BL_HEADER_LEN, BL_SIZE, BL_SLOT_A_MAGIC, BL_SLOT_B_MAGIC};

/// Byte offset of the little-endian FNV-1a 32-bit checksum inside the 16-byte header.
pub const BL_FNV_OFFSET: usize = 12;
/// Byte length of the FNV-1a 32-bit checksum field (immediately at the end of the header).
pub const BL_FNV_LEN: usize = 4;
/// 32-bit FNV-1a offset basis.
pub const FNV1A_OFFSET_BASIS: u32 = 0x811c_9dc5;
/// 32-bit FNV-1a prime multiplier.
pub const FNV1A_PRIME: u32 = 0x0100_0193;
/// Current monotonic bootloader format/release version.
pub const BL_VERSION_CURRENT: u8 = 1;
/// Minimum valid image length: 16-byte header plus one 16-bit Thumb instruction.
pub const BL_MIN_LEN: usize = BL_HEADER_LEN + 2;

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
    /// First writable app page index (currently `20` for `0x0800_0A00`).
    pub app_start_page: u8,
    /// Little-endian FNV-1a 32-bit checksum over `img[0..12]` then `img[16..body_len]`.
    pub fnv32: u32,
}

impl BlHeader {
    /// Parse a 16-byte header without checking checksum or slot bounds.
    #[must_use]
    pub fn parse(bytes: &[u8; BL_HEADER_LEN]) -> Option<Self> {
        let mut r = LeReader::new(bytes);
        let magic = r.read_array::<4>().ok()?;
        let entry_pc = r.read_u32().ok()?;
        let body_len = r.read_u16().ok()?;
        let bl_version = r.read_u8().ok()?;
        let app_start_page = r.read_u8().ok()?;
        let fnv32 = r.read_u32().ok()?;
        Some(Self {
            magic,
            entry_pc,
            body_len,
            bl_version,
            app_start_page,
            fnv32,
        })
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

    /// Validate magic, length bounds, and Thumb `entry_pc` against `[base, base + max_len)`.
    #[must_use]
    pub const fn validate_bounds(self, expected_magic: &[u8; 4], base: u32, max_len: u32) -> bool {
        let magic_ok = self.magic[0] == expected_magic[0]
            && self.magic[1] == expected_magic[1]
            && self.magic[2] == expected_magic[2]
            && self.magic[3] == expected_magic[3];
        let len = u32::from_le_bytes([
            self.body_len.to_le_bytes()[0],
            self.body_len.to_le_bytes()[1],
            0,
            0,
        ]);
        let min_len = u32::from_le_bytes([18, 0, 0, 0]);
        if !magic_ok || len < min_len || len > max_len {
            return false;
        }
        let target = self.entry_pc & !1;
        let code_start = base.wrapping_add(16);
        let code_end = base.wrapping_add(len).wrapping_sub(2);
        (self.entry_pc & 1) == 1 && target >= code_start && target <= code_end
    }
}

/// Update a 32-bit FNV-1a hash with `bytes`.
#[inline]
#[must_use]
pub const fn fnv1a_update(mut hash: u32, bytes: &[u8]) -> u32 {
    let mut i = 0usize;
    while i < bytes.len() {
        hash ^= u32::from_le_bytes([bytes[i], 0, 0, 0]);
        hash = hash.wrapping_mul(FNV1A_PRIME);
        i += 1;
    }
    hash
}

/// Compute the 32-bit FNV-1a checksum over a headered bootloader image
/// (skipping `fnv32` bytes `12..16`).
#[must_use]
pub fn bootloader_fnv1a(image: &[u8]) -> Option<u32> {
    let prefix = image.get(..BL_FNV_OFFSET)?;
    let suffix = image.get(BL_HEADER_LEN..)?;
    Some(fnv1a_update(
        fnv1a_update(FNV1A_OFFSET_BASIS, prefix),
        suffix,
    ))
}

/// Validate a headered Slot A or Slot B image in memory and return its Thumb `entry_pc`.
#[must_use]
pub fn verify_bl_slot(
    image: &[u8],
    expected_magic: &[u8; 4],
    base: u32,
    max_len: usize,
) -> Option<u32> {
    let hdr_bytes: &[u8; BL_HEADER_LEN] = image.get(..BL_HEADER_LEN)?.try_into().ok()?;
    let hdr = BlHeader::parse(hdr_bytes)?;
    let max_u32 = u32::try_from(max_len).ok()?;
    if !hdr.validate_bounds(expected_magic, base, max_u32) {
        return None;
    }
    let slice = image.get(..usize::from(hdr.body_len))?;
    let hash = bootloader_fnv1a(slice)?;
    (hash == hdr.fnv32).then_some(hdr.entry_pc)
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
    let hdr_bytes: &[u8; BL_HEADER_LEN] = image.get(..BL_HEADER_LEN)?.try_into().ok()?;
    let mut hdr = BlHeader::parse(hdr_bytes)?;
    hdr.body_len = len_u16;
    hdr.fnv32 = 0;
    let max_u32 = u32::try_from(max_len).ok()?;
    if !hdr.validate_bounds(expected_magic, base, max_u32) {
        return None;
    }
    image[..BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    let hash = bootloader_fnv1a(image)?;
    hdr.fnv32 = hash;
    image[..BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    Some(hdr)
}

/// Read the active Slot A `bl_version` from flash (returns `None` if Slot A magic doesn't match).
#[must_use]
pub fn read_slot_a_version(slot_a: &[u8; BL_SIZE]) -> Option<u8> {
    let hdr_bytes: &[u8; BL_HEADER_LEN] = slot_a.get(..BL_HEADER_LEN)?.try_into().ok()?;
    let hdr = BlHeader::parse(hdr_bytes)?;
    let _ = verify_bl_slot(slot_a, BL_SLOT_A_MAGIC, BL_BASE, BL_SIZE)?;
    Some(hdr.bl_version)
}

/// Helper to check whether a `PVAPP004` body slice is a Slot B (`FWB2`) updater image.
#[must_use]
pub fn is_slot_b_header(body: &[u8]) -> bool {
    body.get(..4) == Some(BL_SLOT_B_MAGIC.as_slice())
}

const _: () = assert!(BL_HEADER_LEN == 16);
const _: () = assert!(BL_SIZE.is_multiple_of(PAGE_SIZE));
