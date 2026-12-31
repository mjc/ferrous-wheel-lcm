//! Interoperability between the Update Bridge and the bootloader.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "integration test harness"
)]

mod support;

use std::boxed::Box;
use vescpkg_rs::pin_init::PtrPinWith;

use lcm_bridge::staging::{ArmError, FrameStatus, StagedImage, WritePageError};
use lcm_protocol::PAGE_SIZE;
use lcm_protocol::update::{
    self, APP_BODY_SIZE, APP_PAGES_U8, APP_SLOT_SIZE, DONE_PAGE_INDEX, FRAME_PREFIX, ImageVersion,
    InstallStep, Installer, PageIndex, REQUEST_LEN, RESPONSE_LEN, Storage, package_app, verify_app,
};

struct Flash {
    bytes: [u8; APP_SLOT_SIZE],
}

impl Flash {
    fn blank() -> Self {
        Self {
            bytes: [0xff; APP_SLOT_SIZE],
        }
    }
}

impl Storage for Flash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.bytes
    }

    fn replace_page(&mut self, page: PageIndex, data: &[u8; PAGE_SIZE]) -> bool {
        let start = usize::from(page.as_u8()) * PAGE_SIZE;
        let Some(end) = start.checked_add(PAGE_SIZE) else {
            return false;
        };
        let Some(dst) = self.bytes.get_mut(start..end) else {
            return false;
        };
        dst.copy_from_slice(data);
        true
    }
}

fn body() -> [u8; 208] {
    // The bootloader requires the PVAPP004 marker at offset 0 and valid entry_pc.
    let mut body = [0xff; 208];
    body[..update::APP_MARKER_LEN].copy_from_slice(update::APP_MARKER);
    body[update::APP_CODE_OFFSET..update::APP_CODE_OFFSET + 2].copy_from_slice(&[0xfe, 0xe7]);
    body
}

fn handle_frame(
    bridge: &mut StagedImage,
    frame: &[u8],
    response: &mut [u8; update::RESPONSE_LEN],
) -> FrameStatus {
    let Some(payload) = vesc_protocol::parse_short_frame(frame) else {
        return FrameStatus::Ignored;
    };
    let Some(event) = update::decode_request_payload(payload) else {
        return FrameStatus::Ignored;
    };
    bridge.handle_payload(payload, event, response)
}

fn request_page(
    bridge: &mut StagedImage,
    transfer: &Installer,
) -> ([u8; REQUEST_LEN], [u8; RESPONSE_LEN]) {
    let mut request = [0; REQUEST_LEN];
    transfer.request_into(&mut request);
    let mut response = [0; RESPONSE_LEN];
    let FrameStatus::Response { generation, page } = handle_frame(bridge, &request, &mut response)
    else {
        panic!("expected bootloader response frame");
    };
    assert!(bridge.record_response_sent(generation, page));
    (request, response)
}

fn install(bridge: &mut StagedImage, flash: &mut Flash, mut transfer: Installer) -> ImageVersion {
    loop {
        let (request, mut response) = request_page(bridge, &transfer);
        match transfer.accept_in_place(flash, &mut response) {
            InstallStep::Request(_) => {}
            InstallStep::Installed(version) => {
                let mut confirm = [0; update::CONFIRM_LEN];
                assert!(transfer.confirmation_into(&mut confirm));
                assert!(matches!(
                    handle_frame(bridge, &confirm, &mut [0; update::RESPONSE_LEN]),
                    FrameStatus::Confirmed { .. }
                ));
                return version;
            }
            step => panic!(
                "unexpected bootloader transfer result: {step:?}; request={request:?}; response header={:?}",
                &response[..13]
            ),
        }
    }
}

