use super::*;
use crate::chip::{FLASH_BASE, SRAM_END};

fn vector_image(reset_offset: usize, handler: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xff; reset_offset + handler.len()];
    bytes[..4].copy_from_slice(&SRAM_END.to_le_bytes());
    bytes[4..8].copy_from_slice(&(FLASH_BASE + reset_offset as u32 + 1).to_le_bytes());
    bytes[reset_offset..].copy_from_slice(handler);
    bytes
}

#[test]
fn standalone_reset_handler_must_be_supplied_and_not_erased() {
    let cases = [
        (
            vec![0x00, 0x08, 0x00, 0x20, 0x09, 0x00, 0x00, 0x08],
            "8-byte vector-only binary",
        ),
        (
            vector_image(8, &[]),
            "handler truncated before its first instruction",
        ),
        (
            vector_image(8, &[0x00, 0xf0]),
            "handler truncated halfway through a 32-bit instruction",
        ),
        (vector_image(8, &[0xff, 0xff]), "handler in erased flash"),
    ];
    for (raw, description) in cases {
        let loaded = load_raw_bin(&raw).unwrap();
        let error = validate_standalone_vectors(&loaded).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("reset handler is not in the image"),
            "{description}: {error:#}"
        );
    }
}

#[test]
fn standalone_handler_may_be_last_instruction_and_hex_may_have_gaps() -> Result<()> {
    let raw = load_raw_bin(&vector_image(8, &[0xfe, 0xe7]))?;
    validate_standalone_vectors(&raw)?;

    let doc = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0, 0x00, &[0x00, 0x08, 0x00, 0x20, 0x09, 0x00, 0x00, 0x08]),
        hex_record(8, 0x00, &[0xfe, 0xe7]),
        hex_record(12, 0x00, &[0x00, 0xbf]),
        hex_record(0, 0x01, &[]),
    ]
    .join("\n");
    let loaded = parse_intel_hex(&doc)?;
    validate_standalone_vectors(&loaded)?;
    Ok(())
}

#[test]
fn hex_reset_handler_gap_is_rejected_even_with_later_data() -> Result<()> {
    let doc = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0, 0x00, &[0x00, 0x08, 0x00, 0x20, 0x09, 0x00, 0x00, 0x08]),
        hex_record(12, 0x00, &[0xfe, 0xe7]),
        hex_record(0, 0x01, &[]),
    ]
    .join("\n");
    let loaded = parse_intel_hex(&doc)?;
    let error = validate_standalone_vectors(&loaded).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("reset handler is not in the image")
    );
    Ok(())
}

fn hex_record(addr: u16, rec_type: u8, data: &[u8]) -> String {
    let mut bytes = vec![u8::try_from(data.len()).unwrap()];
    bytes.extend_from_slice(&addr.to_be_bytes());
    bytes.push(rec_type);
    bytes.extend_from_slice(data);
    let sum = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    bytes.push(sum.wrapping_neg());
    format!(":{}", hex::encode_upper(&bytes))
}

#[test]
fn parses_main_flash_intel_hex_and_pads_rest_with_ff() -> Result<()> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&SRAM_END.to_le_bytes());
    payload.extend_from_slice(&(FLASH_BASE + 9).to_le_bytes());
    payload.extend_from_slice(&[0xfe, 0xe7]);
    let doc = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0, 0x00, &payload),
        hex_record(0, 0x01, &[]),
    ]
    .join("\n");
    let loaded = parse_intel_hex(&doc)?;
    assert_eq!(loaded.used_len, payload.len());
    assert_eq!(&loaded.bytes[..payload.len()], payload.as_slice());
    assert!(loaded.bytes[payload.len()..].iter().all(|&b| b == 0xff));
    validate_standalone_vectors(&loaded)?;
    Ok(())
}

