use super::*;
use crate::chip::{
    EEPROM_END, EEPROM_START, FLASH_BASE, FLASH_END, OPT_BYTES_BASE, OPT_BYTES_WORD_END,
    PERIPH_START, SRAM_BASE, SRAM_END, SYSTEM_MEM_START,
};
use crate::firmware::update::{create_bundle, package_app, seal_bootloader, validate_bundle};
use lcm_protocol::update::{
    APP_BODY_SIZE, APP_CODE_OFFSET, APP_MARKER, APP_SLOT_SIZE, BL_BASE, BL_HEADER_LEN, BL_SIZE,
    BL_SLOT_A_MAGIC, BOOTLOADER_PAGES_U8, BOOTLOADER_SIZE, BlHeader, ImageVersion, SHIM_BASE,
    SHIM_MARKER, SHIM_SIZE, verify_app,
};
use proptest::prelude::*;

fn hex_record_case(addr: u16, rec_type: u8, data: &[u8], lowercase: bool) -> String {
    let mut bytes = vec![u8::try_from(data.len()).unwrap()];
    bytes.extend_from_slice(&addr.to_be_bytes());
    bytes.push(rec_type);
    bytes.extend_from_slice(data);
    let sum = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    bytes.push(sum.wrapping_neg());
    let encoded = if lowercase {
        hex::encode(&bytes)
    } else {
        hex::encode_upper(&bytes)
    };
    format!(":{encoded}")
}

const SHIM_CODE_OFFSET: usize = hk32f030m::SHIM_VECTORS_LEN + 8;

fn safe_shim_image(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    out[..4].copy_from_slice(&hk32f030m::INITIAL_MSP.to_le_bytes());
    let entry = SHIM_BASE + u32::try_from(SHIM_CODE_OFFSET).unwrap() + 1;
    for vector in out[4..hk32f030m::SHIM_VECTORS_LEN].as_chunks_mut::<4>().0 {
        vector.copy_from_slice(&entry.to_le_bytes());
    }
    out[hk32f030m::SHIM_VECTORS_LEN..SHIM_CODE_OFFSET].copy_from_slice(SHIM_MARKER);
    let mut pos = SHIM_CODE_OFFSET;
    while pos + 2 < len {
        out[pos..pos + 2].copy_from_slice(&0x46c0u16.to_le_bytes());
        pos += 2;
    }
    if len >= SHIM_CODE_OFFSET + 2 {
        out[len - 2..len].copy_from_slice(&0xe7feu16.to_le_bytes());
    }
    out
}

