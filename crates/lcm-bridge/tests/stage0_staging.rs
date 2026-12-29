//! Stage 0 bridge and loader interoperability coverage.

use std::boxed::Box;
use vescpkg_rs::pin_init::PtrPinWith;

use lcm_bridge::staging::{ArmError, FrameStatus, Stage0Staging, WritePageError};
use lcm_protocol::recovery::PAGE_SIZE;
use lcm_protocol::stage0::{
    self, APP_BODY_SIZE, APP_PAGES_U8, APP_SLOT_SIZE, DONE_PAGE_INDEX, FRAME_PREFIX, ImageVersion,
    REQUEST_LEN, RESPONSE_LEN, Stage0PageIndex, Stage0Step, Stage0Storage, Stage0Transfer,
    package_stage0_app, verify_app,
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

impl Stage0Storage for Flash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.bytes
    }

    fn replace_page(&mut self, page: Stage0PageIndex, data: &[u8; PAGE_SIZE]) -> bool {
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
    // The Stage 0 loader requires INITIAL_MSP, PVAPP003 marker at offset 192,
    // and an odd reset vector into the body after the marker.
    let mut body = [0xff; 208];
    body[..4].copy_from_slice(&0x2000_0800_u32.to_le_bytes());
    body[4..8].copy_from_slice(&(stage0::APP_BASE + 201).to_le_bytes());
    body[192..200].copy_from_slice(stage0::STAGE1_APP_MARKER);
    body
}

fn request_page(
    bridge: &mut Stage0Staging,
    transfer: &Stage0Transfer,
) -> ([u8; REQUEST_LEN], [u8; RESPONSE_LEN]) {
    let mut request = [0; REQUEST_LEN];
    transfer.request_into(&mut request);
    let mut response = [0; RESPONSE_LEN];
    let FrameStatus::Response { generation, page } = bridge.handle_frame(&request, &mut response)
    else {
        panic!("expected Stage 0 response frame");
    };
    assert!(bridge.record_response_sent(generation, page));
    (request, response)
}

fn install(
    bridge: &mut Stage0Staging,
    flash: &mut Flash,
    mut transfer: Stage0Transfer,
) -> ImageVersion {
    loop {
        let (request, mut response) = request_page(bridge, &transfer);
        match transfer.accept_in_place(flash, &mut response) {
            Stage0Step::Request(_) => {}
            Stage0Step::Installed(version) => {
                let mut confirm = [0; stage0::CONFIRM_LEN];
                assert!(transfer.confirmation_into(&mut confirm));
                assert!(matches!(
                    bridge.handle_frame(&confirm, &mut [0; stage0::RESPONSE_LEN]),
                    FrameStatus::Confirmed { .. }
                ));
                return version;
            }
            step => panic!(
                "unexpected Stage 0 transfer result: {step:?}; request={request:?}; response header={:?}",
                &response[..13]
            ),
        }
    }
}

#[test]
fn staging_constants_match_stage0_wire_and_flash_layout() {
    assert_eq!(APP_SLOT_SIZE, 13_824);
    assert_eq!(PAGE_SIZE, 128);
    assert_eq!(usize::from(APP_PAGES_U8), 108);
    assert_eq!(FRAME_PREFIX, [36, 0xf5, b'P', b'V', 3]);
    assert_eq!(REQUEST_LEN, 16);
    assert_eq!(RESPONSE_LEN, 144);
    assert_eq!(stage0::CONFIRM_LEN, 16);
    assert_eq!(DONE_PAGE_INDEX, 0xff);
    assert_eq!(APP_BODY_SIZE + PAGE_SIZE, APP_SLOT_SIZE);
    let _ = stage0::MANIFEST_PAGE_INDEX;
}

#[test]
fn all_pages_are_required_and_both_crcs_must_match() {
    let image = package_stage0_app(ImageVersion::try_new(3).unwrap(), &body()).unwrap();
    let crc32 = crc32_ieee(&image);
    let crc16 = lcm_protocol::crc(&image);

    for missing in 0..usize::from(APP_PAGES_U8) {
        let mut staging = Box::pin_with(Stage0Staging::init_in_place()).unwrap();
        staging.begin();
        for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
            if page != missing {
                let page = Stage0PageIndex::try_new(page as u8).unwrap();
                assert_eq!(staging.write_page(page, bytes), Ok(()));
            }
        }
        assert_eq!(staging.arm(crc32, crc16), Err(ArmError::IncompletePages));
    }

    let mut staging = Box::pin_with(Stage0Staging::init_in_place()).unwrap();
    staging.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = Stage0PageIndex::try_new(page as u8).unwrap();
        assert_eq!(staging.write_page(page, bytes), Ok(()));
    }
    assert_eq!(staging.arm(0, crc16), Err(ArmError::CrcMismatch));
    assert_eq!(staging.arm(crc32, 0), Err(ArmError::CrcMismatch));
    assert_eq!(staging.arm(crc32, crc16), Ok(()));
    assert_eq!(
        staging.write_page(Stage0PageIndex::FIRST, &[0; PAGE_SIZE]),
        Err(WritePageError::NotLoading)
    );
}