#[test]
fn rejects_option_bytes_system_memory_eeprom_and_peripherals_in_hex() {
    for (upper, addr, expected) in [
        (0x1fffu16, 0xf800u16, "Option Bytes"),
        (0x1fffu16, 0xe000u16, "System Memory"),
        (0x0c00u16, 0x0000u16, "EEPROM"),
        (0x4002u16, 0x2008u16, "peripheral"),
        (0x0800u16, 0x4000u16, "outside HK32 main flash"),
    ] {
        let doc = [
            hex_record(0, 0x04, &upper.to_be_bytes()),
            hex_record(addr, 0x00, &[0xaa, 0x55]),
            hex_record(0, 0x01, &[]),
        ]
        .join("\n");
        let err = parse_intel_hex(&doc).err().expect("must reject");
        assert!(
            err.to_string().contains(expected),
            "expected {expected:?} in {err:#}"
        );
    }
}

#[test]
fn rejects_overlapping_bytes_missing_eof_and_record_after_eof() {
    let overlap = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0x0000, 0x00, &[0x01, 0x02]),
        hex_record(0x0001, 0x00, &[0x03, 0x04]),
        hex_record(0, 0x01, &[]),
    ]
    .join("\n");
    assert!(
        parse_intel_hex(&overlap)
            .err()
            .unwrap()
            .to_string()
            .contains("overlapping")
    );

    let missing_eof = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0x0000, 0x00, &[0x01, 0x02]),
    ]
    .join("\n");
    assert!(
        parse_intel_hex(&missing_eof)
            .err()
            .unwrap()
            .to_string()
            .contains("EOF")
    );

    let after_eof = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0, 0x01, &[]),
        hex_record(0x0000, 0x00, &[0x01]),
    ]
    .join("\n");
    assert!(
        parse_intel_hex(&after_eof)
            .err()
            .unwrap()
            .to_string()
            .contains("after EOF")
    );
}

#[test]
fn validate_bundle_accepts_bootloader_ending_in_0xff_and_odd_shim_tail() -> Result<()> {
    let mut shim = update::test_shim_image(80);
    shim[78] = 0x00;
    shim[79] = 0xff;
    // Point one vector at offset 78 so an unrounded 79-byte trim fails `validate_role_vectors`.
    let tail_entry = lcm_protocol::update::SHIM_BASE + 78 + 1;
    shim[8..12].copy_from_slice(&tail_entry.to_le_bytes());
    let mut bl = update::test_bl_image(64);
    bl[63] = 0xff;
    update::seal_bootloader(&mut bl)?;
    let app = update::test_app_image(64);
    let version = lcm_protocol::update::ImageVersion::try_new(7).unwrap();
    let bundle = update::create_bundle(&shim, &bl, version, &app)?;
    assert_eq!(update::validate_bundle(&bundle)?, version);
    Ok(())
}

#[test]
fn validate_shim_and_bundle_reject_vector_targets_before_code_start() -> Result<()> {
    let bl = update::test_bl_image(64);
    let app = update::test_app_image(64);
    let version = lcm_protocol::update::ImageVersion::try_new(7).unwrap();
    let code_start = lcm_protocol::update::SHIM_BASE
        + u32::try_from(hk32f030m::SHIM_VECTORS_LEN + update::MARKER_LEN)?;

    // Exact lower bound (offset 72) is accepted by shim validation and bundle creation/validation.
    let mut at_start = update::test_shim_image(80);
    at_start[4..8].copy_from_slice(&(code_start | 1).to_le_bytes());
    update::validate_shim(&at_start)?;
    let valid_bundle = update::create_bundle(&at_start, &bl, version, &app)?;
    assert_eq!(update::validate_bundle(&valid_bundle)?, version);

    // Targets in the vector table or marker (offsets 24..72) must be rejected for any vector slot.
    for (slot_offset, bad_offset) in [
        (4usize, 24u32),
        (4, 60),
        (4, 64),
        (4, 65),
        (4, 70),
        (4, 71),
        (8, 65),
    ] {
        let mut bad_shim = update::test_shim_image(80);
        let bad_entry = (lcm_protocol::update::SHIM_BASE + bad_offset) | 1;
        bad_shim[slot_offset..slot_offset + 4].copy_from_slice(&bad_entry.to_le_bytes());
        assert!(
            update::validate_shim(&bad_shim).is_err(),
            "slot {slot_offset} offset {bad_offset} must be rejected by validate_shim"
        );
        assert!(
            update::create_bundle(&bad_shim, &bl, version, &app).is_err(),
            "slot {slot_offset} offset {bad_offset} must be rejected by create_bundle"
        );
        let mut bad_bundle = valid_bundle.clone();
        bad_bundle[..bad_shim.len()].copy_from_slice(&bad_shim);
        assert!(
            update::validate_bundle(&bad_bundle).is_err(),
            "slot {slot_offset} offset {bad_offset} must be rejected by validate_bundle"
        );
    }
    Ok(())
}