fn safe_bl_image(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let hdr = BlHeader {
        magic: *BL_SLOT_A_MAGIC,
        entry_pc: BL_BASE + u32::try_from(BL_HEADER_LEN).unwrap() + 1,
        body_len: 0,
        bl_version: 1,
        app_start_page: BOOTLOADER_PAGES_U8,
        fnv32: 0,
    };
    out[..BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    let mut pos = BL_HEADER_LEN;
    while pos + 2 < len {
        out[pos..pos + 2].copy_from_slice(&0x46c0u16.to_le_bytes());
        pos += 2;
    }
    if len >= BL_HEADER_LEN + 2 {
        out[len - 2..len].copy_from_slice(&0xe7feu16.to_le_bytes());
    }
    seal_bootloader(&mut out).unwrap();
    out
}

fn safe_app_image(len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    out[..APP_CODE_OFFSET].copy_from_slice(APP_MARKER);
    let mut pos = APP_CODE_OFFSET;
    while pos + 2 < len {
        out[pos..pos + 2].copy_from_slice(&0x46c0u16.to_le_bytes());
        pos += 2;
    }
    if len >= APP_CODE_OFFSET + 2 {
        out[len - 2..len].copy_from_slice(&0xe7feu16.to_le_bytes());
    }
    out
}

fn boundary_u32_addr() -> impl Strategy<Value = u32> {
    let anchors: Vec<u32> = vec![
        0,
        FLASH_BASE,
        FLASH_END,
        EEPROM_START,
        EEPROM_END,
        SYSTEM_MEM_START,
        OPT_BYTES_BASE,
        OPT_BYTES_WORD_END,
        SRAM_BASE,
        SRAM_END,
        PERIPH_START,
    ];
    prop_oneof![
        4 => (prop::sample::select(anchors), -16i32..=16i32)
            .prop_map(|(a, d)| a.saturating_add_signed(d)),
        1 => any::<u32>(),
    ]
}

fn disjoint_chunks_strategy() -> impl Strategy<Value = Vec<(usize, Vec<u8>)>> {
    // Generate 1..=8 non-overlapping chunks inside 0..FLASH_SIZE by walking forward.
    proptest::collection::vec((0usize..512, 1usize..=32, any::<u8>()), 1..=8).prop_map(|steps| {
        let mut cursor = 0usize;
        let mut chunks = Vec::new();
        for (gap, len, seed) in steps {
            let Some(start) = cursor.checked_add(gap) else {
                break;
            };
            if start >= FLASH_SIZE {
                break;
            }
            let take = len.min(FLASH_SIZE - start);
            let data: Vec<u8> = (0..take)
                .map(|i| seed.wrapping_add((i as u8).wrapping_mul(31)))
                .collect();
            chunks.push((start, data));
            cursor = start + take;
        }
        if chunks.is_empty() {
            chunks.push((0, vec![0x42]));
        }
        chunks
    })
}

proptest! {
    #[test]
    fn load_raw_bin_accepts_exact_bounds_and_pads_ff(
        len in prop_oneof![
            2 => prop::sample::select(vec![1usize, 8, 127, 128, FLASH_SIZE - 1, FLASH_SIZE]),
            3 => 1usize..=FLASH_SIZE,
        ],
        fill in any::<u8>(),
    ) {
        let raw: Vec<u8> = (0..len)
            .map(|i| fill.wrapping_add(i as u8))
            .collect();
        let loaded = load_raw_bin(&raw).unwrap();
        prop_assert_eq!(loaded.used_len, len);
        prop_assert_eq!(&loaded.bytes[..len], raw.as_slice());
        prop_assert!(loaded.bytes[len..].iter().all(|&b| b == 0xff));
    }

    #[test]
    fn load_raw_bin_rejects_empty_and_oversized(
        extra in 1usize..=128,
    ) {
        prop_assert!(load_raw_bin(&[]).is_err());
        let big = vec![0xaa; FLASH_SIZE + extra];
        prop_assert!(load_raw_bin(&big).is_err());
    }

    #[test]
    fn parse_intel_hex_roundtrips_arbitrary_sparse_shuffled_chunks(
        chunks in disjoint_chunks_strategy(),
        shuffle_seed in any::<usize>(),
        lowercase in any::<bool>(),
        crlf in any::<bool>(),
        include_blank in any::<bool>(),
        include_empty_data in any::<bool>(),
        start_addr in proptest::option::of((FLASH_BASE..FLASH_END - 1).prop_map(|a| a | 1)),
    ) {
        let mut expected = [0xffu8; FLASH_SIZE];
        let mut expected_max_end = 0usize;
        for (start, data) in &chunks {
            expected[*start..*start + data.len()].copy_from_slice(data);
            expected_max_end = expected_max_end.max(*start + data.len());
        }

        // Deterministic rotation/interleave to exercise out-of-order Intel HEX records.
        let mut ordered = chunks.clone();
        if ordered.len() > 1 {
            let rot = shuffle_seed % ordered.len();
            ordered.rotate_left(rot);
        }

        let mut lines = vec![hex_record_case(0, 0x04, &((FLASH_BASE >> 16) as u16).to_be_bytes(), lowercase)];
        if include_empty_data {
            lines.push(hex_record_case(0x0000, 0x00, &[], lowercase));
        }
        for (start, data) in ordered {
            if include_blank {
                lines.push(String::new());
            }
            lines.push(hex_record_case(start as u16, 0x00, &data, lowercase));
        }
        if let Some(entry) = start_addr {
            lines.push(hex_record_case(0, 0x05, &entry.to_be_bytes(), lowercase));
        }
        lines.push(hex_record_case(0, 0x01, &[], lowercase));

        let sep = if crlf { "\r\n" } else { "\n" };
        let doc = lines.join(sep);
        let loaded = parse_intel_hex(&doc).unwrap();
        prop_assert_eq!(loaded.used_len, expected_max_end);
        prop_assert_eq!(&loaded.bytes[..], &expected[..]);
    }

    #[test]
    fn parse_intel_hex_rejects_out_of_flash_and_forbidden_addresses(
        start in boundary_u32_addr(),
        len in 1usize..=32,
    ) {
        let Some(end) = u64::from(start).checked_add(len as u64) else {
            return Ok(());
        };
        let area = crate::chip::classify_range(u64::from(start), end);
        prop_assume!(area != crate::chip::MemoryArea::MainFlash);
        // Keep single data record within one 64 KiB linear bank.
        let low = (start & 0xffff) as usize;
        prop_assume!(low + len <= 0x1_0000);
        let upper = (start >> 16) as u16;
        let data = vec![0x5a; len];
        let doc = [
            hex_record_case(0, 0x04, &upper.to_be_bytes(), false),
            hex_record_case(low as u16, 0x00, &data, false),
            hex_record_case(0, 0x01, &[], false),
        ]
        .join("\n");
        let err = parse_intel_hex(&doc).err().expect("must reject").to_string();
        prop_assert!(err.contains(area.description()), "area={area:?} start={start:#x} len={len} err={err}");
    }

    #[test]
    fn parse_intel_hex_rejects_overlaps_bad_checksum_and_start_segment(
        a_off in 0usize..FLASH_SIZE - 8,
        a_len in 2usize..=8,
        rel_overlap in 0usize..8,
        b_len in 1usize..=8,
        bad_byte_xor in 1u8..=u8::MAX,
        cs in any::<u16>(),
        ip in any::<u16>(),
    ) {
        let upper = (FLASH_BASE >> 16) as u16;
        let b_off = a_off + (rel_overlap % a_len);
        let b_take = b_len.min(FLASH_SIZE - b_off);
        let overlap_doc = [
            hex_record_case(0, 0x04, &upper.to_be_bytes(), false),
            hex_record_case(a_off as u16, 0x00, &vec![1u8; a_len], false),
            hex_record_case(b_off as u16, 0x00, &vec![2u8; b_take], false),
            hex_record_case(0, 0x01, &[], false),
        ]
        .join("\n");
        let err = parse_intel_hex(&overlap_doc).err().expect("must reject").to_string();
        prop_assert!(err.contains("overlapping"), "err={err}");

        // Corrupt checksum of the data record by flipping last hex byte.
        let mut rec = hex_record_case(a_off as u16, 0x00, &[0x11, 0x22], false);
        let mut raw = hex::decode(&rec[1..]).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= bad_byte_xor;
        rec = format!(":{}", hex::encode_upper(&raw));
        let bad_cs_doc = [
            hex_record_case(0, 0x04, &upper.to_be_bytes(), false),
            rec,
            hex_record_case(0, 0x01, &[], false),
        ]
        .join("\n");
        prop_assert!(parse_intel_hex(&bad_cs_doc).is_err());

        // Unsupported 0x03 Start Segment Address record.
        let mut seg = cs.to_be_bytes().to_vec();
        seg.extend_from_slice(&ip.to_be_bytes());
        let seg_doc = [
            hex_record_case(0, 0x03, &seg, false),
            hex_record_case(0, 0x01, &[], false),
        ]
        .join("\n");
        let err = parse_intel_hex(&seg_doc).err().expect("must reject").to_string();
        prop_assert!(err.contains("0x03"), "err={err}");
    }

    #[test]
    fn parse_intel_hex_never_panics_on_arbitrary_text(input in "\\PC{0,128}") {
        let _ = parse_intel_hex(&input);
    }

    #[test]
    fn validate_standalone_vectors_matches_independent_contract(
        sp in prop_oneof![
            2 => (SRAM_BASE..=SRAM_END + 8).prop_map(|v| v & !3),
            1 => SRAM_BASE..=SRAM_END + 8,
            1 => any::<u32>(),
        ],
        reset in prop_oneof![
            2 => (FLASH_BASE..=FLASH_END + 8).prop_map(|v| v | 1),
            1 => FLASH_BASE..=FLASH_END + 8,
            1 => any::<u32>(),
        ],
        trailing in proptest::collection::vec(any::<u8>(), 0..=16),
    ) {
        let mut img = Vec::with_capacity(8 + trailing.len());
        img.extend_from_slice(&sp.to_le_bytes());
        img.extend_from_slice(&reset.to_le_bytes());
        img.extend_from_slice(&trailing);

        let sp_ok = (SRAM_BASE + 4..=SRAM_END).contains(&sp) && sp % 4 == 0;
        let reset_target = reset & !1;
        let reset_offset = reset_target.saturating_sub(FLASH_BASE) as usize;
        let handler_ok = reset_offset + 2 <= img.len()
            && u16::from_le_bytes([img[reset_offset], img[reset_offset + 1]]) != 0xffff
            && (!matches!(u16::from_le_bytes([img[reset_offset], img[reset_offset + 1]]) >> 11, 0b11101..=0b11111)
                || reset_offset + 4 <= img.len());
        let reset_ok = (reset & 1) == 1
            && (FLASH_BASE + 8..FLASH_END).contains(&reset_target)
            && handler_ok;
        let loaded = load_raw_bin(&img).unwrap();
        prop_assert_eq!(validate_standalone_vectors(&loaded).is_ok(), sp_ok && reset_ok);
    }

    #[test]
    fn validate_standalone_vectors_rejects_short_inputs(
        data in proptest::collection::vec(any::<u8>(), 0..8),
    ) {
        prop_assert!(load_raw_bin(&data).is_err() || validate_standalone_vectors(&load_raw_bin(&data).unwrap()).is_err());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn firmware_update_package_and_bundle_roundtrip_and_tamper_detection(
        version_raw in 1u32..=u32::MAX,
        shim_len in prop_oneof![
            2 => prop::sample::select(vec![SHIM_CODE_OFFSET + 2, SHIM_CODE_OFFSET + 4, SHIM_SIZE]),
            2 => SHIM_CODE_OFFSET + 2..=SHIM_SIZE,
        ],
        loader_len in prop_oneof![
            2 => prop::sample::select(vec![BL_HEADER_LEN + 2, BL_HEADER_LEN + 4, BL_SIZE]),
            2 => BL_HEADER_LEN + 2..=BL_SIZE,
        ],
        app_len in prop_oneof![
            2 => prop::sample::select(vec![APP_CODE_OFFSET + 2, APP_CODE_OFFSET + 4, APP_BODY_SIZE]),
            2 => APP_CODE_OFFSET + 2..=(APP_CODE_OFFSET + 512),
        ],
        tamper_slot_idx in prop_oneof![
            0..APP_BODY_SIZE,
            APP_BODY_SIZE..(APP_BODY_SIZE + 24),
            (APP_BODY_SIZE + hk32f030m::PAGE_SIZE - 2)..APP_SLOT_SIZE,
        ],
        tamper_loader_idx in 0usize..BL_HEADER_LEN,
        tamper_bit in 0u8..8,
    ) {
        let version = ImageVersion::try_new(version_raw).unwrap();
        let shim = safe_shim_image(shim_len);
        let loader = safe_bl_image(loader_len);
        let app = safe_app_image(app_len);

        let slot = package_app(version, &app).unwrap();
        prop_assert_eq!(slot.len(), APP_SLOT_SIZE);
        prop_assert_eq!(verify_app(&slot), Some(version));

        let bundle = create_bundle(&shim, &loader, version, &app).unwrap();
        prop_assert_eq!(bundle.len(), FLASH_SIZE);
        prop_assert_eq!(validate_bundle(&bundle).unwrap(), version);

        // Flipping any bit in the app slot (body or manifest) must fail validation.
        let mut bad_app = bundle.clone();
        bad_app[BOOTLOADER_SIZE + tamper_slot_idx] ^= 1u8 << tamper_bit;
        prop_assert!(validate_bundle(&bad_app).is_err());

        // Flipping any bit in the FWBL header must fail CRC-16 validation.
        let mut bad_loader = bundle;
        bad_loader[SHIM_SIZE + tamper_loader_idx] ^= 1u8 << tamper_bit;
        prop_assert!(
            validate_bundle(&bad_loader).is_err(),
            "tamper_loader_idx={} tamper_bit={} loader_len={}",
            tamper_loader_idx,
            tamper_bit,
            loader_len
        );
    }
}
