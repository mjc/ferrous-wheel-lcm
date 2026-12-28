//! Borrowed slot/manifest views and single-pass boot verification.

use super::{
    APP_BODY_SIZE, APP_BODY_SIZE_U32, INITIAL_MSP, MANIFEST_FIELDS_LEN, MANIFEST_LEN,
    MANIFEST_MAGIC, MANIFEST_SIZE_OFFSET, MANIFEST_SLOT_BASE_OFFSET, MANIFEST_VERSION_OFFSET,
    MIN_APP_LEN_U32, PAGE_SIZE, RESET_VECTOR_OFFSET, SLOT_SIZE, Slots, VECTORS_LEN_U32,
    layout::{ImageVersion, PageIndex, SlotId},
    read_u32_le_from_array,
};

/// Borrowed view of a 4 KiB slot split into its body and manifest page without copying.
#[derive(Clone, Copy)]
pub struct SlotView<'a> {
    body: &'a [u8; APP_BODY_SIZE],
    manifest: &'a [u8; PAGE_SIZE],
}

impl<'a> SlotView<'a> {
    /// Borrow a raw [`SLOT_SIZE`]-byte slot array as body and manifest views.
    #[must_use]
    pub const fn from_slot(slot: &'a [u8; SLOT_SIZE]) -> Self {
        let (body, rest) = slot
            .split_first_chunk::<APP_BODY_SIZE>()
            .expect("SLOT_SIZE >= APP_BODY_SIZE");
        let (manifest, _) = rest
            .split_first_chunk::<PAGE_SIZE>()
            .expect("SLOT_SIZE - APP_BODY_SIZE >= PAGE_SIZE");
        Self { body, manifest }
    }

    /// Borrow one slot from a dual-slot pair without repeating `match slot`.
    #[must_use]
    pub const fn from_slots(slots: &'a Slots, slot: SlotId) -> Self {
        Self::from_slot(&slots[slot.index()])
    }

    /// Borrow a slice as a [`SlotView`] if its length equals [`SLOT_SIZE`].
    #[must_use]
    pub fn try_from_slice(slice: &'a [u8]) -> Option<Self> {
        let slot: &'a [u8; SLOT_SIZE] = slice.try_into().ok()?;
        Some(Self::from_slot(slot))
    }

    /// Return the borrowed 3,968-byte padded application body.
    #[must_use]
    pub const fn body(&self) -> &'a [u8; APP_BODY_SIZE] {
        self.body
    }

    /// Return the borrowed 128-byte manifest page.
    #[must_use]
    pub const fn manifest_page(&self) -> &'a [u8; PAGE_SIZE] {
        self.manifest
    }

    /// Parse the manifest page into a borrowed [`ManifestView`].
    #[must_use]
    pub const fn manifest(&self) -> ManifestView<'a> {
        ManifestView::from_page(self.manifest)
    }

    /// Borrow a single 128-byte page from the slot.
    #[must_use]
    pub fn page(&self, index: PageIndex) -> &'a [u8; PAGE_SIZE] {
        match index.body_page() {
            Some(body_page) => {
                let (chunks, _) = self.body.as_chunks::<PAGE_SIZE>();
                &chunks[usize::from(body_page.as_u8())]
            }
            None => self.manifest,
        }
    }
}

/// Borrowed view of a 128-byte manifest page.
#[derive(Clone, Copy)]
pub struct ManifestView<'a> {
    fields: &'a [u8; MANIFEST_FIELDS_LEN],
    commit_crc: u16,
}

impl<'a> ManifestView<'a> {
    /// Parse a borrowed 128-byte manifest page without copying.
    #[must_use]
    pub const fn from_page(page: &'a [u8; PAGE_SIZE]) -> Self {
        let Some((fields, _)) = page.split_first_chunk::<MANIFEST_FIELDS_LEN>() else {
            unreachable!()
        };
        let Some((_, crc_bytes)) = page.split_last_chunk::<2>() else {
            unreachable!()
        };
        Self {
            fields,
            commit_crc: u16::from_be_bytes(*crc_bytes),
        }
    }

