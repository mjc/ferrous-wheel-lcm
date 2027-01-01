//! HK32F030MF4P6 memory map and coarse address-range classifier.

#![forbid(unsafe_code)]

use core::{fmt, iter::FusedIterator, num::NonZeroU32};

/// Start address of HK32F030MF4P6 main flash (`0x0800_0000`).
pub const FLASH_BASE: u32 = 0x0800_0000;
/// Total HK32F030MF4P6 main flash size in bytes (`u32`, 16 KiB).
pub const FLASH_SIZE_U32: u32 = 16_384;
/// Total HK32F030MF4P6 main flash size (16 KiB).
pub const FLASH_SIZE: usize = 16_384;
/// Exclusive end address of the 16 KiB main flash (`0x0800_4000`).
pub const FLASH_END: u32 = FLASH_BASE + FLASH_SIZE_U32;
/// Size of one HK32F030M flash erase/program page in bytes (`u32`, 128 bytes).
pub const PAGE_SIZE_U32: u32 = 128;
/// Size of one HK32F030M flash erase/program page (128 bytes).
pub const PAGE_SIZE: usize = 128;
/// Number of 128-byte pages in HK32F030MF4P6 main flash.
pub const MAIN_FLASH_PAGES_U8: u8 = 128;

const _: () = assert!(FLASH_SIZE == 16_384 && FLASH_SIZE_U32 == 16_384);
const _: () = assert!(PAGE_SIZE == 128 && PAGE_SIZE_U32 == 128);
const _: () = assert!(FLASH_SIZE / PAGE_SIZE == 128 && MAIN_FLASH_PAGES_U8 == 128);

/// Start of on-chip 2 KiB SRAM (`0x2000_0000`).
pub const SRAM_BASE: u32 = 0x2000_0000;
/// Exclusive end of on-chip SRAM and default initial stack pointer (`0x2000_0800`).
pub const SRAM_END: u32 = 0x2000_0800;
/// Initial main stack pointer at the top of the 2 KiB HK32F030M SRAM.
pub const INITIAL_MSP: u32 = SRAM_END;
/// Length in bytes of the full Cortex-M0 vector table (48 words: 16 core + 32 IRQs).
pub const VECTORS_LEN: usize = 192;
/// Length in bytes of the Stage-0 shim core exception table (16 words: MSP..=SysTick).
pub const SHIM_VECTORS_LEN: usize = 64;

const _: () = assert!(VECTORS_LEN == 192);
const _: () = assert!(SHIM_VECTORS_LEN == 64);

/// Start of on-chip EEPROM (`0x0C00_0000`).
pub const EEPROM_START: u32 = 0x0c00_0000;
/// Total HK32F030MF4P6 data EEPROM size in bytes (`u32`, 448 bytes).
pub const EEPROM_SIZE_U32: u32 = 448;
/// Total HK32F030MF4P6 data EEPROM size (448 bytes).
pub const EEPROM_SIZE: usize = 448;
/// Exclusive end of on-chip EEPROM (`0x0C00_01C0`).
pub const EEPROM_END: u32 = EEPROM_START + EEPROM_SIZE_U32;

const _: () = assert!(EEPROM_SIZE == 448 && EEPROM_SIZE_U32 == 448 && EEPROM_END == 0x0c00_01c0);

/// A checked EEPROM byte interval whose length is also the record's array length.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EepromRegion<const N: usize>(usize);

impl<const N: usize> EepromRegion<N> {
    /// The empty interval at the exclusive end is valid.
    #[must_use]
    pub const fn try_new(offset: usize) -> Option<Self> {
        if offset <= EEPROM_SIZE && N <= EEPROM_SIZE - offset {
            Some(Self(offset))
        } else {
            None
        }
    }

    /// Byte offsets relative to the start of EEPROM.
    #[must_use]
    pub const fn range(self) -> core::ops::Range<usize> {
        self.0..self.0 + N
    }
}

/// Start of factory bootloader ROM (`0x1FFF_E000`).
pub const SYSTEM_MEM_START: u32 = 0x1fff_e000;
/// Exclusive end of System Memory (`0x2000_0000`).
pub const SYSTEM_MEM_END: u32 = 0x2000_0000;

