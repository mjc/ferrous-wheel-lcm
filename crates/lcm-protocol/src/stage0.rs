//! Revision 3 single-slot recovery protocol for the compact Stage 0 loader.
//!
//! Stage 0 occupies the first `STAGE0_PAGES_U8` flash pages (20 pages = 2,560 B).
//! The remaining flash is one application slot whose manifest page is written
//! only after the body verifies.

use crate::crc_from;
use core::ops::Range;
use hk32f030m::{FLASH_BASE, FLASH_SIZE, INITIAL_MSP, MainFlashPage, PAGE_SIZE, VECTORS_LEN};

pub use crate::recovery::ImageVersion;

/// Number of flash pages reserved for Stage 0 (20 pages = 2,560 B; must be a multiple of 4 for `FLASH_WRPR`).
pub const STAGE0_PAGES_U8: u8 = 20;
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
/// Stage 0 size in bytes.
pub const STAGE0_SIZE: usize = widen_u8(STAGE0_PAGES_U8) * PAGE_SIZE;
/// Stage 0 size as a flash-address-sized value.
pub const STAGE0_SIZE_U32: u32 = u32::from_le_bytes([STAGE0_PAGES_U8, 0, 0, 0]) * 128;
/// Application base address.
pub const APP_BASE: u32 = FLASH_BASE + STAGE0_SIZE_U32;
/// Size of the single application slot, including its manifest page.
pub const APP_SLOT_SIZE: usize = FLASH_SIZE - STAGE0_SIZE;
/// Maximum application body size.
pub const APP_BODY_SIZE: usize = APP_SLOT_SIZE - PAGE_SIZE;
/// Maximum application body size as a `u32`.
pub const APP_BODY_SIZE_U32: u32 = u32::from_le_bytes([MANIFEST_PAGE_INDEX, 0, 0, 0]) * 128;
/// Active-low `FLASH_WRPR` bitmask covering Stage 0 pages (`STAGE0_PAGES_U8 / 4` sectors of 512 B).
pub const STAGE0_WRPR_MASK: u32 = (1u32 << (STAGE0_PAGES_U8 / 4)) - 1;
/// Active-low `FLASH_WRPR` bitmask covering writable application slot pages.
pub const APP_WRITABLE_MASK: u32 = !STAGE0_WRPR_MASK;
/// Number of application pages, including the manifest page.
pub const APP_PAGES_U8: u8 = 128 - STAGE0_PAGES_U8;
/// Index of the final manifest page.
pub const MANIFEST_PAGE_INDEX: u8 = APP_PAGES_U8 - 1;
/// Completion page sentinel.
pub const DONE_PAGE_INDEX: u8 = 0xff;
/// Minimum body size: vector table, 8-byte marker, plus one Thumb instruction.
pub const MIN_APP_LEN: usize = VECTORS_LEN + 8 + 2;
/// Stage 0 binary identity marker.
pub const STAGE0_MARKER: &[u8; 8] = b"PVSTG003";
/// Stage 1 and application identity marker.
pub const STAGE1_APP_MARKER: &[u8; 8] = b"PVAPP003";
/// Application manifest magic.
pub const MANIFEST_MAGIC: &[u8; 8] = b"PVAPP003";
/// Wire protocol prefix.
pub const FRAME_PREFIX: [u8; 5] = [36, 0xf5, b'P', b'V', 3];
/// Page request frame length.
pub const REQUEST_LEN: usize = 16;
/// Page response frame length.
pub const RESPONSE_LEN: usize = 144;
/// Completion confirmation frame length.
pub const CONFIRM_LEN: usize = 16;
/// Stage 0 request and confirmation payload length, excluding the short-frame header.
pub const REQUEST_PAYLOAD_LEN: usize = 11;
/// App command to reboot into Stage 0 recovery.
pub const ENTER_OTA_FRAME: [u8; 10] = {
    let mut f = [0, 5, 36, 0xf5, b'P', b'V', 0xfd, 0, 0, 3];
    assert!(vesc_protocol::seal_short_frame(&mut f));
    f
};

const FIELDS_LEN: usize = 20;
const CRC_OFFSET: usize = PAGE_SIZE - 2;
const RESET_VECTOR_OFFSET: usize = 4;
const DATA_OFFSET: usize = 13;
const VECTORS_LEN_U32: u32 = 192;
const CODE_OFFSET_U32: u32 = VECTORS_LEN_U32 + 8;
const MIN_APP_LEN_U32: u32 = CODE_OFFSET_U32 + 2;
const RESPONSE_HEADER: [u8; 8] = [
    2,
    139,
    FRAME_PREFIX[0],
    FRAME_PREFIX[1],
    FRAME_PREFIX[2],
    FRAME_PREFIX[3],
    FRAME_PREFIX[4],
    0,
];
const _: () = assert!(STAGE0_PAGES_U8.is_multiple_of(4));
const _: () = assert!(STAGE0_SIZE == 2_560);
const _: () = assert!(APP_SLOT_SIZE == 13_824);
const _: () = assert!(APP_BODY_SIZE == 13_696);
const _: () = assert!(APP_BODY_SIZE / PAGE_SIZE == widen_u8(MANIFEST_PAGE_INDEX));
const _: () = assert!(VECTORS_LEN == 192);