#[test]
fn bundle_supports_fwb2_updater_with_standalone_policy_and_keeps_app_restricted() -> Result<()> {
    use crate::chip::{FLASH_CTRL_BASE, GPIOB_BASE, GPIOC_BASE, OPT_BYTES_BASE};
    use lcm_protocol::update::{
        APP_BASE, APP_CODE_OFFSET, APP_MARKER, BL_HEADER_LEN, BL_VERSION_CURRENT,
        BOOTLOADER_PAGES_U8, BOOTLOADER_SIZE, BlHeader, SLOT_B_BASE, StagedUpdater,
    };

    let build_fwb2 = |insns: &[u16], pool: &[u32]| {
        let mut out = Vec::new();
        let hdr = BlHeader {
            magic: *StagedUpdater::MAGIC,
            entry_pc: SLOT_B_BASE + u32::try_from(BL_HEADER_LEN).unwrap() + 1,
            body_len: 0,
            bl_version: BL_VERSION_CURRENT,
            app_start_page: BOOTLOADER_PAGES_U8,
            fnv32: 0,
        };
        out.extend_from_slice(&hdr.encode());
        for &hw in insns {
            out.extend_from_slice(&hw.to_le_bytes());
        }
        while !out.len().is_multiple_of(4) {
            out.extend_from_slice(&0x46c0u16.to_le_bytes());
        }
        for &word in pool {
            out.extend_from_slice(&word.to_le_bytes());
        }
        StagedUpdater::seal(&mut out).expect("seal FWB2 fixture");
        out
    };

    let build_pvapp = |insns: &[u16], pool: &[u32]| {
        let mut out = Vec::from(*APP_MARKER);
        for &hw in insns {
            out.extend_from_slice(&hw.to_le_bytes());
        }
        while !out.len().is_multiple_of(4) {
            out.extend_from_slice(&0x46c0u16.to_le_bytes());
        }
        for &word in pool {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    };

    let pack_raw_bundle = |shim: &[u8],
                           bl: &[u8],
                           version: lcm_protocol::update::ImageVersion,
                           body: &[u8],
                           entry| {
        let mut image = vec![0xffu8; crate::chip::FLASH_SIZE];
        image[..shim.len()].copy_from_slice(shim);
        let bl_off = usize::try_from(lcm_protocol::update::BL_BASE - FLASH_BASE).unwrap();
        image[bl_off..bl_off + bl.len()].copy_from_slice(bl);
        let slot = lcm_protocol::update::package_app_with_entry(version, body, entry).unwrap();
        image[BOOTLOADER_SIZE..].copy_from_slice(&slot);
        image
    };

    let shim = update::test_shim_image(80);
    let bl = update::test_bl_image(64);
    let version = lcm_protocol::update::ImageVersion::try_new(7).unwrap();
    let app_entry = APP_BASE + u32::try_from(APP_CODE_OFFSET)? + 1;
    let fwb2_entry = SLOT_B_BASE + u32::try_from(BL_HEADER_LEN)? + 1;

    // A sealed FWB2 updater writing main-flash FLASH_CR bits (PG / PER) must pass
    // validate_app, package_app, create_bundle, and validate_bundle.
    for flash_cr_bit in [0x01u16, 0x02u16] {
        let updater = build_fwb2(
            &[0x4801, 0x2100 | flash_cr_bit, 0x6101, 0xe7fe],
            &[FLASH_CTRL_BASE],
        );
        update::validate_app(&updater)?;
        let _ = update::package_app(version, &updater)?;
        let bundle = update::create_bundle(&shim, &bl, version, &updater)?;
        assert_eq!(update::validate_bundle(&bundle)?, version);

        // The exact same instruction sequence in a PVAPP004 app must remain rejected by Policy::App.
        let app = build_pvapp(
            &[0x4801, 0x2100 | flash_cr_bit, 0x6101, 0xe7fe],
            &[FLASH_CTRL_BASE],
        );
        let err = update::validate_app(&app).unwrap_err().to_string();
        assert!(err.contains("FLASH_CR"), "unexpected app err: {err}");
        assert!(update::package_app(version, &app).is_err());
        assert!(update::create_bundle(&shim, &bl, version, &app).is_err());
        let raw_app_bundle = pack_raw_bundle(&shim, &bl, version, &app, app_entry);
        let err = update::validate_bundle(&raw_app_bundle)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("FLASH_CR"),
            "unexpected raw app bundle err: {err}"
        );
    }

    // PVAPP004 PC5 charger-gate protection remains enforced in Policy::App.
    let pc5_app = build_pvapp(&[0x4801, 0x2120, 0x6181, 0xe7fe], &[GPIOC_BASE]);
    let err = update::validate_app(&pc5_app).unwrap_err().to_string();
    assert!(err.contains("PC5"), "unexpected PC5 err: {err}");
    let raw_pc5_bundle = pack_raw_bundle(&shim, &bl, version, &pc5_app, app_entry);
    let err = update::validate_bundle(&raw_pc5_bundle)
        .unwrap_err()
        .to_string();
    assert!(err.contains("PC5"), "unexpected raw PC5 bundle err: {err}");

    // FWB2 still enforces all Policy::Standalone protections (Option Bytes, FLASH_CR option bits, SWD).
    for (label, insns, pool, expected) in [
        (
            "FLASH_CR.OPTPG",
            &[0x4801u16, 0x2110, 0x6101, 0xe7fe][..],
            &[FLASH_CTRL_BASE][..],
            "FLASH_CR option-byte write",
        ),
        (
            "PB5 SWCLK MODER overwrite",
            &[0x4801u16, 0x2100, 0x6001, 0xe7fe][..],
            &[GPIOB_BASE][..],
            "PB5 (SWCLK)",
        ),
        (
            "Option Bytes literal",
            &[0x4800u16, 0xe7fe][..],
            &[OPT_BYTES_BASE][..],
            "Option Bytes",
        ),
    ] {
        let bad_updater = build_fwb2(insns, pool);
        let err = update::create_bundle(&shim, &bl, version, &bad_updater)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(expected),
            "{label} create_bundle expected {expected:?}, got: {err}"
        );
        let raw_bad_bundle = pack_raw_bundle(&shim, &bl, version, &bad_updater, fwb2_entry);
        let err = update::validate_bundle(&raw_bad_bundle)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(expected),
            "{label} validate_bundle expected {expected:?}, got: {err}"
        );
    }

    // Spoofing the FWB2 magic prefix on a PVAPP004 body without a valid FNV-1a checksum must fail.
    let mut spoofed = build_pvapp(&[0x4801, 0x2102, 0x6101, 0xe7fe], &[FLASH_CTRL_BASE]);
    spoofed[..4].copy_from_slice(StagedUpdater::MAGIC);
    let spoofed_bundle = pack_raw_bundle(&shim, &bl, version, &spoofed, fwb2_entry);
    assert!(update::validate_bundle(&spoofed_bundle).is_err());

    Ok(())
}

#[cfg(not(target_arch = "arm"))]
mod properties;