/// Start of the HK32 Option Bytes block (`0x1FFF_F800`).
///
/// Option Bytes store chip-wide non-volatile settings including readout
/// protection (`RDP`). Writing `RDP2` (`0x33CC`) permanently disables SWD
/// debugging and cannot be undone.
pub const OPT_BYTES_BASE: u32 = 0x1fff_f800;
/// Exclusive end of the 6 Option Byte words (`OB0..=OB5`).
///
/// Factory calibration data (such as HSI clock trim at `0x1FFF_F820`) lives
/// immediately after this address, so standalone firmware is allowed to read
/// constants past `OPT_BYTES_WORD_END`.
pub const OPT_BYTES_WORD_END: u32 = 0x1fff_f818;
/// Exclusive end of the Option Bytes region rejected for writes (`0x2000_0000`).
pub const OPT_BYTES_END: u32 = 0x2000_0000;
/// Factory HSI32 oscillator trim calibration word (`0x1FFF_F820`).
pub const HSI_TRIM_ADDR: u32 = 0x1fff_f820;

/// Start of memory-mapped peripheral register space (`0x4000_0000`).
pub const PERIPH_START: u32 = 0x4000_0000;

/// Validated 128-byte-aligned page base address fully inside HK32F030MF4P6
/// main flash (`0x0800_0000..0x0800_4000`).
///
/// `MainFlashPage` proves physical alignment and flash bounds only; it does
/// **not** authorize erasing or programming a page. Recovery code remains
/// responsible for proving the page belongs to the application region.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct MainFlashPage(NonZeroU32);

const _: () = {
    assert!(core::mem::size_of::<MainFlashPage>() == 4);
    assert!(core::mem::size_of::<Option<MainFlashPage>>() == 4);
};