#[test]
fn full_uart_exchange_installs_and_verifies_the_image() {
    let image = package_stage0_app(ImageVersion::try_new(4).unwrap(), &body()).unwrap();
    let mut staging = Box::pin_with(Stage0Staging::init_in_place()).unwrap();
    staging.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = Stage0PageIndex::try_new(page as u8).unwrap();
        assert_eq!(staging.write_page(page, bytes), Ok(()));
    }
    assert_eq!(
        staging.arm(crc32_ieee(&image), lcm_protocol::crc(&image)),
        Ok(())
    );

    let mut flash = Flash::blank();
    assert_eq!(
        install(&mut staging, &mut flash, Stage0Transfer::new(None)).get(),
        4
    );
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(4));
}

#[test]
fn loader_restart_at_page_50_reuses_the_armed_bridge_image() {
    let image = package_stage0_app(ImageVersion::try_new(6).unwrap(), &body()).unwrap();
    let mut staging = Box::pin_with(Stage0Staging::init_in_place()).unwrap();
    staging.begin();
    for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = Stage0PageIndex::try_new(page as u8).unwrap();
        assert_eq!(staging.write_page(page, bytes), Ok(()));
    }
    staging
        .arm(crc32_ieee(&image), lcm_protocol::crc(&image))
        .unwrap();

    let mut flash = Flash::blank();
    let mut transfer = Stage0Transfer::new(None);
    loop {
        let (_, mut response) = request_page(&mut staging, &transfer);
        let step = transfer.accept_in_place(&mut flash, &mut response);
        match step {
            Stage0Step::Request(page) if page == Stage0PageIndex::try_new(51).unwrap() => break,
            Stage0Step::Request(_) => {}
            other => panic!("transfer did not reach page 50: {other:?}"),
        }
    }

    // The LCM loses its state; the ESC keeps the armed image and a partial
    // flash slot. A fresh loader must start again at the manifest page.
    transfer = Stage0Transfer::new(None);
    assert_eq!(transfer.requested_page(), stage0::MANIFEST_PAGE_INDEX);
    assert_eq!(install(&mut staging, &mut flash, transfer).get(), 6);
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(6));
}

#[test]
fn persistent_fallback_can_install_v5_then_downgrade_to_known_good_v2() {
    let v5 = package_stage0_app(ImageVersion::try_new(5).unwrap(), &body()).unwrap();
    let v2 = package_stage0_app(ImageVersion::try_new(2).unwrap(), &body()).unwrap();
    let v5 = Box::leak(Box::new(v5));
    let v2 = Box::leak(Box::new(v2));
    let mut staging = Box::pin_with(Stage0Staging::init_in_place()).unwrap();
    assert_eq!(
        staging.arm_fallback(v5, crc32_ieee(v5), lcm_protocol::crc(v5)),
        Ok(())
    );
    let mut flash = Flash::blank();
    assert_eq!(
        install(&mut staging, &mut flash, Stage0Transfer::new(None)).get(),
        5
    );
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(5));

    assert_eq!(
        staging.arm_fallback(v2, crc32_ieee(v2), lcm_protocol::crc(v2)),
        Ok(())
    );
    assert_eq!(
        install(&mut staging, &mut flash, Stage0Transfer::new(None)).get(),
        2
    );
    assert_eq!(verify_app(&flash.bytes).map(ImageVersion::get), Some(2));
}

#[test]
fn in_place_initialization_reports_exact_buffer_and_metadata_sizes() {
    let staging = Box::pin_with(Stage0Staging::init_in_place()).unwrap();
    let staging_size = core::mem::size_of::<Stage0Staging>();
    let image_size = core::mem::size_of::<[u8; APP_SLOT_SIZE]>();
    let metadata_size = staging_size - image_size;
    println!(
        "Stage0Staging size: {staging_size} bytes; image: {image_size} bytes; metadata overhead: {metadata_size} bytes"
    );
    assert_eq!(image_size, 13_824);
    assert!(metadata_size <= 48);
    assert_eq!(staging.armed_generation(), None);
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}
