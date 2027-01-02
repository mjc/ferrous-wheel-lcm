use super::*;
use crate::chip::protection::complement_byte;
use proptest::prelude::*;

fn boundary_addr() -> impl Strategy<Value = u64> {
    let anchors: Vec<u64> = vec![
        0,
        u64::from(FLASH_BASE),
        u64::from(FLASH_END),
        u64::from(EEPROM_START),
        u64::from(EEPROM_END),
        u64::from(SYSTEM_MEM_START),
        u64::from(OPT_BYTES_BASE),
        u64::from(OPT_BYTES_WORD_END),
        u64::from(OPT_BYTES_END),
        u64::from(SYSTEM_MEM_END),
        u64::from(SRAM_BASE),
        u64::from(SRAM_END),
        u64::from(PERIPH_START),
        u64::from(u32::MAX),
        u64::MAX,
    ];
    prop_oneof![
        4 => (prop::sample::select(anchors), -64i64..=64i64)
            .prop_map(|(base, delta)| base.saturating_add_signed(delta)),
        1 => any::<u64>(),
    ]
}

fn model_classify_range(start: u64, end: u64) -> MemoryArea {
    if start >= end {
        return MemoryArea::OutsideFlash;
    }
    let hits = |lo: u32, hi: u32| start < u64::from(hi) && end > u64::from(lo);
    if hits(OPT_BYTES_BASE, OPT_BYTES_WORD_END) {
        MemoryArea::OptionBytes
    } else if hits(SYSTEM_MEM_START, SYSTEM_MEM_END) {
        MemoryArea::SystemMemory
    } else if hits(EEPROM_START, EEPROM_END) {
        MemoryArea::Eeprom
    } else if end > u64::from(PERIPH_START) {
        MemoryArea::Peripherals
    } else if start >= u64::from(FLASH_BASE) && end <= u64::from(FLASH_END) {
        MemoryArea::MainFlash
    } else {
        MemoryArea::OutsideFlash
    }
}

fn option_byte_word(lo: u8, lo_ok: bool, hi: u8, hi_ok: bool) -> u32 {
    let lo_inv = if lo_ok { !lo } else { lo };
    let hi_inv = if hi_ok { !hi } else { hi };
    u32::from_le_bytes([lo, lo_inv, hi, hi_inv])
}

fn option_bytes_strategy() -> impl Strategy<Value = OptionBytes> {
    let obr = prop_oneof![
        1 => Just(0u32),
        1 => Just(OBR_OPTERR),
        1 => Just(OBR_RDPRT1),
        1 => Just(OBR_RDPRT2),
        1 => Just(OBR_RDPRT1 | OBR_RDPRT2),
        1 => Just(OBR_RDPRT1 | OBR_OPTERR),
        2 => any::<u32>(),
    ];
    let ob0 = prop_oneof![
        2 => (any::<u8>(), any::<bool>()).prop_map(|(user, ok)| {
            option_byte_word(0xaa, true, user, ok)
        }),
        1 => Just(0x00ff_33ccu32),
        1 => Just(0x00ff_ffffu32),
        2 => any::<u32>(),
    ];
    let ob1 = prop_oneof![
        1 => (any::<u8>(), any::<bool>(), any::<u8>(), any::<bool>())
            .prop_map(|(d0, ok0, d1, ok1)| option_byte_word(d0, ok0, d1, ok1)),
        1 => any::<u32>(),
    ];
    let wrp_word = prop_oneof![
        1 => Just(0x00ff_00ffu32),
        1 => Just(0x00ff_1fe0u32),
        1 => (any::<u8>(), any::<bool>(), any::<u8>(), any::<bool>())
            .prop_map(|(w0, ok0, w1, ok1)| option_byte_word(w0, ok0, w1, ok1)),
        1 => any::<u32>(),
    ];
    let ob4 = prop_oneof![
        1 => (0u32..=0x0fff).prop_map(|rl| (0x5b1eu32 << 16) | rl),
        1 => any::<u32>(),
    ];
    let ob5 = prop_oneof![
        1 => Just((0x12deu32 << 16) | 0x369cu32),
        1 => any::<u32>(),
    ];
    (obr, ob0, ob1, wrp_word.clone(), wrp_word, ob4, ob5).prop_map(
        |(obr, ob0, ob1, ob2, ob3, ob4, ob5)| OptionBytes {
            obr,
            words: [ob0, ob1, ob2, ob3, ob4, ob5],
        },
    )
}