impl MainFlashPage {
    /// Validate that `address` is 128-byte aligned and `address..address + 128`
    /// lies completely within main flash without arithmetic overflow.
    #[must_use]
    pub const fn try_new(address: u32) -> Option<Self> {
        const {
            assert!(PAGE_SIZE_U32.is_power_of_two());
            assert!(PAGE_SIZE_U32 <= FLASH_SIZE_U32);
        }
        if address < FLASH_BASE
            || address > FLASH_END - PAGE_SIZE_U32
            || !address.is_multiple_of(PAGE_SIZE_U32)
        {
            return None;
        }
        match NonZeroU32::new(address) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Construct the 128-byte-aligned page at 0-based page index `0..128` inside main flash.
    #[must_use]
    pub const fn from_index(index: u8) -> Option<Self> {
        if index >= MAIN_FLASH_PAGES_U8 {
            return None;
        }
        let address = FLASH_BASE + u32::from_le_bytes([index, 0, 0, 0]) * PAGE_SIZE_U32;
        match NonZeroU32::new(address) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Return the validated 128-byte-aligned page start address.
    #[must_use]
    pub const fn address(self) -> u32 {
        self.0.get()
    }
}

/// Validated contiguous half-open range of 128-byte-aligned main-flash pages.
///
/// Every yielded [`MainFlashPage`] is proven at construction time to lie
/// inside HK32F030MF4P6 main flash (`0x0800_0000..0x0800_4000`) on a 128-byte
/// boundary. Like [`MainFlashPage`], this proves physical alignment and flash
/// bounds only; callers remain responsible for proving write authorization.
///
/// Invariants:
/// - `FLASH_BASE <= start <= end <= FLASH_END`
/// - `start` and `end` are both `PAGE_SIZE_U32`-aligned
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MainFlashPageRange {
    start: NonZeroU32,
    end: NonZeroU32,
}

impl MainFlashPageRange {
    /// Construct the validated half-open page range `[start_index, end_index)`.
    ///
    /// Returns `None` if `start_index > end_index` or `end_index > MAIN_FLASH_PAGES_U8`.
    #[must_use]
    pub const fn from_indices(start_index: u8, end_index: u8) -> Option<Self> {
        if start_index > end_index || end_index > MAIN_FLASH_PAGES_U8 {
            return None;
        }
        let start = FLASH_BASE + u32::from_le_bytes([start_index, 0, 0, 0]) * PAGE_SIZE_U32;
        let end = FLASH_BASE + u32::from_le_bytes([end_index, 0, 0, 0]) * PAGE_SIZE_U32;
        match (NonZeroU32::new(start), NonZeroU32::new(end)) {
            (Some(start), Some(end)) => Some(Self { start, end }),
            _ => None,
        }
    }

    /// Number of pages in the range.
    #[inline]
    #[must_use]
    pub const fn len(self) -> usize {
        let count = (self.end.get() - self.start.get()) / PAGE_SIZE_U32;
        let [lo, ..] = count.to_le_bytes();
        let mut bytes = [0u8; core::mem::size_of::<usize>()];
        bytes[0] = lo;
        usize::from_le_bytes(bytes)
    }

    /// Whether the range contains no pages.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start.get() >= self.end.get()
    }

    /// Return the first page in the range without modifying it.
    #[inline]
    #[must_use]
    pub const fn first(self) -> Option<MainFlashPage> {
        if self.is_empty() {
            None
        } else {
            Some(MainFlashPage(self.start))
        }
    }

    /// Remove and return the first page alongside the remaining range.
    #[inline]
    #[must_use]
    pub const fn split_first(self) -> Option<(MainFlashPage, Self)> {
        if self.is_empty() {
            return None;
        }
        // Invariant: `self.start < self.end <= FLASH_END`, so adding
        // `PAGE_SIZE_U32` cannot overflow and remains non-zero.
        let Some(next) = NonZeroU32::new(self.start.get() + PAGE_SIZE_U32) else {
            return None;
        };
        Some((
            MainFlashPage(self.start),
            Self {
                start: next,
                end: self.end,
            },
        ))
    }

    /// Remove and return the last page alongside the preceding range.
    #[inline]
    #[must_use]
    pub const fn split_last(self) -> Option<(MainFlashPage, Self)> {
        if self.is_empty() {
            return None;
        }
        // Invariant: `FLASH_BASE <= self.start < self.end`, so subtracting
        // `PAGE_SIZE_U32` stays at or above `FLASH_BASE` (non-zero).
        let Some(last) = NonZeroU32::new(self.end.get() - PAGE_SIZE_U32) else {
            return None;
        };
        Some((
            MainFlashPage(last),
            Self {
                start: self.start,
                end: last,
            },
        ))
    }

    /// Iterate over every validated [`MainFlashPage`] in ascending address order.
    #[inline]
    #[must_use]
    pub const fn iter(self) -> MainFlashPageIter {
        MainFlashPageIter(self)
    }
}

impl IntoIterator for MainFlashPageRange {
    type Item = MainFlashPage;
    type IntoIter = MainFlashPageIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Iterator yielding validated contiguous [`MainFlashPage`]s without
/// per-page bounds re-validation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MainFlashPageIter(MainFlashPageRange);

impl Iterator for MainFlashPageIter {
    type Item = MainFlashPage;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (page, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(page)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.0.len();
        (remaining, Some(remaining))
    }
}

impl DoubleEndedIterator for MainFlashPageIter {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let (page, rest) = self.0.split_last()?;
        self.0 = rest;
        Some(page)
    }
}

impl ExactSizeIterator for MainFlashPageIter {
    #[inline]
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl FusedIterator for MainFlashPageIter {}

/// Validated non-empty half-open `u32` address range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NonEmptyRange32 {
    start: u32,
    end: u32,
}

impl NonEmptyRange32 {
    /// Validate a non-empty half-open range.
    #[must_use]
    pub const fn try_new(start: u32, end: u32) -> Option<Self> {
        if start < end {
            Some(Self { start, end })
        } else {
            None
        }
    }

    /// Whether two known non-empty ranges overlap.
    #[inline]
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && self.end > other.start
    }
}

/// Validated non-empty half-open `u64` address range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NonEmptyRange64 {
    start: u64,
    end: u64,
}

impl NonEmptyRange64 {
    /// Validate a non-empty half-open range.
    #[must_use]
    pub const fn try_new(start: u64, end: u64) -> Option<Self> {
        if start < end {
            Some(Self { start, end })
        } else {
            None
        }
    }

    /// Start of the half-open interval.
    #[must_use]
    pub const fn start(self) -> u64 {
        self.start
    }

    /// Exclusive end of the half-open interval.
    #[must_use]
    pub const fn end(self) -> u64 {
        self.end
    }

    /// Whether two known non-empty ranges overlap.
    #[inline]
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && self.end > other.start
    }
}

