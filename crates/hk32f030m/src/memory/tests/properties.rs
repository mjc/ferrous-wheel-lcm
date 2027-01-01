extern crate alloc;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;

use proptest::prelude::*;

use super::*;

fn u32_edge() -> impl Strategy<Value = u32> {
    prop_oneof![
        any::<u32>(),
        prop::sample::select(vec![
            0,
            1,
            FLASH_BASE - PAGE_SIZE_U32,
            FLASH_BASE,
            FLASH_BASE + 1,
            FLASH_BASE + PAGE_SIZE_U32,
            FLASH_END - PAGE_SIZE_U32,
            FLASH_END - 1,
            FLASH_END,
            EEPROM_START,
            EEPROM_END,
            SYSTEM_MEM_START,
            OPT_BYTES_BASE,
            OPT_BYTES_WORD_END,
            HSI_TRIM_ADDR,
            SYSTEM_MEM_END,
            SRAM_BASE,
            SRAM_END,
            PERIPH_START,
            0xffff_ff80,
            u32::MAX - 1,
            u32::MAX,
        ]),
    ]
}

fn u64_edge() -> impl Strategy<Value = u64> {
    prop_oneof![
        any::<u64>(),
        u32_edge().prop_map(u64::from),
        prop::sample::select(vec![
            u64::from(OPT_BYTES_BASE) - 1,
            u64::from(OPT_BYTES_WORD_END) + 1,
            u64::from(EEPROM_START) - 1,
            u64::from(EEPROM_END) + 1,
            u64::from(FLASH_BASE) - 1,
            u64::from(FLASH_END) + 1,
            u64::from(PERIPH_START) - 1,
            u64::from(PERIPH_START) + 1,
            u64::MAX - 1,
            u64::MAX,
        ]),
    ]
}

fn model_overlaps_u64(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    a_start < a_end && b_start < b_end && a_start.max(b_start) < a_end.min(b_end)
}

fn model_classify_range(start: u64, end: u64) -> MemoryArea {
    if start >= end {
        return MemoryArea::OutsideFlash;
    }
    if model_overlaps_u64(
        start,
        end,
        u64::from(OPT_BYTES_BASE),
        u64::from(OPT_BYTES_WORD_END),
    ) {
        MemoryArea::OptionBytes
    } else if model_overlaps_u64(
        start,
        end,
        u64::from(SYSTEM_MEM_START),
        u64::from(SYSTEM_MEM_END),
    ) {
        MemoryArea::SystemMemory
    } else if model_overlaps_u64(start, end, u64::from(EEPROM_START), u64::from(EEPROM_END)) {
        MemoryArea::Eeprom
    } else if end > u64::from(PERIPH_START) {
        MemoryArea::Peripherals
    } else if start >= u64::from(FLASH_BASE) && end <= u64::from(FLASH_END) {
        MemoryArea::MainFlash
    } else {
        MemoryArea::OutsideFlash
    }
}

fn check_eeprom_model<const N: usize>(offset: usize) -> Result<(), TestCaseError> {
    let expected = offset
        .checked_add(N)
        .filter(|&end| end <= EEPROM_SIZE)
        .map(|end| offset..end);
    prop_assert_eq!(
        EepromRegion::<N>::try_new(offset).map(EepromRegion::range),
        expected
    );
    Ok(())
}