fn wrp_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        1 => Just(u32::MAX),
        1 => Just(LOADER_PROTECTED),
        1 => Just(0u32),
        1 => (0u32..32).prop_map(|bit| u32::MAX ^ (1u32 << bit)),
        1 => (0u32..32).prop_map(|bit| LOADER_PROTECTED ^ (1u32 << bit)),
        3 => any::<u32>(),
    ]
}

proptest! {
    #[test]
    fn classify_range_matches_independent_priority_model(
        start in boundary_addr(),
        end in boundary_addr(),
    ) {
        prop_assert_eq!(classify_range(start, end), model_classify_range(start, end));
    }

    #[test]
    fn overlaps_u32_and_u64_satisfy_interval_axioms(
        a_start in any::<u32>(),
        a_end in any::<u32>(),
        b_start in any::<u32>(),
        b_end in any::<u32>(),
    ) {
        let expected = a_start < a_end
            && b_start < b_end
            && a_start.max(b_start) < a_end.min(b_end);
        prop_assert_eq!(overlaps_u32(a_start, a_end, b_start, b_end), expected);
        prop_assert_eq!(
            overlaps_u32(b_start, b_end, a_start, a_end),
            overlaps_u32(a_start, a_end, b_start, b_end)
        );
        prop_assert_eq!(
            overlaps_u64(
                u64::from(a_start),
                u64::from(a_end),
                u64::from(b_start),
                u64::from(b_end),
            ),
            expected
        );
        prop_assert_eq!(overlaps_u32(a_start, a_end, a_start, a_end), a_start < a_end);
    }

    #[test]
    fn overlaps_u64_full_range_matches_intersection_model(
        a_start in boundary_addr(),
        a_end in boundary_addr(),
        b_start in boundary_addr(),
        b_end in boundary_addr(),
    ) {
        let expected = a_start < a_end
            && b_start < b_end
            && a_start.max(b_start) < a_end.min(b_end);
        prop_assert_eq!(overlaps_u64(a_start, a_end, b_start, b_end), expected);
        prop_assert_eq!(
            overlaps_u64(b_start, b_end, a_start, a_end),
            expected
        );
    }

    #[test]
    fn complement_byte_matches_bit_extraction(
        word in any::<u32>(),
        shift in 0u32..=16,
    ) {
        let val = ((word >> shift) & 0xff) as u8;
        let inv = ((word >> (shift + 8)) & 0xff) as u8;
        let byte = complement_byte(word, shift);
        prop_assert_eq!((byte.value, byte.is_valid()), (val, val == !inv));
    }

    #[test]
    fn write_protection_classification_is_exclusive_and_formats_raw_hex(
        raw in wrp_strategy(),
    ) {
        let wp = WriteProtection::from(raw);
        prop_assert_eq!(wp.raw(), raw);
        prop_assert_eq!(wp.is_unprotected(), raw == u32::MAX);
        prop_assert_eq!(wp.is_loader_only(), raw == LOADER_PROTECTED);
        prop_assert!(!(wp.is_unprotected() && wp.is_loader_only()));
        let formatted = wp.to_string();
        let raw_hex = format!("{raw:#010x}");
        prop_assert!(formatted.contains(&raw_hex));
        prop_assert!(formatted.contains(wp.status_text()));
    }

    #[test]
    fn option_bytes_decoders_verify_unlocked_and_summary_match_model(
        ob in option_bytes_strategy(),
    ) {
        let w0 = ob.words[0].to_le_bytes();
        let w1 = ob.words[1].to_le_bytes();
        let w2 = ob.words[2].to_le_bytes();
        let w3 = ob.words[3].to_le_bytes();

        prop_assert_eq!(ob.ob0(), ob.words[0]);
        prop_assert_eq!(ob.ob1(), ob.words[1]);
        prop_assert_eq!(ob.ob2(), ob.words[2]);
        prop_assert_eq!(ob.ob3(), ob.words[3]);
        prop_assert_eq!(ob.ob4(), ob.words[4]);
        prop_assert_eq!(ob.ob5(), ob.words[5]);

        prop_assert_eq!(ob.opterr(), (ob.obr & OBR_OPTERR) != 0);
        prop_assert_eq!(ob.rdprt1(), (ob.obr & OBR_RDPRT1) != 0);
        prop_assert_eq!(ob.rdprt2(), (ob.obr & OBR_RDPRT2) != 0);
        prop_assert_eq!(ob.rdp_halfword(), ob.words[0] & 0xffff);
        prop_assert_eq!(ob.rdp_halfword().to_le_bytes()[0], w0[0]);
        prop_assert_eq!(ob.user_byte(), w0[2]);
        prop_assert_eq!(ob.iwdg_sw(), (w0[2] & 1) != 0);
        prop_assert_eq!(ob.data_bytes(), [w1[0], w1[2]]);
        prop_assert_eq!(ob.wrp_bytes(), [w2[0], w2[2], w3[0], w3[2]]);

        let expected_level = if (ob.obr & OBR_RDPRT2) != 0 {
            "RDP2 (PERMANENTLY LOCKED)"
        } else if (ob.obr & OBR_RDPRT1) != 0 {
            "RDP1 (read-protected)"
        } else {
            "RDP0 (unlocked)"
        };
        prop_assert_eq!(ob.rdp_level().text(), expected_level);

        let expected_unlocked = (ob.obr & (OBR_RDPRT2 | OBR_RDPRT1 | OBR_OPTERR)) == 0
            && (ob.words[0] & 0xffff) == RDP_UNLOCKED_HALFWORD;
        prop_assert_eq!(ob.verify_unlocked().is_ok(), expected_unlocked);

        let summary = ob.to_string();
        prop_assert!(summary.contains(expected_level));
        prop_assert_eq!(summary.contains("[OPTERR:"), (ob.obr & OBR_OPTERR) != 0);
        for (idx, word) in ob.words.iter().enumerate() {
            let addr = OPT_BYTES_BASE + (idx as u32) * 4;
            let line = format!("OB{idx} ({addr:#010x}) = {word:#010x}");
            prop_assert!(summary.contains(&line));
        }
        let note = |ok: bool| if ok { "ok" } else { "COMPLEMENT MISMATCH" };
        let (user, user_ok) = (w0[2], w0[2] == !w0[3]);
        let user_line = format!("USER = {user:#04x} [{}]", note(user_ok));
        prop_assert!(summary.contains(&user_line));
        let (d0, d0_ok) = (w1[0], w1[0] == !w1[1]);
        let (d1, d1_ok) = (w1[2], w1[2] == !w1[3]);
        let data_line = format!(
            "DATA0 = {d0:#04x} [{}], DATA1 = {d1:#04x} [{}]",
            note(d0_ok),
            note(d1_ok)
        );
        prop_assert!(summary.contains(&data_line));
        prop_assert_eq!(
            summary.contains("enabled (custom hardware IWDG reload)"),
            (ob.words[4] >> 16) == 0x5b1e
        );
        prop_assert_eq!(
            summary.contains("LSI follows LSION in Stop/Standby"),
            (ob.words[5] & 0xffff) == 0x369c
        );
        prop_assert_eq!(
            summary.contains("CPU debug clock disabled"),
            (ob.words[5] >> 16) == 0x12de
        );
    }
}
