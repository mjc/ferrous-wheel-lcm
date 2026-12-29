use hk32f030m::{INITIAL_MSP, PAGE_SIZE, VECTORS_LEN};
use vesc_protocol::{LeWriter, parse_short_frame, seal_short_frame};

use super::layout::{CRC_OFFSET, DATA_OFFSET};
use super::*;

fn body() -> [u8; MIN_APP_LEN] {
    let mut b = [0xff; MIN_APP_LEN];
    b[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    b[4..8]
        .copy_from_slice(&(APP_BASE + u32::try_from(VECTORS_LEN + 8 + 1).unwrap()).to_le_bytes());
    b[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(STAGE1_APP_MARKER);
    b[VECTORS_LEN + 8..].copy_from_slice(&[0xfe, 0xe7]);
    b
}

fn request(page: u8) -> [u8; REQUEST_LEN] {
    let mut f = [0; REQUEST_LEN];
    let mut writer = LeWriter::new(&mut f[2..2 + REQUEST_PAYLOAD_LEN]);
    let _ = writer.write_bytes(&FRAME_PREFIX);
    let _ = writer.write_u8(0);
    let _ = writer.write_u8(page);
    let _ = writer.write_u32(0);
    assert!(seal_short_frame(&mut f));
    f
}

struct Flash {
    bytes: [u8; APP_SLOT_SIZE],
    fail_at: Option<u8>,
    writes: u8,
}

impl Stage0Storage for Flash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.bytes
    }

    fn replace_page(&mut self, p: Stage0PageIndex, d: &[u8; PAGE_SIZE]) -> bool {
        if self.fail_at == Some(self.writes) {
            return false;
        }
        self.writes += 1;
        let i = usize::from(p.as_u8()) * PAGE_SIZE;
        self.bytes[i..i + PAGE_SIZE].copy_from_slice(d);
        true
    }
}

fn response(page: u8, ver: u32, data: &[u8; PAGE_SIZE]) -> [u8; RESPONSE_LEN] {
    let mut f = [0; RESPONSE_LEN];
    let mut writer = LeWriter::new(&mut f[2..DATA_OFFSET + PAGE_SIZE]);
    let _ = writer.write_bytes(&FRAME_PREFIX);
    let _ = writer.write_u8(0);
    let _ = writer.write_u8(page);
    let _ = writer.write_u32(ver);
    let _ = writer.write_bytes(data);
    assert!(seal_short_frame(&mut f));
    f
}

#[test]
fn crc32_matches_ieee_check_value() {
    assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
}