proptest! {
    #[test]
    fn overlaps_u32_matches_model_and_is_symmetric(
        a_start in u32_edge(),
        a_end in u32_edge(),
        b_start in u32_edge(),
        b_end in u32_edge(),
    ) {
        let expected = a_start < a_end
            && b_start < b_end
            && a_start.max(b_start) < a_end.min(b_end);
        let ab = overlaps_u32(a_start, a_end, b_start, b_end);
        let ba = overlaps_u32(b_start, b_end, a_start, a_end);
        prop_assert_eq!(ab, expected);
        prop_assert_eq!(ab, ba);
    }

    #[test]
    fn overlaps_u64_matches_model_and_is_symmetric(
        a_start in u64_edge(),
        a_end in u64_edge(),
        b_start in u64_edge(),
        b_end in u64_edge(),
    ) {
        let expected = model_overlaps_u64(a_start, a_end, b_start, b_end);
        let ab = overlaps_u64(a_start, a_end, b_start, b_end);
        let ba = overlaps_u64(b_start, b_end, a_start, a_end);
        prop_assert_eq!(ab, expected);
        prop_assert_eq!(ab, ba);
    }

    #[test]
    fn touching_half_open_intervals_never_overlap(
        a in u64_edge(),
        b in u64_edge(),
        c in u64_edge(),
    ) {
        prop_assert!(!overlaps_u64(a, b, b, c));
        prop_assert!(!overlaps_u64(b, c, a, b));
    }

    #[test]
    fn classify_range_matches_precedence_model(
        start in u64_edge(),
        end in u64_edge(),
    ) {
        let actual = classify_range(start, end);
        let expected = model_classify_range(start, end);
        prop_assert_eq!(actual, expected);
        prop_assert_eq!(actual.to_string(), actual.description());

        if start >= end {
            prop_assert_eq!(actual, MemoryArea::OutsideFlash);
        } else if model_overlaps_u64(
            start,
            end,
            u64::from(OPT_BYTES_BASE),
            u64::from(OPT_BYTES_WORD_END),
        ) {
            prop_assert_eq!(actual, MemoryArea::OptionBytes);
        }
    }

    #[test]
    fn main_flash_page_matches_alignment_and_bounds_model(
        addr in u32_edge(),
        idx in any::<u8>(),
    ) {
        let expected_addr = ((FLASH_BASE..=FLASH_END - PAGE_SIZE_U32).contains(&addr)
            && addr.is_multiple_of(PAGE_SIZE_U32))
            .then_some(addr);
        prop_assert_eq!(
            MainFlashPage::try_new(addr).map(MainFlashPage::address),
            expected_addr
        );

        let expected_idx = (idx < MAIN_FLASH_PAGES_U8)
            .then(|| FLASH_BASE + u32::from(idx) * PAGE_SIZE_U32);
        let from_idx = MainFlashPage::from_index(idx);
        prop_assert_eq!(from_idx.map(MainFlashPage::address), expected_idx);
        if let Some(page) = from_idx {
            prop_assert_eq!(MainFlashPage::try_new(page.address()), Some(page));
        }
    }

    #[test]
    fn main_flash_page_range_matches_index_slice_model(
        start in any::<u8>(),
        end in any::<u8>(),
    ) {
        let valid = start <= end && end <= MAIN_FLASH_PAGES_U8;
        let range = MainFlashPageRange::from_indices(start, end);
        prop_assert_eq!(range.is_some(), valid);
        if let Some(range) = range {
            let expected: Vec<MainFlashPage> = (start..end)
                .map(|idx| MainFlashPage::from_index(idx).unwrap())
                .collect();
            prop_assert_eq!(range.len(), expected.len());
            prop_assert_eq!(range.is_empty(), expected.is_empty());
            prop_assert_eq!(range.first(), expected.first().copied());
            let mut iter = range.into_iter();
            prop_assert_eq!(iter.size_hint(), (expected.len(), Some(expected.len())));
            let actual: Vec<MainFlashPage> = iter.by_ref().collect();
            prop_assert_eq!(&actual, &expected);
            prop_assert_eq!(iter.next(), None);
            let actual_rev: Vec<MainFlashPage> = range.into_iter().rev().collect();
            let expected_rev: Vec<MainFlashPage> = expected.into_iter().rev().collect();
            prop_assert_eq!(actual_rev, expected_rev);
            if let Some((head, tail)) = range.split_first() {
                prop_assert_eq!(head, MainFlashPage::from_index(start).unwrap());
                prop_assert_eq!(tail.len(), range.len() - 1);
            } else {
                prop_assert!(range.is_empty());
            }
        }
    }

    #[test]
    fn eeprom_region_matches_checked_addition_model(
        offset in prop_oneof![
            any::<usize>(),
            0..=(EEPROM_SIZE + 8),
            (usize::MAX - 8)..=usize::MAX,
        ],
    ) {
        check_eeprom_model::<0>(offset)?;
        check_eeprom_model::<1>(offset)?;
        check_eeprom_model::<16>(offset)?;
        check_eeprom_model::<EEPROM_SIZE>(offset)?;
        check_eeprom_model::<{ EEPROM_SIZE + 1 }>(offset)?;
        check_eeprom_model::<{ usize::MAX }>(offset)?;
    }
}