/// A validated page index inside the application slot. It cannot name Stage 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Stage0PageIndex(u8);

impl Stage0PageIndex {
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

    /// Map to physical flash, past every Stage 0 page.
    #[must_use]
    pub const fn flash_page(self) -> MainFlashPage {
        // `self.0 < APP_PAGES_U8` (112) and `STAGE0_PAGES_U8` is 16, so the sum
        // is always in `16..128`; masking with `0x7f` lets the compiler prove
        // `from_index` cannot fail without pulling in panic machinery.
        match MainFlashPage::from_index(STAGE0_PAGES_U8.wrapping_add(self.0) & 0x7f) {
            Some(p) => p,
            None => unreachable!(),
        }
    }
}

/// A validated application body page, excluding the manifest page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub struct Stage0BodyPage(u8);

impl Stage0BodyPage {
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
    pub const fn as_page_index(self) -> Stage0PageIndex {
        Stage0PageIndex(self.0)
    }

    /// Advance to the next body page, if one exists.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        Self::try_new(self.0 + 1)
    }
}

/// Flash access restricted to the single Stage 0 application slot.
pub trait Stage0Storage {
    /// Read the current application slot.
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE];
    /// Replace one validated application page and verify readback.
    fn replace_page(&mut self, page: Stage0PageIndex, data: &[u8; PAGE_SIZE]) -> bool;
}

#[derive(Clone, Copy)]
struct ParsedManifest {
    version: ImageVersion,
    size: u16,
    crc: u16,
}

#[inline(never)]
fn eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x == y)
}

#[inline(never)]
fn copy_bytes(dst: &mut [u8], src: &[u8]) {
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = s;
    }
}

#[inline(never)]
fn parse_manifest(page: &[u8; PAGE_SIZE]) -> Option<ParsedManifest> {
    let (fields, _) = page.split_first_chunk::<FIELDS_LEN>()?;
    let (magic, _) = fields.split_first_chunk::<8>()?;
    if !eq_bytes(magic, MANIFEST_MAGIC)
        || read_u32_le_from_array::<FIELDS_LEN, 8>(fields) != APP_BASE
    {
        return None;
    }
    let version = ImageVersion::try_new(read_u32_le_from_array::<FIELDS_LEN, 12>(fields))?;
    let raw_size = read_u32_le_from_array::<FIELDS_LEN, 16>(fields);
    if !(MIN_APP_LEN_U32..=APP_BODY_SIZE_U32).contains(&raw_size) {
        return None;
    }
    let size = u16::try_from(raw_size).ok()?;
    let crc_bytes: &[u8; 2] = page
        .split_first_chunk::<CRC_OFFSET>()?
        .1
        .split_first_chunk::<2>()?
        .0;
    Some(ParsedManifest {
        version,
        size,
        crc: u16::from_be_bytes(*crc_bytes),
    })
}

/// Validate the app manifest, vectors and CRC, returning its nonzero version.
#[inline(never)]
#[must_use]
pub fn verify_app(slot: &[u8; APP_SLOT_SIZE]) -> Option<ImageVersion> {
    let (body, manifest_page) = slot.split_first_chunk::<APP_BODY_SIZE>()?;
    let (manifest, _) = manifest_page.split_first_chunk::<PAGE_SIZE>()?;
    let parsed = parse_manifest(manifest)?;
    let (fields, _) = manifest.split_first_chunk::<FIELDS_LEN>()?;
    verify_components(body, fields, parsed.crc, parsed.size).then_some(parsed.version)
}

#[inline(always)]
fn read_u32_le_from_array<const N: usize, const OFFSET: usize>(bytes: &[u8; N]) -> u32 {
    const {
        assert!(OFFSET + 4 <= N);
    }
    let Some((_, rest)) = bytes.split_first_chunk::<OFFSET>() else {
        unreachable!()
    };
    let Some((word, _)) = rest.split_first_chunk::<4>() else {
        unreachable!()
    };
    u32::from_le_bytes(*word)
}