#[test]
fn staging_constants_match_update_wire_and_flash_layout() {
    assert_eq!(APP_SLOT_SIZE, 14_336);
    assert_eq!(PAGE_SIZE, 128);
    assert_eq!(usize::from(APP_PAGES_U8), 112);
    assert_eq!(FRAME_PREFIX, [36, 0xf5, b'P', b'V', 3]);
    assert_eq!(REQUEST_LEN, 16);
    assert_eq!(RESPONSE_LEN, 144);
    assert_eq!(update::CONFIRM_LEN, 16);
    assert_eq!(DONE_PAGE_INDEX, 0xff);
    assert_eq!(APP_BODY_SIZE + PAGE_SIZE, APP_SLOT_SIZE);
    let _ = update::MANIFEST_PAGE_INDEX;
}

#[test]
fn all_pages_are_required_and_crc16_must_match() {
    let image = package_app(ImageVersion::try_new(3).unwrap(), &body()).unwrap();
    let crc16 = lcm_protocol::crc(&image);

    for missing in 0..usize::from(APP_PAGES_U8) {
        let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
        staging.begin();
        for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
            if page != missing {
                let page = PageIndex::try_new(page as u8).unwrap();
                assert_eq!(staging.write_page(page, bytes), Ok(()));
            }
        }
        assert_eq!(staging.arm(crc16), Err(ArmError::IncompletePages));
    }

    let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
    staging.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = PageIndex::try_new(page as u8).unwrap();
        assert_eq!(staging.write_page(page, bytes), Ok(()));
    }
    assert_eq!(staging.arm(0), Err(ArmError::CrcMismatch));
    assert_eq!(staging.arm(crc16), Ok(()));
    assert_eq!(
        staging.write_page(PageIndex::FIRST, &[0; PAGE_SIZE]),
        Err(WritePageError::NotLoading)
    );
}

#[test]
fn full_uart_exchange_installs_and_verifies_the_image() {
    let image = package_app(ImageVersion::try_new(4).unwrap(), &body()).unwrap();
    let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
    staging.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = PageIndex::try_new(page as u8).unwrap();
        assert_eq!(staging.write_page(page, bytes), Ok(()));
    }
    assert_eq!(staging.arm(lcm_protocol::crc(&image)), Ok(()));

    let mut flash = Flash::blank();
    assert_eq!(
        install(&mut staging, &mut flash, Installer::new(None)).get(),
        4
    );
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(4));
}

#[test]
fn loader_restart_at_page_50_reuses_the_armed_bridge_image() {
    let image = package_app(ImageVersion::try_new(6).unwrap(), &body()).unwrap();
    let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
    staging.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = PageIndex::try_new(page as u8).unwrap();
        assert_eq!(staging.write_page(page, bytes), Ok(()));
    }
    staging.arm(lcm_protocol::crc(&image)).unwrap();

    let mut flash = Flash::blank();
    let mut transfer = Installer::new(None);
    loop {
        let (_, mut response) = request_page(&mut staging, &transfer);
        let step = transfer.accept_in_place(&mut flash, &mut response);
        match step {
            InstallStep::Request(page) if page == PageIndex::try_new(51).unwrap() => break,
            InstallStep::Request(_) => {}
            other => panic!("transfer did not reach page 50: {other:?}"),
        }
    }

    // The LCM loses its state; the ESC keeps the armed image and a partial
    // flash slot. A fresh loader must start again at the manifest page.
    transfer = Installer::new(None);
    assert_eq!(transfer.requested_page(), update::MANIFEST_PAGE_INDEX);
    assert_eq!(install(&mut staging, &mut flash, transfer).get(), 6);
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(6));
}

#[test]
fn persistent_fallback_can_install_v5_then_downgrade_to_known_good_v2() {
    let v5 = support::fallback(5);
    let v2 = support::fallback(2);
    let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
    assert_eq!(staging.arm_fallback(v5, lcm_protocol::crc(v5)), Ok(()));
    let mut flash = Flash::blank();
    assert_eq!(
        install(&mut staging, &mut flash, Installer::new(None)).get(),
        5
    );
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(5));

    assert_eq!(staging.arm_fallback(v2, lcm_protocol::crc(v2)), Ok(()));
    assert_eq!(
        install(&mut staging, &mut flash, Installer::new(None)).get(),
        2
    );
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(2));
}