const fn fixed_range64(start: u32, end: u32) -> NonEmptyRange64 {
    assert!(start < end);
    NonEmptyRange64 {
        start: widen_u32(start),
        end: widen_u32(end),
    }
}

/// Half-open interval overlap check for `u32` address ranges.
///
/// Empty or reversed ranges (`start >= end`) never overlap any range.
#[inline]
#[must_use]
pub const fn overlaps_u32(a_start: u32, a_end: u32, b_start: u32, b_end: u32) -> bool {
    match (
        NonEmptyRange32::try_new(a_start, a_end),
        NonEmptyRange32::try_new(b_start, b_end),
    ) {
        (Some(a), Some(b)) => a.overlaps(b),
        (None, _) | (_, None) => false,
    }
}

/// Half-open interval overlap check for `u64` address ranges.
///
/// Empty or reversed ranges (`start >= end`) never overlap any range.
#[inline]
#[must_use]
pub const fn overlaps_u64(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    match (
        NonEmptyRange64::try_new(a_start, a_end),
        NonEmptyRange64::try_new(b_start, b_end),
    ) {
        (Some(a), Some(b)) => a.overlaps(b),
        (None, _) | (_, None) => false,
    }
}

/// Coarse region classification for `HK32F030MF4P6` address ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryArea {
    /// Ordinary 16 KiB main flash (`0x0800_0000..0x0800_4000`).
    MainFlash,
    /// Option Bytes (`0x1FFF_F800..0x1FFF_F818`). Checked before `SystemMemory`.
    OptionBytes,
    /// Factory bootloader ROM (`0x1FFF_E000..0x2000_0000`, excluding Option Bytes).
    SystemMemory,
    /// On-chip EEPROM (`0x0C00_0000..0x0C00_01C0`).
    Eeprom,
    /// Memory-mapped peripheral register space (`>= 0x4000_0000`).
    Peripherals,
    /// Any other address range outside ordinary main flash (including SRAM).
    OutsideFlash,
}

impl MemoryArea {
    /// Plain-English description with address bounds for diagnostics.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::MainFlash => "HK32 main flash (0x08000000..0x08004000)",
            Self::OptionBytes => "HK32 Option Bytes (0x1ffff800..0x1ffff818)",
            Self::SystemMemory => "System Memory (0x1fffe000..0x20000000)",
            Self::Eeprom => "EEPROM (0x0c000000..0x0c0001c0)",
            Self::Peripherals => "peripheral space (>= 0x40000000)",
            Self::OutsideFlash => "outside HK32 main flash (0x08000000..0x08004000)",
        }
    }
}

impl fmt::Display for MemoryArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.description())
    }
}

#[inline]
const fn widen_u32(value: u32) -> u64 {
    let [b0, b1, b2, b3] = value.to_le_bytes();
    u64::from_le_bytes([b0, b1, b2, b3, 0, 0, 0, 0])
}