#[inline(never)]
fn verify_components(
    body: &[u8; APP_BODY_SIZE],
    fields: &[u8; FIELDS_LEN],
    crc: u16,
    size: u16,
) -> bool {
    if read_u32_le_from_array::<APP_BODY_SIZE, 0>(body) != INITIAL_MSP {
        return false;
    }
    let Some((_, after_vectors)) = body.split_first_chunk::<VECTORS_LEN>() else {
        return false;
    };
    let Some((marker, _)) = after_vectors.split_first_chunk::<8>() else {
        return false;
    };
    if !eq_bytes(marker, STAGE1_APP_MARKER) {
        return false;
    }
    let reset = read_u32_le_from_array::<APP_BODY_SIZE, RESET_VECTOR_OFFSET>(body);
    let reset_offset = (reset & !1).wrapping_sub(APP_BASE);
    if reset & 1 == 0
        || reset_offset < CODE_OFFSET_U32
        || reset_offset > u32::from(size).wrapping_sub(2)
    {
        return false;
    }
    let computed = crc_from(crc_from(0, fields), body);
    computed == crc
}

#[inline(never)]
fn encode_control_frame(frame: &mut [u8; REQUEST_LEN], page: u8, version: u32) {
    frame[0] = 2;
    frame[1] = 11;
    copy_bytes(&mut frame[2..7], &FRAME_PREFIX);
    frame[7] = 0;
    frame[8] = page;
    copy_bytes(&mut frame[9..13], &version.to_le_bytes());
    let crc = crc_from(0, &frame[2..13]);
    copy_bytes(&mut frame[13..15], &crc.to_be_bytes());
    frame[15] = 3;
}

#[inline(never)]
fn fill_manifest_page(scratch: &mut [u8; PAGE_SIZE], parsed: ParsedManifest) {
    for byte in scratch.iter_mut() {
        *byte = 0xff;
    }
    copy_bytes(&mut scratch[..8], MANIFEST_MAGIC);
    copy_bytes(&mut scratch[8..12], &APP_BASE.to_le_bytes());
    copy_bytes(&mut scratch[12..16], &parsed.version.to_le_bytes());
    copy_bytes(&mut scratch[16..20], &u32::from(parsed.size).to_le_bytes());
    copy_bytes(&mut scratch[CRC_OFFSET..], &parsed.crc.to_be_bytes());
}

/// Result of accepting one Stage 0 transfer response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage0Step {
    /// Response did not match the outstanding request; retry the current page.
    Retry,
    /// Request the given page next.
    Request(Stage0PageIndex),
    /// The new image is committed and verified.
    Installed(ImageVersion),
    /// A malformed response or failed flash operation ended the transfer.
    Failed,
}

#[derive(Clone, Copy)]
struct PendingManifest {
    parsed: ParsedManifest,
    current: u32,
}

#[derive(Clone, Copy)]
enum Phase {
    AwaitManifest,
    Receiving {
        page: Stage0BodyPage,
        manifest: PendingManifest,
    },
    Installed(ImageVersion),
    Failed,
}

/// Single-slot installer. A previous image is invalidated before body page zero.
pub struct Stage0Transfer {
    phase: Phase,
    current: Option<ImageVersion>,
}

impl Default for Stage0Transfer {
    fn default() -> Self {
        Self::new(None)
    }
}
impl Stage0Transfer {
    /// Start an installer requesting the manifest page.
    #[must_use]
    pub const fn new(installed: Option<ImageVersion>) -> Self {
        Self {
            phase: Phase::AwaitManifest,
            current: installed,
        }
    }

    /// Current expected page request.
    #[must_use]
    pub const fn requested_page(&self) -> u8 {
        match self.phase {
            Phase::AwaitManifest => MANIFEST_PAGE_INDEX,
            Phase::Receiving { page, .. } => page.as_u8(),
            Phase::Installed(_) | Phase::Failed => DONE_PAGE_INDEX,
        }
    }

    /// Encode the next page request. The current installed version is included
    /// until the manifest is invalidated; subsequent requests use version zero.
    pub fn request_into(&self, frame: &mut [u8; REQUEST_LEN]) {
        let version = match self.phase {
            Phase::AwaitManifest => self.current.map_or(0, ImageVersion::get),
            Phase::Receiving { manifest, .. } => manifest.current,
            Phase::Installed(v) => v.get(),
            Phase::Failed => 0,
        };
        encode_control_frame(frame, self.requested_page(), version);
    }

    /// Encode the completion confirmation after a successful manifest commit.
    #[must_use]
    pub fn confirmation_into(&self, frame: &mut [u8; CONFIRM_LEN]) -> bool {
        let Phase::Installed(version) = self.phase else {
            return false;
        };
        encode_control_frame(frame, DONE_PAGE_INDEX, version.get());
        true
    }

