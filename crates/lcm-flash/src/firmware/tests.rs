use super::*;
use crate::chip::{FLASH_BASE, SRAM_END};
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
    validate_standalone_vectors(&loaded.bytes)?;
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

#[cfg(not(target_arch = "arm"))]
mod properties;