/// Classify a half-open `start..end` address range against the `HK32F030MF4P6` memory map.
///
/// Empty or reversed ranges (`start >= end`) fail closed as [`MemoryArea::OutsideFlash`].
#[must_use]
pub const fn classify_range(start: u64, end: u64) -> MemoryArea {
    let Some(range) = NonEmptyRange64::try_new(start, end) else {
        return MemoryArea::OutsideFlash;
    };
    if range.overlaps(fixed_range64(OPT_BYTES_BASE, OPT_BYTES_WORD_END)) {
        return MemoryArea::OptionBytes;
    }
    if range.overlaps(fixed_range64(SYSTEM_MEM_START, SYSTEM_MEM_END)) {
        return MemoryArea::SystemMemory;
    }
    if range.overlaps(fixed_range64(EEPROM_START, EEPROM_END)) {
        return MemoryArea::Eeprom;
    }
    if range.end() > widen_u32(PERIPH_START) {
        return MemoryArea::Peripherals;
    }
    if range.start() >= widen_u32(FLASH_BASE) && range.end() <= widen_u32(FLASH_END) {
        return MemoryArea::MainFlash;
    }
    MemoryArea::OutsideFlash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eeprom_regions_are_bounded_even_for_empty_or_overflowing_lengths() {
        assert_eq!(
            EepromRegion::<EEPROM_SIZE>::try_new(0).unwrap().range(),
            0..EEPROM_SIZE
        );
        assert_eq!(
            EepromRegion::<1>::try_new(EEPROM_SIZE - 1).unwrap().range(),
            EEPROM_SIZE - 1..EEPROM_SIZE
        );
        assert!(EepromRegion::<0>::try_new(EEPROM_SIZE).is_some());
        assert!(EepromRegion::<0>::try_new(EEPROM_SIZE + 1).is_none());
        assert!(EepromRegion::<1>::try_new(EEPROM_SIZE).is_none());
        assert!(EepromRegion::<{ EEPROM_SIZE + 1 }>::try_new(0).is_none());
        assert!(EepromRegion::<{ usize::MAX }>::try_new(1).is_none());
        assert!(EepromRegion::<16>::try_new(usize::MAX).is_none());
    }

    #[test]
    fn classify_range_enforces_option_bytes_precedence_and_bounds() {
        assert_eq!(
            classify_range(u64::from(FLASH_BASE), u64::from(FLASH_END)),
            MemoryArea::MainFlash
        );
        assert_eq!(
            classify_range(u64::from(OPT_BYTES_BASE), u64::from(OPT_BYTES_WORD_END)),
            MemoryArea::OptionBytes
        );
        // Factory calibration immediately after OB5 is SystemMemory, not OptionBytes.
        assert_eq!(
            classify_range(u64::from(HSI_TRIM_ADDR), u64::from(HSI_TRIM_ADDR + 4)),
            MemoryArea::SystemMemory
        );
        assert_eq!(
            classify_range(u64::from(EEPROM_START), u64::from(EEPROM_END)),
            MemoryArea::Eeprom
        );
        assert_eq!(
            classify_range(u64::from(PERIPH_START), u64::from(PERIPH_START + 4)),
            MemoryArea::Peripherals
        );
        assert_eq!(
            classify_range(u64::from(SRAM_BASE), u64::from(SRAM_END)),
            MemoryArea::OutsideFlash
        );
    }

    #[test]
    fn half_open_overlaps_treat_touching_endpoints_as_disjoint() {
        assert!(!overlaps_u32(0, 4, 4, 8));
        assert!(overlaps_u32(0, 5, 4, 8));
        assert!(!overlaps_u64(0, 4, 4, 8));
        assert!(overlaps_u64(3, 5, 4, 8));
    }

    #[test]
    fn empty_and_reversed_ranges_fail_closed() {
        assert!(!overlaps_u32(5, 5, 0, 20));
        assert!(!overlaps_u32(10, 5, 0, 20));
        assert!(!overlaps_u32(0, 20, 5, 5));
        assert!(!overlaps_u32(0, 20, 10, 5));
        assert!(!overlaps_u64(5, 5, 0, 20));
        assert!(!overlaps_u64(10, 5, 0, 20));
        assert!(!overlaps_u64(0, 20, 5, 5));
        assert!(!overlaps_u64(0, 20, 10, 5));

        for addr in [
            FLASH_BASE,
            FLASH_BASE + 128,
            OPT_BYTES_BASE,
            SYSTEM_MEM_START,
            EEPROM_START,
            PERIPH_START,
            SRAM_BASE,
        ] {
            let a = u64::from(addr);
            assert_eq!(classify_range(a, a), MemoryArea::OutsideFlash);
            assert_eq!(classify_range(a + 16, a), MemoryArea::OutsideFlash);
        }
        assert_eq!(classify_range(u64::MAX, u64::MAX), MemoryArea::OutsideFlash);
        assert_eq!(classify_range(u64::MAX, 0), MemoryArea::OutsideFlash);
    }

    #[test]
    fn main_flash_page_checks_alignment_bounds_and_overflow() {
        assert_eq!(core::mem::size_of::<Option<MainFlashPage>>(), 4);
        let page_size = u32::try_from(PAGE_SIZE).unwrap();
        let page_count = u32::try_from(FLASH_SIZE / PAGE_SIZE).unwrap();
        for idx in 0..page_count {
            let addr = FLASH_BASE + idx * page_size;
            assert_eq!(
                MainFlashPage::try_new(addr).map(MainFlashPage::address),
                Some(addr)
            );
        }
        for idx in 0..MAIN_FLASH_PAGES_U8 {
            let expected = FLASH_BASE + u32::from(idx) * PAGE_SIZE_U32;
            assert_eq!(
                MainFlashPage::from_index(idx).map(MainFlashPage::address),
                Some(expected)
            );
        }
        for idx in MAIN_FLASH_PAGES_U8..=u8::MAX {
            assert_eq!(MainFlashPage::from_index(idx), None);
        }

        // Just before and after main flash.
        assert_eq!(MainFlashPage::try_new(FLASH_BASE - page_size), None);
        assert_eq!(MainFlashPage::try_new(FLASH_END), None);
        assert_eq!(MainFlashPage::try_new(FLASH_END - page_size / 2), None);
        assert_eq!(MainFlashPage::try_new(0), None);
        assert_eq!(MainFlashPage::try_new(SRAM_BASE), None);
        assert_eq!(MainFlashPage::try_new(OPT_BYTES_BASE), None);

        // Misaligned addresses inside main flash.
        for offset in [1, 2, 4, 63, 64, 127] {
            assert_eq!(MainFlashPage::try_new(FLASH_BASE + offset), None);
            assert_eq!(MainFlashPage::try_new(FLASH_END - page_size + offset), None);
        }

        // Arithmetic overflow near u32::MAX (both aligned and unaligned).
        assert_eq!(MainFlashPage::try_new(u32::MAX), None);
        assert_eq!(MainFlashPage::try_new(u32::MAX - page_size + 1), None);
        assert_eq!(MainFlashPage::try_new(0xffff_ff80), None);
    }

    #[test]
    fn main_flash_page_range_validates_bounds_and_iterates() {
        assert_eq!(core::mem::size_of::<MainFlashPageRange>(), 8);
        assert_eq!(MainFlashPageRange::from_indices(16, 2), None);
        assert_eq!(MainFlashPageRange::from_indices(0, 129), None);
        assert_eq!(MainFlashPageRange::from_indices(129, 129), None);
        assert_eq!(MainFlashPageRange::from_indices(128, 129), None);
        assert_eq!(MainFlashPageRange::from_indices(u8::MAX, u8::MAX), None);

        let empty_start = MainFlashPageRange::from_indices(0, 0).unwrap();
        assert!(empty_start.is_empty());
        assert_eq!(empty_start.len(), 0);
        assert_eq!(empty_start.first(), None);
        assert_eq!(empty_start.split_first(), None);
        assert_eq!(empty_start.split_last(), None);
        assert_eq!(empty_start.into_iter().next(), None);
        assert_eq!(empty_start.into_iter().next_back(), None);

        let empty_end = MainFlashPageRange::from_indices(128, 128).unwrap();
        assert!(empty_end.is_empty());
        assert_eq!(empty_end.len(), 0);
        assert_eq!(empty_end.into_iter().next(), None);

        let single = MainFlashPageRange::from_indices(2, 3).unwrap();
        assert_eq!(single.len(), 1);
        assert!(!single.is_empty());
        let (head, tail) = single.split_first().unwrap();
        assert_eq!(head, MainFlashPage::from_index(2).unwrap());
        assert!(tail.is_empty());
        let (last, prefix) = single.split_last().unwrap();
        assert_eq!(last, head);
        assert!(prefix.is_empty());

        let slot_a = MainFlashPageRange::from_indices(2, 16).unwrap();
        assert_eq!(slot_a.len(), 14);
        assert_eq!(slot_a.first(), MainFlashPage::from_index(2));
        let mut iter = slot_a.into_iter();
        assert_eq!(iter.len(), 14);
        assert_eq!(iter.size_hint(), (14, Some(14)));
        for idx in 2u8..16 {
            assert_eq!(iter.next(), MainFlashPage::from_index(idx));
        }
        assert_eq!(iter.next(), None);
        assert_eq!(iter.next(), None);

        let mut rev = slot_a.into_iter().rev();
        for idx in (2u8..16).rev() {
            assert_eq!(rev.next(), MainFlashPage::from_index(idx));
        }
        assert_eq!(rev.next(), None);

        let full = MainFlashPageRange::from_indices(0, MAIN_FLASH_PAGES_U8).unwrap();
        assert_eq!(full.len(), 128);
        assert_eq!(full.into_iter().count(), 128);
        assert_eq!(
            full.into_iter().next_back(),
            MainFlashPage::from_index(MAIN_FLASH_PAGES_U8 - 1)
        );
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