    /// Validate and install a response, using its first 128 bytes as flash scratch.
    #[inline(never)]
    pub fn accept_in_place(
        &mut self,
        flash: &mut impl Stage0Storage,
        frame: &mut [u8; RESPONSE_LEN],
    ) -> Stage0Step {
        match self.phase {
            Phase::Failed => return Stage0Step::Failed,
            Phase::Installed(version) => return Stage0Step::Installed(version),
            Phase::AwaitManifest | Phase::Receiving { .. } => {}
        }
        if !eq_bytes(&frame[..8], &RESPONSE_HEADER)
            || frame[RESPONSE_LEN - 1] != 3
            || u16::from_be_bytes([frame[141], frame[142]]) != crc_from(0, &frame[2..141])
        {
            return Stage0Step::Retry;
        }
        let page = frame[8];
        let rawver = read_u32_le_from_array::<RESPONSE_LEN, 9>(frame);
        match self.phase {
            Phase::AwaitManifest => {
                if page != MANIFEST_PAGE_INDEX {
                    return Stage0Step::Retry;
                }
                let Some((_, tail)) = frame.split_first_chunk::<DATA_OFFSET>() else {
                    return Stage0Step::Retry;
                };
                let Some((data, _)) = tail.split_first_chunk::<PAGE_SIZE>() else {
                    return Stage0Step::Retry;
                };
                let Some(parsed) = parse_manifest(data) else {
                    return Stage0Step::Retry;
                };
                let pending = PendingManifest {
                    parsed,
                    current: rawver,
                };
                let Some((scratch, _)) = frame.split_first_chunk_mut::<PAGE_SIZE>() else {
                    return self.fail();
                };
                for byte in scratch.iter_mut() {
                    *byte = 0xff;
                }
                if !flash.replace_page(Stage0PageIndex::MANIFEST, scratch) {
                    return self.fail();
                }
                self.phase = Phase::Receiving {
                    page: Stage0BodyPage::FIRST,
                    manifest: pending,
                };
                Stage0Step::Request(Stage0BodyPage::FIRST.as_page_index())
            }
            Phase::Receiving {
                page: expected,
                manifest,
            } => {
                if page != expected.as_u8() || rawver != manifest.current {
                    return Stage0Step::Retry;
                }
                let Some((_, tail)) = frame.split_first_chunk::<DATA_OFFSET>() else {
                    return self.fail();
                };
                let Some((data, _)) = tail.split_first_chunk::<PAGE_SIZE>() else {
                    return self.fail();
                };
                if !flash.replace_page(expected.as_page_index(), data) {
                    return self.fail();
                }
                if let Some(next) = expected.next() {
                    self.phase = Phase::Receiving {
                        page: next,
                        manifest,
                    };
                    Stage0Step::Request(next.as_page_index())
                } else {
                    let Some((scratch, _)) = frame.split_first_chunk_mut::<PAGE_SIZE>() else {
                        return self.fail();
                    };
                    fill_manifest_page(scratch, manifest.parsed);
                    let Some((fields, _)) = scratch.split_first_chunk::<FIELDS_LEN>() else {
                        return self.fail();
                    };
                    let Some((body, _)) = flash.app_slot().split_first_chunk::<APP_BODY_SIZE>()
                    else {
                        return self.fail();
                    };
                    if !verify_components(body, fields, manifest.parsed.crc, manifest.parsed.size)
                        || !flash.replace_page(Stage0PageIndex::MANIFEST, scratch)
                        || verify_app(flash.app_slot()) != Some(manifest.parsed.version)
                    {
                        return self.fail();
                    }
                    self.phase = Phase::Installed(manifest.parsed.version);
                    Stage0Step::Installed(manifest.parsed.version)
                }
            }
            Phase::Installed(v) => Stage0Step::Installed(v),
            Phase::Failed => Stage0Step::Failed,
        }
    }

    fn fail(&mut self) -> Stage0Step {
        self.phase = Phase::Failed;
        Stage0Step::Failed
    }
}

#[cfg(test)]
fn valid_response(f: &[u8; RESPONSE_LEN]) -> bool {
    let Some((_, payload)) = f.split_first_chunk::<2>() else {
        return false;
    };
    let Some((prefix, _)) = payload.split_first_chunk::<5>() else {
        return false;
    };
    if f[0] != 2 || f[1] != 139 || prefix != &FRAME_PREFIX || f[7] != 0 || f[143] != 3 {
        return false;
    }
    let crc = vesc_protocol::crc16(
        f.split_first_chunk::<2>()
            .and_then(|(_, r)| r.split_first_chunk::<139>())
            .map_or(&[], |(bytes, _)| bytes),
    );
    u16::from_be_bytes([f[141], f[142]]) == crc
}