#[test]
fn install_and_downgrade_roundtrip() {
    let b = body();
    let image = package_stage0_app(ImageVersion::try_new(4).unwrap(), &b).unwrap();
    assert_eq!(verify_app(&image).unwrap().get(), 4);
    let mut flash = Flash {
        bytes: [0xff; APP_SLOT_SIZE],
        fail_at: None,
        writes: 0,
    };
    let mut t = Stage0Transfer::new(None);
    let mut r = response(
        MANIFEST_PAGE_INDEX,
        0,
        image[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(
        t.accept_in_place(&mut flash, &mut r),
        Stage0Step::Request(Stage0PageIndex::FIRST)
    );
    for page in 0..MANIFEST_PAGE_INDEX {
        let chunk: &[u8; PAGE_SIZE] = image
            [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
            .try_into()
            .unwrap();
        let mut r = response(page, 0, chunk);
        let s = t.accept_in_place(&mut flash, &mut r);
        if page == MANIFEST_PAGE_INDEX - 1 {
            assert_eq!(s, Stage0Step::Installed(ImageVersion::try_new(4).unwrap()));
        }
    }
    let old = package_stage0_app(ImageVersion::try_new(2).unwrap(), &b).unwrap();
    let mut flash = Flash {
        bytes: image,
        fail_at: None,
        writes: 0,
    };
    let mut t = Stage0Transfer::new(None);
    let mut r = response(
        MANIFEST_PAGE_INDEX,
        0,
        old[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(
        t.accept_in_place(&mut flash, &mut r),
        Stage0Step::Request(Stage0PageIndex::FIRST)
    );
    for page in 0..MANIFEST_PAGE_INDEX {
        let chunk: &[u8; PAGE_SIZE] = old
            [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
            .try_into()
            .unwrap();
        let mut r = response(page, 0, chunk);
        let s = t.accept_in_place(&mut flash, &mut r);
        if page == MANIFEST_PAGE_INDEX - 1 {
            assert_eq!(s, Stage0Step::Installed(ImageVersion::try_new(2).unwrap()));
        }
    }
}

#[test]
fn page_range_never_addresses_stage0() {
    assert_eq!(Stage0PageIndex::try_new(MANIFEST_PAGE_INDEX + 1), None);
    assert_eq!(
        Stage0PageIndex::try_new(0).unwrap().flash_page().address(),
        APP_BASE
    );
}

#[test]
fn failed_invalidation_is_terminal() {
    let mut flash = Flash {
        bytes: [0xff; APP_SLOT_SIZE],
        fail_at: Some(0),
        writes: 0,
    };
    let img = package_stage0_app(ImageVersion::try_new(1).unwrap(), &body()).unwrap();
    let mut t = Stage0Transfer::new(None);
    let mut r = response(
        MANIFEST_PAGE_INDEX,
        0,
        img[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(t.accept_in_place(&mut flash, &mut r), Stage0Step::Failed);
}

#[test]
fn bad_frame_and_unexpected_page_retry_without_ending_transfer() {
    let image = package_stage0_app(ImageVersion::try_new(4).unwrap(), &body()).unwrap();
    let mut flash = Flash {
        bytes: [0xff; APP_SLOT_SIZE],
        fail_at: None,
        writes: 0,
    };
    let mut transfer = Stage0Transfer::new(None);
    let mut manifest = response(
        MANIFEST_PAGE_INDEX,
        0,
        image[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut manifest),
        Stage0Step::Request(Stage0PageIndex::FIRST)
    );

    let mut corrupt = response(0, 0, image[..PAGE_SIZE].try_into().unwrap());
    corrupt[20] ^= 1;
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut corrupt),
        Stage0Step::Retry
    );
    assert_eq!(flash.writes, 1);

    let mut wrong_page = response(1, 0, image[PAGE_SIZE..2 * PAGE_SIZE].try_into().unwrap());
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut wrong_page),
        Stage0Step::Retry
    );
    assert_eq!(flash.writes, 1);

    let mut correct_page = response(0, 0, image[..PAGE_SIZE].try_into().unwrap());
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut correct_page),
        Stage0Step::Request(Stage0PageIndex::try_new(1).unwrap())
    );
}

#[test]
fn every_pre_commit_power_cut_leaves_no_bootable_partial_image() {
    let old = package_stage0_app(ImageVersion::try_new(1).unwrap(), &body()).unwrap();
    let new = package_stage0_app(ImageVersion::try_new(2).unwrap(), &body()).unwrap();
    for failed_write in 1..=APP_PAGES_U8 {
        let mut flash = Flash {
            bytes: old,
            fail_at: Some(failed_write),
            writes: 0,
        };
        let mut transfer = Stage0Transfer::new(None);
        let mut frame = response(
            MANIFEST_PAGE_INDEX,
            1,
            new[APP_BODY_SIZE..].try_into().unwrap(),
        );
        assert_eq!(
            transfer.accept_in_place(&mut flash, &mut frame),
            Stage0Step::Request(Stage0PageIndex::FIRST)
        );
        for page in 0..MANIFEST_PAGE_INDEX {
            let chunk: &[u8; PAGE_SIZE] = new
                [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
                .try_into()
                .unwrap();
            let mut frame = response(page, 1, chunk);
            if transfer.accept_in_place(&mut flash, &mut frame) == Stage0Step::Failed {
                break;
            }
        }
        assert_eq!(flash.writes, failed_write);
        assert_eq!(
            verify_app(&flash.bytes),
            None,
            "failed write {failed_write}"
        );
    }
    let mut flash = Flash {
        bytes: old,
        fail_at: None,
        writes: 0,
    };
    let mut transfer = Stage0Transfer::new(None);
    let mut frame = response(
        MANIFEST_PAGE_INDEX,
        1,
        new[APP_BODY_SIZE..].try_into().unwrap(),
    );
    let _ = transfer.accept_in_place(&mut flash, &mut frame);
    for page in 0..MANIFEST_PAGE_INDEX {
        let chunk: &[u8; PAGE_SIZE] = new
            [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
            .try_into()
            .unwrap();
        let mut frame = response(page, 1, chunk);
        let _ = transfer.accept_in_place(&mut flash, &mut frame);
    }
    assert_eq!(verify_app(&flash.bytes).unwrap().get(), 2);
}

#[test]
fn verify_rejects_corrupt_crc_and_invalid_vectors() {
    let mut image = package_stage0_app(ImageVersion::try_new(7).unwrap(), &body()).unwrap();
    image[APP_BODY_SIZE + CRC_OFFSET] ^= 1;
    assert_eq!(verify_app(&image), None);
    let mut bad_body = body();
    bad_body[4] &= !1;
    let image = package_stage0_app(ImageVersion::try_new(7).unwrap(), &bad_body).unwrap();
    assert_eq!(verify_app(&image), None);
}

#[test]
fn sender_responds_to_valid_request() {
    let image = package_stage0_app(ImageVersion::try_new(3).unwrap(), &body()).unwrap();
    let sender = Stage0Sender::new(image).unwrap();
    let req = request(MANIFEST_PAGE_INDEX);
    let mut out = [0; RESPONSE_LEN];
    assert!(sender.respond(&req, &mut out).unwrap());
    let payload = parse_short_frame(&out).expect("valid short frame");
    assert_eq!(payload.len(), REQUEST_PAYLOAD_LEN + PAGE_SIZE);
    assert_eq!(&payload[..5], &FRAME_PREFIX);
}