    /// Return the 20 fixed manifest header bytes (`magic`, `slot_base`, `version`, `size`).
    #[must_use]
    pub const fn fields(&self) -> &'a [u8; MANIFEST_FIELDS_LEN] {
        self.fields
    }

    /// Return the big-endian commit CRC-16 stored at bytes `126..128`.
    #[must_use]
    pub const fn commit_crc(&self) -> u16 {
        self.commit_crc
    }
}

/// Compact manifest header retained in RAM between loader maintenance polls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingManifest {
    fields: [u8; MANIFEST_LEN],
    commit_crc: u16,
}

impl PendingManifest {
    /// Capture a validated manifest page into compact RAM storage.
    #[must_use]
    pub const fn from_page(page: &[u8; PAGE_SIZE]) -> Self {
        let Some((fields, _)) = page.split_first_chunk::<MANIFEST_LEN>() else {
            unreachable!()
        };
        let Some((_, crc_bytes)) = page.split_last_chunk::<2>() else {
            unreachable!()
        };
        Self {
            fields: *fields,
            commit_crc: u16::from_be_bytes(*crc_bytes),
        }
    }

    /// Return the fixed 20-byte manifest header fields.
    #[must_use]
    pub const fn header_fields(&self) -> &[u8; MANIFEST_FIELDS_LEN] {
        &self.fields
    }

    /// Return the trailing big-endian commit CRC-16.
    #[must_use]
    pub const fn commit_crc(&self) -> u16 {
        self.commit_crc
    }

    /// Fill an erased-padded 128-byte manifest page for flash commit in place.
    pub fn write_commit_page(&self, page: &mut [u8; PAGE_SIZE]) {
        page.fill(0xff);
        let Some((dst, _)) = page.split_first_chunk_mut::<MANIFEST_LEN>() else {
            unreachable!()
        };
        dst.copy_from_slice(&self.fields);
        let Some((_, crc_dst)) = page.split_last_chunk_mut::<2>() else {
            unreachable!()
        };
        crc_dst.copy_from_slice(&self.commit_crc.to_be_bytes());
    }

    /// Build a full erased-padded 128-byte manifest page for flash commit.
    #[must_use]
    pub fn to_commit_page(&self) -> [u8; PAGE_SIZE] {
        let mut page = [0xff; PAGE_SIZE];
        self.write_commit_page(&mut page);
        page
    }
}

/// Verified application slot produced by [`inspect_slots`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedSlot {
    id: SlotId,
    version: ImageVersion,
}

impl VerifiedSlot {
    /// Return the physical slot holding the verified image.
    #[must_use]
    pub const fn id(self) -> SlotId {
        self.id
    }

    /// Return the verified non-zero RFC 1982 image version.
    #[must_use]
    pub const fn version(self) -> ImageVersion {
        self.version
    }
}

/// Single-pass verification outcome across both application slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootCandidates {
    /// Neither slot holds a valid image.
    Empty,
    /// Exactly one slot holds a valid image; no fallback slot exists.
    One(VerifiedSlot),
    /// Both slots hold valid images, ordered by RFC 1982 serial comparison.
    Two {
        /// Preferred slot to boot normally.
        primary: VerifiedSlot,
        /// Older valid slot used on watchdog reset or fallback button hold.
        fallback: VerifiedSlot,
    },
}

impl BootCandidates {
    /// Return the primary verified slot, if any.
    #[must_use]
    pub const fn primary(self) -> Option<VerifiedSlot> {
        match self {
            Self::Empty => None,
            Self::One(slot) | Self::Two { primary: slot, .. } => Some(slot),
        }
    }

    /// Return the fallback verified slot when both slots are valid.
    #[must_use]
    pub const fn fallback(self) -> Option<VerifiedSlot> {
        match self {
            Self::Two { fallback, .. } => Some(fallback),
            Self::Empty | Self::One(_) => None,
        }
    }
}

