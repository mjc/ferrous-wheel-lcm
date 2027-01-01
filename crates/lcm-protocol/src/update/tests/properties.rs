extern crate alloc;
use alloc::vec;
use alloc::vec::Vec;

use hk32f030m::{FLASH_END, PAGE_SIZE};
use proptest::prelude::*;

use super::super::layout::{APP_CODE_OFFSET_U32, MANIFEST_CRC_OFFSET, MANIFEST_FIELDS_LEN};
use super::*;

fn ref_crc16_xmodem(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn ref_slot_crc(slot: &[u8; APP_SLOT_SIZE]) -> u16 {
    let mut buf = Vec::with_capacity(MANIFEST_FIELDS_LEN + APP_BODY_SIZE);
    buf.extend_from_slice(&slot[APP_BODY_SIZE..APP_BODY_SIZE + MANIFEST_FIELDS_LEN]);
    buf.extend_from_slice(&slot[..APP_BODY_SIZE]);
    ref_crc16_xmodem(&buf)
}

fn reseal_manifest_crc(slot: &mut [u8; APP_SLOT_SIZE]) {
    let crc = ref_slot_crc(slot);
    slot[APP_BODY_SIZE + MANIFEST_CRC_OFFSET..].copy_from_slice(&crc.to_be_bytes());
}

fn build_valid_body(len: usize, reset_offset_half: u32, seed: u8) -> Vec<u8> {
    let mut b: Vec<u8> = (0..len)
        .map(|i| seed.wrapping_add(u8::try_from(i % 251).unwrap()))
        .collect();
    b[..APP_MARKER_LEN].copy_from_slice(APP_MARKER);
    let _ = reset_offset_half;
    b
}

fn request_with_version(page: u8, version: u32) -> [u8; REQUEST_LEN] {
    let mut f = [0u8; REQUEST_LEN];
    let mut writer = LeWriter::new(&mut f[2..2 + REQUEST_PAYLOAD_LEN]);
    let _ = writer.write_bytes(&FRAME_PREFIX);
    let _ = writer.write_u8(0);
    let _ = writer.write_u8(page);
    let _ = writer.write_u32(version);
    assert!(seal_short_frame(&mut f));
    f
}

fn model_control_frame(page: u8, version: u32) -> [u8; REQUEST_LEN] {
    let mut payload = [0u8; REQUEST_PAYLOAD_LEN];
    payload[..5].copy_from_slice(&FRAME_PREFIX);
    payload[5] = 0;
    payload[6] = page;
    payload[7..11].copy_from_slice(&version.to_le_bytes());
    let mut out = [0u8; REQUEST_LEN];
    out[0] = 0x02;
    out[1] = u8::try_from(REQUEST_PAYLOAD_LEN).unwrap();
    out[2..2 + REQUEST_PAYLOAD_LEN].copy_from_slice(&payload);
    out[2 + REQUEST_PAYLOAD_LEN..4 + REQUEST_PAYLOAD_LEN]
        .copy_from_slice(&ref_crc16_xmodem(&payload).to_be_bytes());
    out[REQUEST_LEN - 1] = 0x03;
    out
}

proptest! {
    #[test]
    fn page_index_and_body_page_match_layout_invariants(raw in any::<u8>()) {
        let page = PageIndex::try_new(raw);
        if raw < APP_PAGES_U8 {
            let p = page.unwrap();
            prop_assert_eq!(p.as_u8(), raw);
            prop_assert_eq!(p.offset(), usize::from(raw) * PAGE_SIZE);
            prop_assert_eq!(p.byte_range(), p.offset()..p.offset() + PAGE_SIZE);
            prop_assert!(p.byte_range().end <= APP_SLOT_SIZE);
            let phys = p.flash_page().address();
            prop_assert!(phys >= APP_BASE);
            prop_assert!(phys < FLASH_END);
            prop_assert_eq!(phys % u32::try_from(PAGE_SIZE).unwrap(), 0);
            prop_assert_eq!(phys, APP_BASE + u32::from(raw) * u32::try_from(PAGE_SIZE).unwrap());
        } else {
            prop_assert_eq!(page, None);
        }

        let body_page = BodyPage::try_new(raw);
        if raw < MANIFEST_PAGE_INDEX {
            let bp = body_page.unwrap();
            prop_assert_eq!(bp.as_u8(), raw);
            prop_assert_eq!(bp.as_page_index(), PageIndex::try_new(raw).unwrap());
            let expected_next = (raw + 1 < MANIFEST_PAGE_INDEX).then(|| BodyPage::try_new(raw + 1).unwrap());
            prop_assert_eq!(bp.next(), expected_next);
        } else {
            prop_assert_eq!(body_page, None);
        }
    }

    #[test]
    fn package_app_rejects_out_of_range_lengths(
        raw_ver in 1..=u32::MAX,
        len in prop_oneof![0..MIN_APP_LEN, (APP_BODY_SIZE + 1)..=(APP_SLOT_SIZE + 64)],
    ) {
        let ver = ImageVersion::try_new(raw_ver).unwrap();
        let buf = vec![0xffu8; len];
        prop_assert_eq!(package_app(ver, &buf), Err(UpdateError::InvalidBodyLength));
    }

    #[test]
    fn update_control_frame_roundtrip_and_rejections(
        page in prop_oneof![any::<u8>(), Just(DONE_PAGE_INDEX), 0..APP_PAGES_U8, APP_PAGES_U8..=254],
        version in prop_oneof![any::<u32>(), Just(0u32)],
        data in proptest::collection::vec(any::<u8>(), PAGE_SIZE),
    ) {
        let req = model_control_frame(page, version);
        let payload: &[u8; REQUEST_PAYLOAD_LEN] = parse_short_frame(&req).unwrap().try_into().unwrap();
        let page_bytes: &[u8; PAGE_SIZE] = data.as_slice().try_into().unwrap();
        let mut resp = [0u8; RESPONSE_LEN];
        let decoded = decode_request_payload(payload);

        if page == DONE_PAGE_INDEX {
            if version == 0 {
                prop_assert_eq!(decoded, None);
            } else {
                prop_assert_eq!(decoded, Some(Message::Confirm {
                    version: ImageVersion::try_new(version).unwrap(),
                }));
            }
            prop_assert!(!encode_response_into(payload, page_bytes, &mut resp));
        } else if page < APP_PAGES_U8 {
            let idx = PageIndex::try_new(page).unwrap();
            prop_assert_eq!(decoded, Some(Message::Request {
                page: idx,
                current_version: version,
            }));
            prop_assert!(encode_response_into(payload, page_bytes, &mut resp));
            let expected = response(page, version, page_bytes);
            prop_assert_eq!(&resp, &expected);
            resp.fill(0xa5);
            encode_page_response_into(idx, version, page_bytes, &mut resp);
            prop_assert_eq!(&resp, &expected);
        } else {
            prop_assert_eq!(decoded, None);
            prop_assert!(!encode_response_into(payload, page_bytes, &mut resp));
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic_update_request_decoder(
        bytes in proptest::collection::vec(any::<u8>(), 0..160),
    ) {
        let _ = decode_request_payload(&bytes);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn package_and_verify_roundtrip_matches_independent_manifest_model(
        raw_ver in 1..=u32::MAX,
        len in MIN_APP_LEN..=APP_BODY_SIZE,
        reset_half in any::<u32>(),
        seed in any::<u8>(),
    ) {
        let ver = ImageVersion::try_new(raw_ver).unwrap();
        let b = build_valid_body(len, reset_half, seed);
        let slot = package_app(ver, &b).unwrap();

        // Exact body and 0xff padding in unused body bytes.
        prop_assert_eq!(&slot[..len], b.as_slice());
        prop_assert!(slot[len..APP_BODY_SIZE].iter().all(|&x| x == 0xff));

        // Independent manifest layout check.
        let manifest = &slot[APP_BODY_SIZE..];
        prop_assert_eq!(&manifest[..8], MANIFEST_MAGIC);
        prop_assert_eq!(&manifest[8..12], &APP_BASE.to_le_bytes());
        prop_assert_eq!(&manifest[12..16], &raw_ver.to_le_bytes());
        prop_assert_eq!(&manifest[16..20], &u32::try_from(len).unwrap().to_le_bytes());
        prop_assert_eq!(
            &manifest[20..24],
            &(APP_BASE + APP_CODE_OFFSET_U32 + 1).to_le_bytes()
        );
        prop_assert!(manifest[MANIFEST_FIELDS_LEN..MANIFEST_CRC_OFFSET].iter().all(|&x| x == 0xff));
        prop_assert_eq!(&manifest[MANIFEST_CRC_OFFSET..], &ref_slot_crc(&slot).to_be_bytes());

        prop_assert_eq!(verify_app(&slot), Some(ver));
    }

    #[test]
    fn verify_app_rejects_single_bit_corruption_anywhere(
        raw_ver in 1..=u32::MAX,
        len in MIN_APP_LEN..=APP_BODY_SIZE,
        reset_half in any::<u32>(),
        seed in any::<u8>(),
        byte_idx in prop_oneof![
            0..APP_BODY_SIZE,
            APP_BODY_SIZE..(APP_BODY_SIZE + MANIFEST_FIELDS_LEN),
            (APP_BODY_SIZE + MANIFEST_CRC_OFFSET)..APP_SLOT_SIZE,
        ],
        bit in 0..8u8,
    ) {
        let ver = ImageVersion::try_new(raw_ver).unwrap();
        let mut slot = package_app(ver, &build_valid_body(len, reset_half, seed)).unwrap();
        slot[byte_idx] ^= 1u8 << bit;
        prop_assert_eq!(verify_app(&slot), None);
    }

    #[test]
    fn verify_app_rejects_invalid_vectors_and_manifest_fields(
        raw_ver in 1..=u32::MAX,
        len in MIN_APP_LEN..=APP_BODY_SIZE,
        reset_half in any::<u32>(),
        seed in any::<u8>(),
        mutation in 0..9u8,
        xor_mask in 1..=u32::MAX,
    ) {
        let ver = ImageVersion::try_new(raw_ver).unwrap();
        let mut slot = package_app(ver, &build_valid_body(len, reset_half, seed)).unwrap();
        match mutation {
            // Wrong marker.
            0 | 1 => {
                slot[0] ^= u8::try_from(xor_mask & 0xff).unwrap().max(1);
            }
            // Even (non-Thumb) entry_pc.
            2 => {
                slot[APP_BODY_SIZE + 20] &= !1;
            }
            // entry_pc pointing before code section.
            3 => {
                let below = APP_BASE + ((xor_mask % APP_CODE_OFFSET_U32) & !1) + 1;
                slot[APP_BODY_SIZE + 20..APP_BODY_SIZE + 24].copy_from_slice(&below.to_le_bytes());
            }
            // entry_pc pointing past size - 2.
            4 => {
                let past_end = APP_BASE + (u32::try_from(len).unwrap() & !1) + 1;
                slot[APP_BODY_SIZE + 20..APP_BODY_SIZE + 24]
                    .copy_from_slice(&past_end.to_le_bytes());
            }
            // Wrong manifest magic.
            5 => {
                slot[APP_BODY_SIZE] ^= u8::try_from(xor_mask & 0xff).unwrap().max(1);
            }
            // Wrong APP_BASE in manifest.
            6 => {
                let bad_base = APP_BASE ^ xor_mask;
                slot[APP_BODY_SIZE + 8..APP_BODY_SIZE + 12].copy_from_slice(&bad_base.to_le_bytes());
            }
            // Zero version in manifest.
            7 => {
                slot[APP_BODY_SIZE + 12..APP_BODY_SIZE + 16].copy_from_slice(&0u32.to_le_bytes());
            }
            // Out-of-range size in manifest.
            _ => {
                let bad_size = if xor_mask & 1 == 0 {
                    xor_mask % u32::try_from(MIN_APP_LEN).unwrap()
                } else {
                    APP_BODY_SIZE_U32 + 1 + (xor_mask % 1024)
                };
                slot[APP_BODY_SIZE + 16..APP_BODY_SIZE + 20].copy_from_slice(&bad_size.to_le_bytes());
            }
        }
        reseal_manifest_crc(&mut slot);
        prop_assert_eq!(verify_app(&slot), None);
    }

    #[test]
    fn sender_and_installer_roundtrip_with_noise_and_retries(
        installed_raw in prop::option::of(1..=u32::MAX),
        new_raw in 1..=u32::MAX,
        len in MIN_APP_LEN..=APP_BODY_SIZE,
        reset_half in any::<u32>(),
        seed in any::<u8>(),
        noise_offset in 1..APP_PAGES_U8,
        corrupt_idx in 0..RESPONSE_LEN,
        corrupt_bit in 0..8u8,
        advertised_ver in any::<u32>(),
    ) {
        let installed = installed_raw.map(|v| ImageVersion::try_new(v).unwrap());
        let new_ver = ImageVersion::try_new(new_raw).unwrap();
        let image = package_app(new_ver, &build_valid_body(len, reset_half, seed)).unwrap();
        let sender = Sender::new(&image).unwrap();
        let mut flash = Flash {
            bytes: [0xff; APP_SLOT_SIZE],
            fail_at: None,
            writes: 0,
        };
        let mut installer = Installer::new(installed);
        let mut confirm = [0u8; CONFIRM_LEN];
        prop_assert!(!installer.confirmation_into(&mut confirm));

        // Initial request announces installed version (or 0).
        let mut req = [0u8; REQUEST_LEN];
        installer.request_into(&mut req);
        prop_assert_eq!(req, request_with_version(MANIFEST_PAGE_INDEX, installed_raw.unwrap_or(0)));

        // Corrupt manifest response retries without modifying flash.
        let mut manifest_frame = [0u8; RESPONSE_LEN];
        let req_for_manifest = request_with_version(MANIFEST_PAGE_INDEX, advertised_ver);
        prop_assert!(sender.respond(&req_for_manifest, &mut manifest_frame).unwrap());
        let mut bad = manifest_frame;
        bad[corrupt_idx] ^= 1u8 << corrupt_bit;
        prop_assert_eq!(installer.accept_in_place(&mut flash, &mut bad), InstallStep::Retry);
        prop_assert_eq!(flash.writes, 0);

        // Wrong page retries without modifying flash.
        let wrong_page = (MANIFEST_PAGE_INDEX + noise_offset) % APP_PAGES_U8;
        let mut wrong_frame = [0u8; RESPONSE_LEN];
        prop_assert!(sender.respond(&request_with_version(wrong_page, advertised_ver), &mut wrong_frame).unwrap());
        prop_assert_eq!(installer.accept_in_place(&mut flash, &mut wrong_frame), InstallStep::Retry);
        prop_assert_eq!(flash.writes, 0);

        // Valid manifest invalidates manifest page and moves to page 0.
        prop_assert_eq!(
            installer.accept_in_place(&mut flash, &mut manifest_frame),
            InstallStep::Request(PageIndex::FIRST)
        );
        prop_assert_eq!(flash.writes, 1);
        prop_assert_eq!(verify_app(&flash.bytes), None);

        for page in 0..MANIFEST_PAGE_INDEX {
            let mut page_req = [0u8; REQUEST_LEN];
            installer.request_into(&mut page_req);
            prop_assert_eq!(page_req, request_with_version(page, advertised_ver));

            // Inject wrong-version noise on every page; must retry cleanly.
            let writes_before = flash.writes;
            let mut wrong_ver_frame = [0u8; RESPONSE_LEN];
            let bad_ver = advertised_ver.wrapping_add(1);
            prop_assert!(sender.respond(&request_with_version(page, bad_ver), &mut wrong_ver_frame).unwrap());
            prop_assert_eq!(installer.accept_in_place(&mut flash, &mut wrong_ver_frame), InstallStep::Retry);
            prop_assert_eq!(flash.writes, writes_before);

            let mut page_resp = [0u8; RESPONSE_LEN];
            prop_assert!(sender.respond(&page_req, &mut page_resp).unwrap());
            let step = installer.accept_in_place(&mut flash, &mut page_resp);
            if page + 1 == MANIFEST_PAGE_INDEX {
                prop_assert_eq!(step, InstallStep::Installed(new_ver));
            } else {
                prop_assert_eq!(step, InstallStep::Request(PageIndex::try_new(page + 1).unwrap()));
            }
        }

        prop_assert_eq!(flash.bytes, image);
        prop_assert_eq!(verify_app(&flash.bytes), Some(new_ver));
        prop_assert!(installer.confirmation_into(&mut confirm));
        prop_assert_eq!(confirm, request_with_version(DONE_PAGE_INDEX, new_raw));
        prop_assert!(!sender.respond(&confirm, &mut [0u8; RESPONSE_LEN]).unwrap());
    }

    #[test]
    fn random_write_failure_is_terminal_and_never_leaves_partial_image(
        old_raw in 1..=u32::MAX,
        new_raw in 1..=u32::MAX,
        fail_at in 0..=APP_PAGES_U8,
        len in MIN_APP_LEN..=APP_BODY_SIZE,
        reset_half in any::<u32>(),
        seed in any::<u8>(),
    ) {
        let old_ver = ImageVersion::try_new(old_raw).unwrap();
        let new_ver = ImageVersion::try_new(new_raw).unwrap();
        let old = package_app(old_ver, &build_valid_body(len, reset_half, seed)).unwrap();
        let new = package_app(new_ver, &build_valid_body(len, reset_half.wrapping_add(1), seed.wrapping_add(7))).unwrap();
        let sender = Sender::new(&new).unwrap();
        let mut flash = Flash {
            bytes: old,
            fail_at: Some(fail_at),
            writes: 0,
        };
        let mut installer = Installer::new(Some(old_ver));

        let mut frame = [0u8; RESPONSE_LEN];
        prop_assert!(sender.respond(&request_with_version(MANIFEST_PAGE_INDEX, old_raw), &mut frame).unwrap());
        let mut failed = installer.accept_in_place(&mut flash, &mut frame) == InstallStep::Failed;
        if !failed {
            for page in 0..MANIFEST_PAGE_INDEX {
                let mut pframe = [0u8; RESPONSE_LEN];
                prop_assert!(sender.respond(&request_with_version(page, old_raw), &mut pframe).unwrap());
                if installer.accept_in_place(&mut flash, &mut pframe) == InstallStep::Failed {
                    failed = true;
                    break;
                }
            }
        }
        prop_assert!(failed);
        prop_assert_eq!(flash.writes, fail_at);
        if fail_at == 0 {
            // Failed before manifest invalidation: old image remains intact.
            prop_assert_eq!(verify_app(&flash.bytes), Some(old_ver));
        } else {
            // Old manifest already erased; partial image must never verify.
            prop_assert_eq!(verify_app(&flash.bytes), None);
        }
        // Terminal state: further frames return Failed without more writes.
        prop_assert!(!installer.confirmation_into(&mut [0u8; CONFIRM_LEN]));
        let mut retry_frame = frame;
        prop_assert_eq!(installer.accept_in_place(&mut flash, &mut retry_frame), InstallStep::Failed);
        prop_assert_eq!(flash.writes, fail_at);
    }
}
