use super::*;
use vescpkg_rs::pin_init::PtrPinWith;

fn valid_image(version: u32, fill: u8) -> [u8; stage0::APP_SLOT_SIZE] {
    let mut body = [fill; 256];
    body[..4].copy_from_slice(&0x2000_0800_u32.to_le_bytes());
    body[4..8].copy_from_slice(&(stage0::APP_BASE + 201).to_le_bytes());
    body[192..200].copy_from_slice(stage0::STAGE1_APP_MARKER);
    stage0::package_stage0_app(stage0::ImageVersion::try_new(version).unwrap(), &body).unwrap()
}

fn upload(
    transfer: &mut Stage0Staging,
    image: &[u8; stage0::APP_SLOT_SIZE],
    missing: Option<usize>,
) {
    transfer.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        if Some(page) != missing {
            let page_u8 = u8::try_from(page).unwrap();
            let page = stage0::Stage0PageIndex::try_new(page_u8).unwrap();
            assert_eq!(transfer.write_page(page, bytes), Ok(()));
        }
    }
}

fn request(page: u8, version: u32) -> [u8; stage0::REQUEST_LEN] {
    let mut frame = [0_u8; stage0::REQUEST_LEN];
    let payload = &mut frame[2..];
    payload[..stage0::FRAME_PREFIX.len()].copy_from_slice(&stage0::FRAME_PREFIX);
    payload[stage0::FRAME_PREFIX.len() + 1] = page;
    payload[stage0::FRAME_PREFIX.len() + 2..stage0::REQUEST_PAYLOAD_LEN]
        .copy_from_slice(&version.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

#[test]
fn page_mask_tracks_all_pages_and_each_missing_page_blocks_arm() {
    let image = valid_image(1, 0x5a);
    let mut mask = PageMask112::EMPTY;
    for page in 0..stage0::APP_PAGES_U8 {
        let page = stage0::Stage0PageIndex::try_new(page).unwrap();
        mask.mark(page);
        assert!(mask.contains(page));
    }
    assert!(mask.is_complete());
    assert_eq!(mask.count(), stage0::APP_PAGES_U8);

    for missing in 0..usize::from(stage0::APP_PAGES_U8) {
        let mut transfer = Stage0Staging::new();
        upload(&mut transfer, &image, Some(missing));
        assert_eq!(
            transfer.arm(crc32_ieee(&image), lcm_protocol::crc(&image)),
            Err(ArmError::IncompletePages),
            "missing page {missing} must block arming"
        );
    }
}

#[test]
fn arm_checks_crc32_ieee_crc16_xmodem_and_manifest() {
    assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    let image = valid_image(7, 0x5a);
    let mut transfer = Stage0Staging::new();
    upload(&mut transfer, &image, None);
    assert_eq!(
        transfer.arm(0, lcm_protocol::crc(&image)),
        Err(ArmError::CrcMismatch)
    );
    assert_eq!(
        transfer.arm(crc32_ieee(&image), 0),
        Err(ArmError::CrcMismatch)
    );
    assert_eq!(
        transfer.arm(crc32_ieee(&image), lcm_protocol::crc(&image)),
        Ok(())
    );

    let junk = [0x5a; stage0::APP_SLOT_SIZE];
    let mut transfer = Stage0Staging::new();
    upload(&mut transfer, &junk, None);
    assert_eq!(
        transfer.arm(crc32_ieee(&junk), lcm_protocol::crc(&junk)),
        Err(ArmError::InvalidImage)
    );
}

#[test]
fn serves_requests_rejects_premature_or_mismatched_confirm_and_resumes_after_lcm_restart() {
    let image = valid_image(9, 0x5a);
    let mut transfer = Stage0Staging::new();
    upload(&mut transfer, &image, None);
    transfer
        .arm(crc32_ieee(&image), lcm_protocol::crc(&image))
        .unwrap();
    let generation = transfer.generation();
    let mut response = [0_u8; stage0::RESPONSE_LEN];

    // Premature CONFIRM before all pages are served must be ignored.
    assert_eq!(
        transfer.handle_frame(&request(stage0::DONE_PAGE_INDEX, 9), &mut response),
        FrameStatus::Ignored
    );

    for raw_page in [0, 63, stage0::MANIFEST_PAGE_INDEX] {
        let page = stage0::Stage0PageIndex::try_new(raw_page).unwrap();
        assert_eq!(
            transfer.handle_frame(&request(page.as_u8(), 1), &mut response),
            FrameStatus::Response { generation, page }
        );
        // Unsent UART write must not count toward served pages.
        assert!(transfer.record_response_sent(generation, page));
        let Some(payload) = vesc_protocol::parse_short_frame(&response) else {
            panic!("encoded response must be a valid short frame");
        };
        assert_eq!(
            payload.get(stage0::REQUEST_PAYLOAD_LEN),
            Some(&image[usize::from(page.as_u8()) * PAGE_SIZE])
        );
    }
    assert_eq!(transfer.served_count(), 3);

    // An LCM reset loses its progress, but repeated requests are safe while ESC RAM stays armed.
    assert_eq!(
        transfer.handle_frame(&request(0, 1), &mut response),
        FrameStatus::Response {
            generation,
            page: stage0::Stage0PageIndex::FIRST
        }
    );
    assert!(transfer.record_response_sent(generation, stage0::Stage0PageIndex::FIRST));
    assert_eq!(transfer.served_count(), 3);

    // Serve all remaining pages, holding back completion of the last page to prove
    // an incomplete UART write cannot satisfy CONFIRM.
    for raw_page in 0..stage0::APP_PAGES_U8 {
        let page = stage0::Stage0PageIndex::try_new(raw_page).unwrap();
        assert_eq!(
            transfer.handle_frame(&request(page.as_u8(), 1), &mut response),
            FrameStatus::Response { generation, page }
        );
        if raw_page != 106 {
            assert!(transfer.record_response_sent(generation, page));
        }
    }
    assert_eq!(transfer.served_count(), stage0::APP_PAGES_U8 - 1);
    assert_eq!(
        transfer.handle_frame(&request(stage0::DONE_PAGE_INDEX, 9), &mut response),
        FrameStatus::Ignored
    );
    let page106 = stage0::Stage0PageIndex::try_new(106).unwrap();
    assert!(transfer.record_response_sent(generation, page106));
    assert_eq!(transfer.served_count(), stage0::APP_PAGES_U8);

    // Wrong version CONFIRM must still be ignored.
    assert_eq!(
        transfer.handle_frame(&request(stage0::DONE_PAGE_INDEX, 8), &mut response),
        FrameStatus::Ignored
    );
    assert_eq!(
        transfer.handle_frame(&request(stage0::DONE_PAGE_INDEX, 9), &mut response),
        FrameStatus::Confirmed {
            generation: generation.next()
        }
    );
    assert!(!transfer.record_response_sent(generation, stage0::Stage0PageIndex::FIRST));
}

#[test]
fn embedded_rodata_fallback_arms_and_serves_without_upload() {
    let fallback = std::boxed::Box::leak(std::boxed::Box::new(valid_image(4, 0xa6)));
    let mut transfer = Stage0Staging::new();
    assert_eq!(
        transfer.arm_fallback(fallback, crc32_ieee(fallback), lcm_protocol::crc(fallback)),
        Ok(())
    );
    let mut response = [0_u8; stage0::RESPONSE_LEN];
    assert_eq!(
        transfer.handle_frame(&request(22, 1), &mut response),
        FrameStatus::Response {
            generation: transfer.generation(),
            page: stage0::Stage0PageIndex::try_new(22).unwrap(),
        }
    );
    let Some(payload) = vesc_protocol::parse_short_frame(&response) else {
        panic!("encoded response must be a valid short frame");
    };
    assert_eq!(
        &payload[stage0::REQUEST_PAYLOAD_LEN..],
        &fallback[22 * PAGE_SIZE..23 * PAGE_SIZE]
    );
}

#[test]
fn init_in_place_matches_zeroed_heap_construction() {
    let pinned = std::boxed::Box::pin_with(Stage0Staging::init_in_place()).unwrap();
    assert_eq!(pinned.generation(), SessionGen::ZERO);
    assert!(pinned.image.iter().all(|byte| *byte == 0));
    assert!(matches!(pinned.phase, Phase::Idle));
}

#[test]
fn staging_metadata_is_compact() {
    let image_size = core::mem::size_of::<[u8; stage0::APP_SLOT_SIZE]>();
    let metadata_size = core::mem::size_of::<Stage0Staging>() - image_size;
    assert!(metadata_size <= 48);
}