pub(crate) fn parse_manifest_header(
    slot: SlotId,
    fields: &[u8; MANIFEST_FIELDS_LEN],
) -> Option<(ImageVersion, u32)> {
    if !fields.iter().zip(MANIFEST_MAGIC).all(|(a, b)| a == b) {
        return None;
    }
    let expected_base =
        read_u32_le_from_array::<MANIFEST_FIELDS_LEN, MANIFEST_SLOT_BASE_OFFSET>(fields);
    let version = ImageVersion::try_new(read_u32_le_from_array::<
        MANIFEST_FIELDS_LEN,
        MANIFEST_VERSION_OFFSET,
    >(fields))?;
    let size = read_u32_le_from_array::<MANIFEST_FIELDS_LEN, MANIFEST_SIZE_OFFSET>(fields);
    (expected_base == slot.base() && (MIN_APP_LEN_U32..=APP_BODY_SIZE_U32).contains(&size))
        .then_some((version, size))
}

pub(crate) fn image_crc(fields: &[u8; MANIFEST_FIELDS_LEN], body: &[u8; APP_BODY_SIZE]) -> u16 {
    crate::crc_from(crate::crc(fields), body)
}

#[inline(never)]
pub(crate) fn verify_components(
    slot: SlotId,
    body: &[u8; APP_BODY_SIZE],
    manifest: &[u8; MANIFEST_LEN],
    commit_crc: u16,
) -> Option<ImageVersion> {
    let (version, size) = parse_manifest_header(slot, manifest)?;
    let base = read_u32_le_from_array::<MANIFEST_FIELDS_LEN, MANIFEST_SLOT_BASE_OFFSET>(manifest);
    let msp = read_u32_le_from_array::<APP_BODY_SIZE, 0>(body);
    let reset = read_u32_le_from_array::<APP_BODY_SIZE, RESET_VECTOR_OFFSET>(body);
    let reset_offset = (reset & !1).wrapping_sub(base);
    if msp != INITIAL_MSP
        || reset & 1 == 0
        || !(VECTORS_LEN_U32..=size - 2).contains(&reset_offset)
        || image_crc(manifest, body) != commit_crc
    {
        return None;
    }
    Some(version)
}

pub(crate) fn verify_pending(
    slot: SlotId,
    body: &[u8; APP_BODY_SIZE],
    pending: &PendingManifest,
) -> Option<ImageVersion> {
    verify_components(slot, body, &pending.fields, pending.commit_crc)
}

pub(crate) fn verify_slot_view(slot: SlotId, view: SlotView<'_>) -> Option<ImageVersion> {
    let (manifest, _) = view.manifest_page().split_first_chunk::<MANIFEST_LEN>()?;
    let (_, crc_bytes) = view.manifest_page().split_last_chunk::<2>()?;
    verify_components(slot, view.body(), manifest, u16::from_be_bytes(*crc_bytes))
}

#[cfg(not(target_os = "none"))]
pub(crate) fn verify_manifest_and_body(
    slot: SlotId,
    body: &[u8],
    manifest: &[u8],
) -> Option<ImageVersion> {
    let body: &[u8; APP_BODY_SIZE] = body.try_into().ok()?;
    let page: &[u8; PAGE_SIZE] = manifest.try_into().ok()?;
    let (hdr, _) = page.split_first_chunk::<MANIFEST_LEN>()?;
    let (_, crc_bytes) = page.split_last_chunk::<2>()?;
    verify_components(slot, body, hdr, u16::from_be_bytes(*crc_bytes))
}

/// Verify both application slots in a single pass and classify the boot candidates.
///
/// Always re-read flash after maintenance rather than reusing a scan captured
/// before an update attempt.
#[must_use]
pub fn inspect_slots(slots: &Slots) -> BootCandidates {
    let [slot_a, slot_b] = slots;
    let a = verify_slot_view(SlotId::A, SlotView::from_slot(slot_a)).map(|version| VerifiedSlot {
        id: SlotId::A,
        version,
    });
    let b = verify_slot_view(SlotId::B, SlotView::from_slot(slot_b)).map(|version| VerifiedSlot {
        id: SlotId::B,
        version,
    });
    match (a, b) {
        (None, None) => BootCandidates::Empty,
        (Some(only), None) | (None, Some(only)) => BootCandidates::One(only),
        (Some(first), Some(second)) => {
            if second.version.is_newer_than(Some(first.version)) {
                BootCandidates::Two {
                    primary: second,
                    fallback: first,
                }
            } else {
                BootCandidates::Two {
                    primary: first,
                    fallback: second,
                }
            }
        }
    }
}