#[test]
fn in_place_initialization_reports_exact_buffer_and_metadata_sizes() {
    let staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
    let staging_size = core::mem::size_of::<StagedImage>();
    let image_size = core::mem::size_of::<[u8; APP_SLOT_SIZE]>();
    let metadata_size = staging_size - image_size;
    println!(
        "StagedImage size: {staging_size} bytes; image: {image_size} bytes; metadata overhead: {metadata_size} bytes"
    );
    assert_eq!(image_size, 14_336);
    assert!(metadata_size <= 48);
    assert_eq!(staging.armed_generation(), None);
}

#[cfg(not(target_arch = "arm"))]
mod prop_tests {
    use super::*;
    use proptest::collection::vec;
    use proptest::prelude::*;

    fn body_with_fill(fill: u8, salt: u8) -> [u8; 256] {
        let mut body = [fill; 256];
        for (i, slot) in body[208..].iter_mut().enumerate() {
            *slot = fill ^ salt.wrapping_add(u8::try_from(i).unwrap_or(0));
        }
        body[..update::APP_MARKER_LEN].copy_from_slice(update::APP_MARKER);
        body[update::APP_CODE_OFFSET..update::APP_CODE_OFFSET + 2].copy_from_slice(&[0xfe, 0xe7]);
        body
    }