/// A decoded Stage 0 request or completion confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage0WireEvent {
    /// Request one application page, with the currently installed version.
    Request {
        /// Requested application page.
        page: Stage0PageIndex,
        /// Version currently installed on the device, or zero if none.
        current_version: u32,
    },
    /// Confirm that the requested version was installed.
    Confirm {
        /// Version installed by the device.
        version: ImageVersion,
    },
}

/// Decode a Stage 0 request payload, excluding its two-byte short-frame header.
#[must_use]
pub fn decode_request_payload(payload: &[u8]) -> Option<Stage0WireEvent> {
    let payload: &[u8; REQUEST_PAYLOAD_LEN] = payload.try_into().ok()?;
    let (prefix, rest) = payload.split_first_chunk::<5>()?;
    if prefix != &FRAME_PREFIX {
        return None;
    }
    let (command, rest) = rest.split_first_chunk::<2>()?;
    let (version_bytes, _) = rest.split_first_chunk::<4>()?;
    let zero = command[0];
    let page = command[1];
    if zero != 0 {
        return None;
    }
    let version = read_u32_le_from_array::<4, 0>(version_bytes);
    if page == DONE_PAGE_INDEX {
        Some(Stage0WireEvent::Confirm {
            version: ImageVersion::try_new(version)?,
        })
    } else {
        Some(Stage0WireEvent::Request {
            page: Stage0PageIndex::try_new(page)?,
            current_version: version,
        })
    }
}

/// Encode one Stage 0 page response from its request payload and page bytes.
pub fn encode_response_into(
    request_payload: &[u8; REQUEST_PAYLOAD_LEN],
    page_bytes: &[u8; PAGE_SIZE],
    out: &mut [u8; RESPONSE_LEN],
) -> bool {
    let Some(Stage0WireEvent::Request { page, .. }) = decode_request_payload(request_payload)
    else {
        return false;
    };
    out.fill(0);
    out[0] = 2;
    out[1] = 139;
    let Some((_, payload)) = out.split_first_chunk_mut::<2>() else {
        return false;
    };
    let Some((prefix, tail)) = payload.split_first_chunk_mut::<5>() else {
        return false;
    };
    prefix.copy_from_slice(&FRAME_PREFIX);
    tail[0] = 0;
    tail[1] = page.as_u8();
    let Some((version_bytes, _)) = tail
        .split_first_chunk_mut::<2>()
        .and_then(|(_, r)| r.split_first_chunk_mut::<4>())
    else {
        return false;
    };
    let Some((_, request_version)) = request_payload.split_first_chunk::<7>() else {
        return false;
    };
    let Some((request_version, _)) = request_version.split_first_chunk::<4>() else {
        return false;
    };
    version_bytes.copy_from_slice(request_version);
    let Some((_, rest)) = out.split_first_chunk_mut::<DATA_OFFSET>() else {
        return false;
    };
    let Some((data, _)) = rest.split_first_chunk_mut::<PAGE_SIZE>() else {
        return false;
    };
    data.copy_from_slice(page_bytes);
    let Some((_, crc_region)) = out.split_first_chunk::<2>() else {
        return false;
    };
    let Some((crc_input, _)) = crc_region.split_first_chunk::<139>() else {
        return false;
    };
    let crc = vesc_protocol::crc16(crc_input);
    let Some((_, tail)) = out.split_first_chunk_mut::<141>() else {
        return false;
    };
    let Some((crc_bytes, end)) = tail.split_first_chunk_mut::<2>() else {
        return false;
    };
    crc_bytes.copy_from_slice(&crc.to_be_bytes());
    end[0] = 3;
    true
}

/// Errors returned while preparing or responding to a Stage 0 transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage0Error {
    /// Application body length is outside the supported bounds.
    InvalidBodyLength,
    /// Application image fails its manifest, vector or checksum validation.
    InvalidImage,
    /// Request framing or checksum is invalid.
    InvalidRequest,
    /// Requested page lies outside the application slot.
    PageOutOfRange,
}

#[cfg(not(target_os = "none"))]
impl core::fmt::Display for Stage0Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::InvalidBodyLength => "invalid application body length",
            Self::InvalidImage => "invalid Stage 0 application image",
            Self::InvalidRequest => "invalid Stage 0 request",
            Self::PageOutOfRange => "out of range Stage 0 page",
        })
    }
}

#[cfg(not(target_os = "none"))]
impl core::error::Error for Stage0Error {}

