use super::*;
use vescpkg_rs::pin_init::PtrPinWith;

use crate::support::{fallback, valid_image};

fn upload(transfer: &mut StagedImage, image: &[u8; update::APP_SLOT_SIZE], missing: Option<usize>) {
    transfer.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        if Some(page) != missing {
            let page_u8 = u8::try_from(page).unwrap();
            let page = update::PageIndex::try_new(page_u8).unwrap();
            assert_eq!(transfer.write_page(page, bytes), Ok(()));
        }
    }
}

fn handle_frame(
    transfer: &mut StagedImage,
    frame: &[u8],
    response: &mut [u8; update::RESPONSE_LEN],
) -> FrameStatus {
    let Some(event) =
        vesc_protocol::parse_short_frame(frame).and_then(update::decode_request_payload)
    else {
        return FrameStatus::Ignored;
    };
    transfer.handle_event(event, response)
}

fn request(page: u8, version: u32) -> [u8; update::REQUEST_LEN] {
    let mut frame = [0_u8; update::REQUEST_LEN];
    let payload = &mut frame[2..];
    payload[..update::FRAME_PREFIX.len()].copy_from_slice(&update::FRAME_PREFIX);
    payload[update::FRAME_PREFIX.len() + 1] = page;
    payload[update::FRAME_PREFIX.len() + 2..update::REQUEST_PAYLOAD_LEN]
        .copy_from_slice(&version.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
}

#[test]
fn page_mask_tracks_all_pages_and_each_missing_page_blocks_arm() {
    let image = valid_image(1, 0x5a);
    let mut mask = PageBitmap::EMPTY;
    for page in 0..update::APP_PAGES_U8 {
        let page = update::PageIndex::try_new(page).unwrap();
        mask.mark(page);
        assert!(mask.contains(page));
    }
    assert!(mask.is_complete());
    assert_eq!(mask.count(), update::APP_PAGES_U8);

    for missing in 0..usize::from(update::APP_PAGES_U8) {
        let mut transfer = StagedImage::new();
        upload(&mut transfer, &image, Some(missing));
        assert_eq!(
            transfer.arm(lcm_protocol::crc(&image)),
            Err(ArmError::IncompletePages),
            "missing page {missing} must block arming"
        );
    }
}

#[test]
fn serves_requests_rejects_premature_or_mismatched_confirm_and_resumes_after_lcm_restart() {
    let image = valid_image(9, 0x5a);
    let mut transfer = StagedImage::new();
    upload(&mut transfer, &image, None);
    assert_eq!(
        transfer.status(),
        UpdateStatus {
            state: OtaState::Loading,
            pages_sent: 0,
            req_page: u8::MAX,
            req_version: 0,
            confirm_version: 0,
        }
    );
    transfer.arm(lcm_protocol::crc(&image)).unwrap();
    let generation = transfer.generation();
    let mut response = [0_u8; update::RESPONSE_LEN];

    // Payload decoding selects the response page once at the staging boundary.
    let first = request(0, 1);
    let status = handle_frame(&mut transfer, &first, &mut response);
    assert!(matches!(status, FrameStatus::Response { page, .. } if page.as_u8() == 0));

    // Premature CONFIRM before all pages are served must be ignored.
    let send = |t: &mut StagedImage, page: u8, ver: u32, resp: &mut [u8; update::RESPONSE_LEN]| {
        handle_frame(t, &request(page, ver), resp)
    };
    assert_eq!(
        send(&mut transfer, update::DONE_PAGE_INDEX, 9, &mut response),
        FrameStatus::Ignored
    );

    for raw_page in [0, 63, update::MANIFEST_PAGE_INDEX] {
        let page = update::PageIndex::try_new(raw_page).unwrap();
        assert_eq!(
            send(&mut transfer, page.as_u8(), 1, &mut response),
            FrameStatus::Response { generation, page }
        );
        // Unsent UART write must not count toward served pages.
        assert!(transfer.record_response_sent(generation, page));
        let Some(payload) = vesc_protocol::parse_short_frame(&response) else {
            panic!("encoded response must be a valid short frame");
        };
        assert_eq!(
            payload.get(update::REQUEST_PAYLOAD_LEN),
            Some(&image[usize::from(page.as_u8()) * PAGE_SIZE])
        );
    }
    assert_eq!(transfer.served_count(), 3);

    // An LCM reset loses its progress, but repeated requests are safe while ESC RAM stays armed.
    assert_eq!(
        send(&mut transfer, 0, 1, &mut response),
        FrameStatus::Response {
            generation,
            page: update::PageIndex::FIRST
        }
    );
    assert!(transfer.record_response_sent(generation, update::PageIndex::FIRST));
    assert_eq!(transfer.served_count(), 3);

    // Serve all remaining pages, holding back completion of the last page to prove
    // an incomplete UART write cannot satisfy CONFIRM.
    for raw_page in 0..update::APP_PAGES_U8 {
        let page = update::PageIndex::try_new(raw_page).unwrap();
        assert_eq!(
            send(&mut transfer, page.as_u8(), 1, &mut response),
            FrameStatus::Response { generation, page }
        );
        if raw_page != 106 {
            assert!(transfer.record_response_sent(generation, page));
        }
    }
    assert_eq!(transfer.served_count(), update::APP_PAGES_U8 - 1);
    assert_eq!(
        send(&mut transfer, update::DONE_PAGE_INDEX, 9, &mut response),
        FrameStatus::Ignored
    );
    let page106 = update::PageIndex::try_new(106).unwrap();
    assert!(transfer.record_response_sent(generation, page106));
    assert_eq!(transfer.served_count(), update::APP_PAGES_U8);

    // Wrong version CONFIRM must still be ignored.
    assert_eq!(
        send(&mut transfer, update::DONE_PAGE_INDEX, 8, &mut response),
        FrameStatus::Ignored
    );
    assert_eq!(
        send(&mut transfer, update::DONE_PAGE_INDEX, 9, &mut response),
        FrameStatus::Confirmed {
            generation: generation.next()
        }
    );
    assert!(!transfer.record_response_sent(generation, update::PageIndex::FIRST));
    assert_eq!(
        transfer.status(),
        UpdateStatus {
            state: OtaState::Done,
            pages_sent: update::APP_PAGES_U8,
            req_page: update::MANIFEST_PAGE_INDEX,
            req_version: 1,
            confirm_version: 9,
        }
    );
}

#[test]
fn embedded_rodata_fallback_arms_and_serves_without_upload() {
    let fallback = fallback(4);
    let mut transfer = StagedImage::new();
    assert_eq!(
        transfer.arm_fallback(fallback, lcm_protocol::crc(fallback)),
        Ok(())
    );
    let mut response = [0_u8; update::RESPONSE_LEN];
    assert_eq!(
        handle_frame(&mut transfer, &request(22, 1), &mut response),
        FrameStatus::Response {
            generation: transfer.generation(),
            page: update::PageIndex::try_new(22).unwrap(),
        }
    );
    let Some(payload) = vesc_protocol::parse_short_frame(&response) else {
        panic!("encoded response must be a valid short frame");
    };
    assert_eq!(
        &payload[update::REQUEST_PAYLOAD_LEN..],
        &fallback[22 * PAGE_SIZE..23 * PAGE_SIZE]
    );
}

#[test]
fn arm_retry_on_staged_image_is_idempotent_without_clearing_queued_ota() {
    let image = valid_image(3, 0x7c);
    let crc = lcm_protocol::crc(&image);
    let mut transfer = StagedImage::new();
    upload(&mut transfer, &image, None);
    assert_eq!(transfer.arm(crc), Ok(()));
    let generation = transfer.generation();
    assert!(transfer.queue_enter_ota());

    assert_eq!(transfer.arm(crc ^ 1), Err(ArmError::CrcMismatch));
    assert_eq!(transfer.arm(crc), Ok(()));
    assert_eq!(transfer.generation(), generation);
    assert!(transfer.take_enter_ota());

    // Fallback-armed images still reject staged arm retries.
    let fb = fallback(4);
    assert_eq!(transfer.arm_fallback(fb, lcm_protocol::crc(fb)), Ok(()));
    assert_eq!(transfer.arm(crc), Err(ArmError::NotLoading));
}

#[test]
fn arm_retry_succeeds_after_the_loader_starts_and_finishes() {
    let image = valid_image(3, 0x7c);
    let crc = lcm_protocol::crc(&image);
    let mut transfer = StagedImage::new();
    upload(&mut transfer, &image, None);
    assert_eq!(transfer.arm(crc), Ok(()));
    let generation = transfer.generation();
    let mut response = [0_u8; update::RESPONSE_LEN];

    assert!(matches!(
        handle_frame(&mut transfer, &request(0, 1), &mut response),
        FrameStatus::Response { .. }
    ));
    let sending = transfer.status();
    assert_eq!(sending.state, OtaState::Sending);
    assert_eq!(transfer.arm(crc ^ 1), Err(ArmError::CrcMismatch));
    assert_eq!(transfer.arm(crc), Ok(()));
    assert_eq!(transfer.status(), sending);
    assert_eq!(transfer.generation(), generation);

    for raw_page in 0..update::APP_PAGES_U8 {
        let page = update::PageIndex::try_new(raw_page).unwrap();
        assert!(transfer.record_response_sent(generation, page));
    }
    assert!(matches!(
        handle_frame(
            &mut transfer,
            &request(update::DONE_PAGE_INDEX, 3),
            &mut response
        ),
        FrameStatus::Confirmed { .. }
    ));
    let done = transfer.status();
    assert_eq!(done.state, OtaState::Done);
    assert_eq!(transfer.arm(crc ^ 1), Err(ArmError::CrcMismatch));
    assert_eq!(transfer.arm(crc), Ok(()));
    assert_eq!(transfer.status(), done);

    // A fallback transfer stays rejected after the loader starts.
    let fb = fallback(4);
    assert_eq!(transfer.arm_fallback(fb, lcm_protocol::crc(fb)), Ok(()));
    assert!(matches!(
        handle_frame(&mut transfer, &request(0, 1), &mut response),
        FrameStatus::Response { .. }
    ));
    assert_eq!(transfer.arm(crc), Err(ArmError::NotLoading));
}

#[test]
fn init_in_place_matches_zeroed_heap_construction() {
    let pinned = std::boxed::Box::pin_with(StagedImage::init_in_place()).unwrap();
    assert_eq!(pinned.generation(), SessionGen::ZERO);
    assert!(pinned.image.iter().all(|byte| *byte == 0));
    assert!(matches!(pinned.phase, Phase::Idle));
}

#[test]
fn staging_metadata_is_compact() {
    let image_size = core::mem::size_of::<[u8; update::APP_SLOT_SIZE]>();
    let metadata_size = core::mem::size_of::<StagedImage>() - image_size;
    assert!(metadata_size <= 48);
}

#[cfg(not(target_arch = "arm"))]
mod properties;