    fn upload_in_order(staging: &mut StagedImage, image: &[u8; APP_SLOT_SIZE], order: &[u8]) {
        staging.begin();
        for &raw in order {
            let page = PageIndex::try_new(raw).unwrap();
            let start = usize::from(raw) * PAGE_SIZE;
            let bytes = <&[u8; PAGE_SIZE]>::try_from(&image[start..start + PAGE_SIZE]).unwrap();
            assert_eq!(staging.write_page(page, bytes), Ok(()));
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        #[test]
        fn full_uart_install_roundtrips_for_arbitrary_versions_and_page_orders(
            raw_version in prop_oneof![1_u32..=50, 1_u32..=u32::MAX],
            fill in any::<u8>(),
            salt in any::<u8>(),
            order in Just((0..APP_PAGES_U8).collect::<Vec<_>>()).prop_shuffle(),
        ) {
            let version = ImageVersion::try_new(raw_version).unwrap();
            let image = package_app(version, &body_with_fill(fill, salt)).unwrap();
            let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
            upload_in_order(&mut staging, &image, &order);
            prop_assert_eq!(staging.arm(lcm_protocol::crc(&image)), Ok(()));

            let mut flash = Flash::blank();
            let installed = install(&mut staging, &mut flash, Installer::new(None));
            prop_assert_eq!(installed, version);
            prop_assert_eq!(verify_app(&flash.bytes), Some(version));
            prop_assert_eq!(&flash.bytes[..], &image[..]);
        }

        #[test]
        fn loader_restart_at_arbitrary_page_recovers_with_armed_bridge(
            raw_version in 1_u32..=100,
            fill in any::<u8>(),
            restart_at in 1_u8..APP_PAGES_U8,
            second_restart_at in proptest::option::of(1_u8..APP_PAGES_U8),
        ) {
            let version = ImageVersion::try_new(raw_version).unwrap();
            let image = package_app(version, &body_with_fill(fill, 0x55)).unwrap();
            let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
            let order: Vec<u8> = (0..APP_PAGES_U8).collect();
            upload_in_order(&mut staging, &image, &order);
            prop_assert_eq!(staging.arm(lcm_protocol::crc(&image)), Ok(()));

            let mut flash = Flash::blank();
            let mut transfer = Installer::new(None);
            let mut targets = vec![restart_at];
            if let Some(second) = second_restart_at {
                targets.push(second);
            }
            for target in targets {
                let target_page = PageIndex::try_new(target).unwrap();
                loop {
                    let (_, mut response) = request_page(&mut staging, &transfer);
                    match transfer.accept_in_place(&mut flash, &mut response) {
                        InstallStep::Request(page) if page == target_page => break,
                        InstallStep::Request(_) => {}
                        InstallStep::Installed(_) => break,
                        other => prop_assert!(false, "unexpected step before restart: {other:?}"),
                    }
                }
                transfer = Installer::new(None);
                prop_assert_eq!(transfer.requested_page(), update::MANIFEST_PAGE_INDEX);
            }

            prop_assert_eq!(install(&mut staging, &mut flash, transfer), version);
            prop_assert_eq!(verify_app(&flash.bytes), Some(version));
            prop_assert_eq!(&flash.bytes[..], &image[..]);
        }

        #[test]
        fn fallback_sequences_install_upgrades_and_downgrades(
            versions in vec(1u8..=5, 2..=8),
        ) {
            let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
            let mut flash = Flash::blank();
            for raw_version in versions {
                let version = ImageVersion::try_new(u32::from(raw_version)).unwrap();
                let image = support::fallback(raw_version);
                prop_assert_eq!(staging.arm_fallback(image, lcm_protocol::crc(image)), Ok(()));
                let installed = install(&mut staging, &mut flash, Installer::new(None));
                prop_assert_eq!(installed, version);
                prop_assert_eq!(verify_app(&flash.bytes), Some(version));
                prop_assert_eq!(&flash.bytes[..], &image[..]);
            }
        }

        #[test]
        fn corrupted_request_or_unrecorded_final_page_blocks_confirmation(
            raw_version in 1_u32..=100,
            corrupt_byte in 0_usize..REQUEST_LEN,
            corrupt_xor in 1_u8..=u8::MAX,
        ) {
            let version = ImageVersion::try_new(raw_version).unwrap();
            let image = package_app(version, &body_with_fill(0x7a, 0x11)).unwrap();
            let mut staging = Box::pin_with(StagedImage::init_in_place()).unwrap();
            let order: Vec<u8> = (0..APP_PAGES_U8).collect();
            upload_in_order(&mut staging, &image, &order);
            prop_assert_eq!(staging.arm(lcm_protocol::crc(&image)), Ok(()));

            let mut flash = Flash::blank();
            let mut transfer = Installer::new(None);
            let mut response = [0_u8; RESPONSE_LEN];

            // Corrupted request frame must be ignored.
            let mut bad_req = [0_u8; REQUEST_LEN];
            transfer.request_into(&mut bad_req);
            bad_req[corrupt_byte] ^= corrupt_xor;
            if vesc_protocol::parse_short_frame(&bad_req)
                .and_then(update::decode_request_payload)
                .is_none()
            {
                prop_assert_eq!(handle_frame(&mut staging, &bad_req, &mut response), FrameStatus::Ignored);
            }

            // Deliver all pages, withholding record_response_sent on the last page.
            let mut held: Option<(lcm_bridge::staging::SessionGen, PageIndex)> = None;
            loop {
                let mut req = [0_u8; REQUEST_LEN];
                transfer.request_into(&mut req);
                let FrameStatus::Response { generation, page } =
                    handle_frame(&mut staging, &req, &mut response)
                else {
                    return Err(TestCaseError::fail("expected Response frame"));
                };
                if let Some((prev_gen, prev_page)) = held.replace((generation, page)) {
                    prop_assert!(staging.record_response_sent(prev_gen, prev_page));
                }
                match transfer.accept_in_place(&mut flash, &mut response) {
                    InstallStep::Request(_) => {}
                    InstallStep::Installed(installed) => {
                        prop_assert_eq!(installed, version);
                        break;
                    }
                    other => prop_assert!(false, "unexpected step: {other:?}"),
                }
            }

            let mut confirm = [0_u8; update::CONFIRM_LEN];
            prop_assert!(transfer.confirmation_into(&mut confirm));
            prop_assert_eq!(handle_frame(&mut staging, &confirm, &mut response), FrameStatus::Ignored);
            let (last_gen, last_page) = held.expect("must have withheld final page");
            prop_assert!(staging.record_response_sent(last_gen, last_page));
            let confirmed = matches!(
                handle_frame(&mut staging, &confirm, &mut response),
                FrameStatus::Confirmed { .. }
            );
            prop_assert!(confirmed, "expected Confirmed after final page recorded");
        }
    }
}