/// Build a padded single-slot application with a committed manifest.
#[cfg(not(target_os = "none"))]
pub fn package_stage0_app(
    version: ImageVersion,
    app_body: &[u8],
) -> Result<[u8; APP_SLOT_SIZE], Stage0Error> {
    if !(MIN_APP_LEN..=APP_BODY_SIZE).contains(&app_body.len()) {
        return Err(Stage0Error::InvalidBodyLength);
    }
    let mut slot = [0xff; APP_SLOT_SIZE];
    slot[..app_body.len()].copy_from_slice(app_body);
    let size = u32::try_from(app_body.len()).map_err(|_| Stage0Error::InvalidBodyLength)?;
    {
        let m = &mut slot[APP_BODY_SIZE..];
        m[..8].copy_from_slice(MANIFEST_MAGIC);
        m[8..12].copy_from_slice(&APP_BASE.to_le_bytes());
        m[12..16].copy_from_slice(&version.to_le_bytes());
        m[16..20].copy_from_slice(&size.to_le_bytes());
    }
    let fields: &[u8; FIELDS_LEN] = slot[APP_BODY_SIZE..APP_BODY_SIZE + FIELDS_LEN]
        .try_into()
        .map_err(|_| Stage0Error::InvalidImage)?;
    let body: &[u8; APP_BODY_SIZE] = slot[..APP_BODY_SIZE]
        .try_into()
        .map_err(|_| Stage0Error::InvalidImage)?;
    let mut crc = crc_from(0, fields);
    crc = crc_from(crc, body);
    slot[APP_BODY_SIZE + CRC_OFFSET..].copy_from_slice(&crc.to_be_bytes());
    Ok(slot)
}

/// Host-side responder for the Stage 0 request stream.
#[cfg(not(target_os = "none"))]
pub struct Stage0Sender {
    image: [u8; APP_SLOT_SIZE],
}

#[cfg(not(target_os = "none"))]
impl Stage0Sender {
    /// Prepare one validated app image for transfer.
    pub fn new(image: [u8; APP_SLOT_SIZE]) -> Result<Self, Stage0Error> {
        verify_app(&image).ok_or(Stage0Error::InvalidImage)?;
        Ok(Self { image })
    }
    /// Fill a response to a valid request or confirmation.
    pub fn respond(
        &self,
        request: &[u8; REQUEST_LEN],
        response: &mut [u8; RESPONSE_LEN],
    ) -> Result<bool, Stage0Error> {
        let Some((_, request_body)) = request.split_first_chunk::<2>() else {
            return Err(Stage0Error::InvalidRequest);
        };
        let Some((request_payload, _)) = request_body.split_first_chunk::<REQUEST_PAYLOAD_LEN>()
        else {
            return Err(Stage0Error::InvalidRequest);
        };
        let Some((prefix, _)) = request_payload.split_first_chunk::<5>() else {
            return Err(Stage0Error::InvalidRequest);
        };
        if request[0] != 2
            || request[1] != 11
            || prefix != &FRAME_PREFIX
            || request[7] != 0
            || request[15] != 3
        {
            return Err(Stage0Error::InvalidRequest);
        }
        let Some((crc_input, _)) = request
            .split_first_chunk::<2>()
            .and_then(|(_, p)| p.split_first_chunk::<11>())
        else {
            return Err(Stage0Error::InvalidRequest);
        };
        let Some((crc_bytes, _)) = request
            .split_first_chunk::<13>()
            .and_then(|(_, p)| p.split_first_chunk::<2>())
        else {
            return Err(Stage0Error::InvalidRequest);
        };
        if u16::from_be_bytes(*crc_bytes) != vesc_protocol::crc16(crc_input) {
            return Err(Stage0Error::InvalidRequest);
        }
        let Some(event) = decode_request_payload(request_payload) else {
            return Err(Stage0Error::InvalidRequest);
        };
        let Stage0WireEvent::Request { page: index, .. } = event else {
            return Ok(false);
        };
        let range = index.byte_range();
        let page_bytes: &[u8; PAGE_SIZE] = self
            .image
            .get(range)
            .ok_or(Stage0Error::PageOutOfRange)?
            .try_into()
            .map_err(|_| Stage0Error::PageOutOfRange)?;
        if !encode_response_into(request_payload, page_bytes, response) {
            return Err(Stage0Error::InvalidRequest);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vesc_protocol::seal_short_frame;

    fn body() -> [u8; MIN_APP_LEN] {
        let mut b = [0xff; MIN_APP_LEN];
        b[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
        b[4..8].copy_from_slice(
            &(APP_BASE + u32::try_from(VECTORS_LEN + 8 + 1).unwrap()).to_le_bytes(),
        );
        b[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(STAGE1_APP_MARKER);
        b[VECTORS_LEN + 8..].copy_from_slice(&[0xfe, 0xe7]);
        b
    }
    fn request(page: u8) -> [u8; REQUEST_LEN] {
        let mut f = [0; REQUEST_LEN];
        f[0] = 2;
        f[1] = 11;
        f[2..7].copy_from_slice(&FRAME_PREFIX);
        f[7] = 0;
        f[8] = page;
        f[15] = 3;
        assert!(seal_short_frame(&mut f));
        f
    }
    struct Flash {
        bytes: [u8; APP_SLOT_SIZE],
        fail_at: Option<u8>,
        writes: u8,
    }
    impl Stage0Storage for Flash {
        fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
            &self.bytes
        }
        fn replace_page(&mut self, p: Stage0PageIndex, d: &[u8; PAGE_SIZE]) -> bool {
            if self.fail_at == Some(self.writes) {
                return false;
            }
            self.writes += 1;
            let i = usize::from(p.as_u8()) * PAGE_SIZE;
            self.bytes[i..i + PAGE_SIZE].copy_from_slice(d);
            true
        }
    }
    fn response(page: u8, ver: u32, data: &[u8; PAGE_SIZE]) -> [u8; RESPONSE_LEN] {
        let mut f = [0; RESPONSE_LEN];
        f[0] = 2;
        f[1] = 139;
        f[2..7].copy_from_slice(&FRAME_PREFIX);
        f[7] = 0;
        f[8] = page;
        f[9..13].copy_from_slice(&ver.to_le_bytes());
        f[DATA_OFFSET..DATA_OFFSET + PAGE_SIZE].copy_from_slice(data);
        let c = vesc_protocol::crc16(&f[2..141]);
        f[141..143].copy_from_slice(&c.to_be_bytes());
        f[143] = 3;
        f
    }
    #[test]
    fn install_and_downgrade_roundtrip() {
        let b = body();
        let image = package_stage0_app(ImageVersion::try_new(4).unwrap(), &b).unwrap();
        assert_eq!(verify_app(&image).unwrap().get(), 4);
        let mut flash = Flash {
            bytes: [0xff; APP_SLOT_SIZE],
            fail_at: None,
            writes: 0,
        };
        let mut t = Stage0Transfer::new(None);
        let mut r = response(
            MANIFEST_PAGE_INDEX,
            0,
            image[APP_BODY_SIZE..].try_into().unwrap(),
        );
        assert_eq!(
            t.accept_in_place(&mut flash, &mut r),
            Stage0Step::Request(Stage0PageIndex::FIRST)
        );
        for page in 0..MANIFEST_PAGE_INDEX {
            let chunk: &[u8; PAGE_SIZE] = image
                [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
                .try_into()
                .unwrap();
            let mut r = response(page, 0, chunk);
            let s = t.accept_in_place(&mut flash, &mut r);
            if page == MANIFEST_PAGE_INDEX - 1 {
                assert_eq!(s, Stage0Step::Installed(ImageVersion::try_new(4).unwrap()));
            }
        }
        let old = package_stage0_app(ImageVersion::try_new(2).unwrap(), &b).unwrap();
        let mut flash = Flash {
            bytes: image,
            fail_at: None,
            writes: 0,
        };
        let mut t = Stage0Transfer::new(None);
        let mut r = response(
            MANIFEST_PAGE_INDEX,
            0,
            old[APP_BODY_SIZE..].try_into().unwrap(),
        );
        assert_eq!(
            t.accept_in_place(&mut flash, &mut r),
            Stage0Step::Request(Stage0PageIndex::FIRST)
        );
        for page in 0..MANIFEST_PAGE_INDEX {
            let chunk: &[u8; PAGE_SIZE] = old
                [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
                .try_into()
                .unwrap();
            let mut r = response(page, 0, chunk);
            let s = t.accept_in_place(&mut flash, &mut r);
            if page == MANIFEST_PAGE_INDEX - 1 {
                assert_eq!(s, Stage0Step::Installed(ImageVersion::try_new(2).unwrap()));
            }
        }
    }
    #[test]
    fn page_range_never_addresses_stage0() {
        assert_eq!(Stage0PageIndex::try_new(MANIFEST_PAGE_INDEX + 1), None);
        assert_eq!(
            Stage0PageIndex::try_new(0).unwrap().flash_page().address(),
            APP_BASE
        );
    }
    #[test]
    fn failed_invalidation_is_terminal() {
        let mut flash = Flash {
            bytes: [0xff; APP_SLOT_SIZE],
            fail_at: Some(0),
            writes: 0,
        };
        let img = package_stage0_app(ImageVersion::try_new(1).unwrap(), &body()).unwrap();
        let mut t = Stage0Transfer::new(None);
        let mut r = response(
            MANIFEST_PAGE_INDEX,
            0,
            img[APP_BODY_SIZE..].try_into().unwrap(),
        );
        assert_eq!(t.accept_in_place(&mut flash, &mut r), Stage0Step::Failed);
    }

    #[test]
    fn bad_frame_and_unexpected_page_retry_without_ending_transfer() {
        let image = package_stage0_app(ImageVersion::try_new(4).unwrap(), &body()).unwrap();
        let mut flash = Flash {
            bytes: [0xff; APP_SLOT_SIZE],
            fail_at: None,
            writes: 0,
        };
        let mut transfer = Stage0Transfer::new(None);
        let mut manifest = response(
            MANIFEST_PAGE_INDEX,
            0,
            image[APP_BODY_SIZE..].try_into().unwrap(),
        );
        assert_eq!(
            transfer.accept_in_place(&mut flash, &mut manifest),
            Stage0Step::Request(Stage0PageIndex::FIRST)
        );

        let mut corrupt = response(0, 0, image[..PAGE_SIZE].try_into().unwrap());
        corrupt[20] ^= 1;
        assert_eq!(
            transfer.accept_in_place(&mut flash, &mut corrupt),
            Stage0Step::Retry
        );
        assert_eq!(flash.writes, 1);

        let mut wrong_page = response(1, 0, image[PAGE_SIZE..2 * PAGE_SIZE].try_into().unwrap());
        assert_eq!(
            transfer.accept_in_place(&mut flash, &mut wrong_page),
            Stage0Step::Retry
        );
        assert_eq!(flash.writes, 1);

        let mut correct_page = response(0, 0, image[..PAGE_SIZE].try_into().unwrap());
        assert_eq!(
            transfer.accept_in_place(&mut flash, &mut correct_page),
            Stage0Step::Request(Stage0PageIndex::try_new(1).unwrap())
        );
    }

    #[test]
    fn every_pre_commit_power_cut_leaves_no_bootable_partial_image() {
        let old = package_stage0_app(ImageVersion::try_new(1).unwrap(), &body()).unwrap();
        let new = package_stage0_app(ImageVersion::try_new(2).unwrap(), &body()).unwrap();
        // Fail each write after invalidation in turn, through final manifest commit.
        for failed_write in 1..=APP_PAGES_U8 {
            let mut flash = Flash {
                bytes: old,
                fail_at: Some(failed_write),
                writes: 0,
            };
            let mut transfer = Stage0Transfer::new(None);
            let mut frame = response(
                MANIFEST_PAGE_INDEX,
                1,
                new[APP_BODY_SIZE..].try_into().unwrap(),
            );
            assert_eq!(
                transfer.accept_in_place(&mut flash, &mut frame),
                Stage0Step::Request(Stage0PageIndex::FIRST)
            );
            for page in 0..MANIFEST_PAGE_INDEX {
                let chunk: &[u8; PAGE_SIZE] = new
                    [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
                    .try_into()
                    .unwrap();
                let mut frame = response(page, 1, chunk);
                if transfer.accept_in_place(&mut flash, &mut frame) == Stage0Step::Failed {
                    break;
                }
            }
            assert_eq!(flash.writes, failed_write);
            assert_eq!(
                verify_app(&flash.bytes),
                None,
                "failed write {failed_write}"
            );
        }
        let mut flash = Flash {
            bytes: old,
            fail_at: None,
            writes: 0,
        };
        let mut transfer = Stage0Transfer::new(None);
        let mut frame = response(
            MANIFEST_PAGE_INDEX,
            1,
            new[APP_BODY_SIZE..].try_into().unwrap(),
        );
        let _ = transfer.accept_in_place(&mut flash, &mut frame);
        for page in 0..MANIFEST_PAGE_INDEX {
            let chunk: &[u8; PAGE_SIZE] = new
                [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
                .try_into()
                .unwrap();
            let mut frame = response(page, 1, chunk);
            let _ = transfer.accept_in_place(&mut flash, &mut frame);
        }
        assert_eq!(verify_app(&flash.bytes).unwrap().get(), 2);
    }

    #[test]
    fn verify_rejects_corrupt_crc_and_invalid_vectors() {
        let mut image = package_stage0_app(ImageVersion::try_new(7).unwrap(), &body()).unwrap();
        image[APP_BODY_SIZE + CRC_OFFSET] ^= 1;
        assert_eq!(verify_app(&image), None);
        let mut bad_body = body();
        bad_body[4] &= !1;
        let image = package_stage0_app(ImageVersion::try_new(7).unwrap(), &bad_body).unwrap();
        assert_eq!(verify_app(&image), None);
    }
    #[test]
    fn sender_responds_to_valid_request() {
        let image = package_stage0_app(ImageVersion::try_new(3).unwrap(), &body()).unwrap();
        let sender = Stage0Sender::new(image).unwrap();
        let req = request(MANIFEST_PAGE_INDEX);
        let mut out = [0; RESPONSE_LEN];
        assert!(sender.respond(&req, &mut out).unwrap());
        assert!(valid_response(&out));
    }
}
