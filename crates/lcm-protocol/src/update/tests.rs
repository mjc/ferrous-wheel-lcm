use hk32f030m::{INITIAL_MSP, PAGE_SIZE, SHIM_VECTORS_LEN};
use vesc_protocol::{LeWriter, parse_short_frame, seal_short_frame};

use super::layout::{DATA_OFFSET, MANIFEST_CRC_OFFSET};
use super::*;

const SHIM_CODE_OFFSET: usize = SHIM_VECTORS_LEN + SHIM_MARKER.len();
const SHIM_CODE_START: u32 = SHIM_BASE + 72;
const MIN_SHIM_LEN: usize = SHIM_CODE_OFFSET + 2;

fn shim_image() -> [u8; SHIM_SIZE] {
    let mut image = [0; SHIM_SIZE];
    image[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    for vector in image[4..SHIM_VECTORS_LEN].as_chunks_mut::<4>().0 {
        *vector = (SHIM_CODE_START | 1).to_le_bytes();
    }
    image[SHIM_VECTORS_LEN..SHIM_CODE_OFFSET].copy_from_slice(SHIM_MARKER);
    image
}

fn set_shim_vector(image: &mut [u8], index: usize, value: u32) {
    let offset = index * 4;
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn assert_invalid_shim_vector(image: &mut [u8], index: usize, value: u32, code_end: u32) {
    set_shim_vector(image, index, value);
    assert_eq!(
        validate_shim_image(image),
        Err(ShimImageError::InvalidVector {
            index,
            value,
            code_start: SHIM_CODE_START,
            code_end,
        })
    );
}

#[test]
fn shim_accepts_inclusive_size_and_handler_bounds() {
    let mut image = shim_image();
    assert_eq!(validate_shim_image(&image[..MIN_SHIM_LEN]), Ok(()));

    let final_halfword = SHIM_BASE + SHIM_SIZE_U32 - 2;
    set_shim_vector(&mut image, 15, final_halfword | 1);
    assert_eq!(validate_shim_image(&image), Ok(()));
}

#[test]
fn shim_accepts_an_unaligned_image_slice() {
    #[repr(align(4))]
    struct Aligned([u8; SHIM_SIZE + 1]);

    let mut storage = Aligned([0; SHIM_SIZE + 1]);
    storage.0[1..].copy_from_slice(&shim_image());
    assert_eq!(validate_shim_image(&storage.0[1..]), Ok(()));
}

#[test]
fn shim_rejects_lengths_outside_the_slot_bounds() {
    let image = shim_image();
    for len in [0, MIN_SHIM_LEN - 1] {
        assert_eq!(
            validate_shim_image(&image[..len]),
            Err(ShimImageError::InvalidLength { len })
        );
    }

    let mut oversized = [0; SHIM_SIZE + 1];
    oversized[..SHIM_SIZE].copy_from_slice(&image);
    assert_eq!(
        validate_shim_image(&oversized),
        Err(ShimImageError::InvalidLength { len: SHIM_SIZE + 1 })
    );
}

#[test]
fn shim_rejects_wrong_initial_msp() {
    let mut image = shim_image();
    let actual = INITIAL_MSP - 4;
    set_shim_vector(&mut image, 0, actual);
    assert_eq!(
        validate_shim_image(&image),
        Err(ShimImageError::InvalidInitialMsp { actual })
    );
}

#[test]
fn shim_rejects_mismatch_at_every_marker_byte() {
    for offset in SHIM_VECTORS_LEN..SHIM_CODE_OFFSET {
        let mut image = shim_image();
        image[offset] ^= 1;
        assert_eq!(
            validate_shim_image(&image),
            Err(ShimImageError::MarkerMismatch)
        );
    }
}

#[test]
fn shim_rejects_non_thumb_reset_vector() {
    let mut image = shim_image();
    assert_invalid_shim_vector(
        &mut image[..MIN_SHIM_LEN],
        1,
        SHIM_CODE_START,
        SHIM_CODE_START,
    );
}

#[test]
fn shim_rejects_targets_in_the_vector_table_or_marker() {
    let mut image = shim_image();
    for target in [SHIM_BASE + 62, SHIM_CODE_START - 2] {
        assert_invalid_shim_vector(&mut image[..MIN_SHIM_LEN], 1, target | 1, SHIM_CODE_START);
    }
}

#[test]
fn shim_rejects_targets_without_room_for_a_complete_halfword() {
    let mut image = shim_image();
    let target = SHIM_CODE_START + 2;
    // At the minimum length this target is image_end. With one trailing byte
    // it is image_end - 1. Both targets are halfword aligned.
    assert_invalid_shim_vector(&mut image[..MIN_SHIM_LEN], 1, target | 1, SHIM_CODE_START);
    assert_invalid_shim_vector(
        &mut image[..MIN_SHIM_LEN + 1],
        1,
        target | 1,
        SHIM_CODE_START + 1,
    );
}

#[test]
fn shim_checks_every_non_reset_handler() {
    for index in 2..16 {
        let mut image = shim_image();
        assert_invalid_shim_vector(
            &mut image[..MIN_SHIM_LEN],
            index,
            SHIM_CODE_START,
            SHIM_CODE_START,
        );
    }
}

fn body() -> [u8; MIN_APP_LEN] {
    let mut b = [0xff; MIN_APP_LEN];
    b[..APP_MARKER_LEN].copy_from_slice(APP_MARKER);
    b[APP_MARKER_LEN..].copy_from_slice(&[0xfe, 0xe7]);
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

impl Storage for Flash {
    fn app_slot(&self) -> &[u8; APP_SLOT_SIZE] {
        &self.bytes
    }

    fn replace_page(&mut self, p: PageIndex, d: &[u8; PAGE_SIZE]) -> bool {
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
fn install_and_downgrade_roundtrip() {
    let b = body();
    let image = package_app(ImageVersion::try_new(4).unwrap(), &b).unwrap();
    assert_eq!(verify_app(&image).unwrap().get(), 4);
    let mut flash = Flash {
        bytes: [0xff; APP_SLOT_SIZE],
        fail_at: None,
        writes: 0,
    };
    let mut t = Installer::new(None);
    let mut r = response(
        MANIFEST_PAGE_INDEX,
        0,
        image[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(
        t.accept_in_place(&mut flash, &mut r),
        InstallStep::Request(PageIndex::FIRST)
    );
    for page in 0..MANIFEST_PAGE_INDEX {
        let chunk: &[u8; PAGE_SIZE] = image
            [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
            .try_into()
            .unwrap();
        let mut r = response(page, 0, chunk);
        let s = t.accept_in_place(&mut flash, &mut r);
        if page == MANIFEST_PAGE_INDEX - 1 {
            assert_eq!(s, InstallStep::Installed(ImageVersion::try_new(4).unwrap()));
        }
    }
    let old = package_app(ImageVersion::try_new(2).unwrap(), &b).unwrap();
    let mut flash = Flash {
        bytes: image,
        fail_at: None,
        writes: 0,
    };
    let mut t = Installer::new(None);
    let mut r = response(
        MANIFEST_PAGE_INDEX,
        0,
        old[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(
        t.accept_in_place(&mut flash, &mut r),
        InstallStep::Request(PageIndex::FIRST)
    );
    for page in 0..MANIFEST_PAGE_INDEX {
        let chunk: &[u8; PAGE_SIZE] = old
            [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
            .try_into()
            .unwrap();
        let mut r = response(page, 0, chunk);
        let s = t.accept_in_place(&mut flash, &mut r);
        if page == MANIFEST_PAGE_INDEX - 1 {
            assert_eq!(s, InstallStep::Installed(ImageVersion::try_new(2).unwrap()));
        }
    }
}

#[test]
fn page_range_never_addresses_update() {
    assert_eq!(PageIndex::try_new(MANIFEST_PAGE_INDEX + 1), None);
    assert_eq!(
        PageIndex::try_new(0).unwrap().flash_page().address(),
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
    let img = package_app(ImageVersion::try_new(1).unwrap(), &body()).unwrap();
    let mut t = Installer::new(None);
    let mut r = response(
        MANIFEST_PAGE_INDEX,
        0,
        img[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(t.accept_in_place(&mut flash, &mut r), InstallStep::Failed);
}

#[test]
fn bad_frame_and_unexpected_page_retry_without_ending_transfer() {
    let image = package_app(ImageVersion::try_new(4).unwrap(), &body()).unwrap();
    let mut flash = Flash {
        bytes: [0xff; APP_SLOT_SIZE],
        fail_at: None,
        writes: 0,
    };
    let mut transfer = Installer::new(None);
    let mut manifest = response(
        MANIFEST_PAGE_INDEX,
        0,
        image[APP_BODY_SIZE..].try_into().unwrap(),
    );
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut manifest),
        InstallStep::Request(PageIndex::FIRST)
    );

    let mut corrupt = response(0, 0, image[..PAGE_SIZE].try_into().unwrap());
    corrupt[20] ^= 1;
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut corrupt),
        InstallStep::Retry
    );
    assert_eq!(flash.writes, 1);

    let mut wrong_page = response(1, 0, image[PAGE_SIZE..2 * PAGE_SIZE].try_into().unwrap());
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut wrong_page),
        InstallStep::Retry
    );
    assert_eq!(flash.writes, 1);

    let mut correct_page = response(0, 0, image[..PAGE_SIZE].try_into().unwrap());
    assert_eq!(
        transfer.accept_in_place(&mut flash, &mut correct_page),
        InstallStep::Request(PageIndex::try_new(1).unwrap())
    );
}

#[test]
fn every_pre_commit_power_cut_leaves_no_bootable_partial_image() {
    let old = package_app(ImageVersion::try_new(1).unwrap(), &body()).unwrap();
    let new = package_app(ImageVersion::try_new(2).unwrap(), &body()).unwrap();
    for failed_write in 1..=APP_PAGES_U8 {
        let mut flash = Flash {
            bytes: old,
            fail_at: Some(failed_write),
            writes: 0,
        };
        let mut transfer = Installer::new(None);
        let mut frame = response(
            MANIFEST_PAGE_INDEX,
            1,
            new[APP_BODY_SIZE..].try_into().unwrap(),
        );
        assert_eq!(
            transfer.accept_in_place(&mut flash, &mut frame),
            InstallStep::Request(PageIndex::FIRST)
        );
        for page in 0..MANIFEST_PAGE_INDEX {
            let chunk: &[u8; PAGE_SIZE] = new
                [usize::from(page) * PAGE_SIZE..(usize::from(page) + 1) * PAGE_SIZE]
                .try_into()
                .unwrap();
            let mut frame = response(page, 1, chunk);
            if transfer.accept_in_place(&mut flash, &mut frame) == InstallStep::Failed {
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
    let mut transfer = Installer::new(None);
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
fn verify_rejects_corrupt_crc_and_invalid_entry_or_marker() {
    let mut image = package_app(ImageVersion::try_new(7).unwrap(), &body()).unwrap();
    image[APP_BODY_SIZE + MANIFEST_CRC_OFFSET] ^= 1;
    assert_eq!(verify_app(&image), None);
    package_app_with_entry_into(
        ImageVersion::try_new(7).unwrap(),
        &body(),
        APP_BASE + 8, // even (non-Thumb)
        &mut image,
    )
    .unwrap();
    assert_eq!(verify_app(&image), None);
    let mut bad_body = body();
    bad_body[0] ^= 1;
    let image = package_app(ImageVersion::try_new(7).unwrap(), &bad_body).unwrap();
    assert_eq!(verify_app(&image), None);
}

#[test]
fn bl_header_roundtrip_seal_and_slot_b_manifest() {
    let mut bl = [0u8; BL_MIN_LEN + 14];
    let hdr = BlHeader {
        magic: *BL_SLOT_B_MAGIC,
        entry_pc: SLOT_B_BASE + 17,
        body_len: 0,
        bl_version: 3,
        app_start_page: BOOTLOADER_PAGES_U8,
        fnv32: 0,
    };
    bl[..BL_HEADER_LEN].copy_from_slice(&hdr.encode());
    bl[BL_HEADER_LEN..BL_HEADER_LEN + 2].copy_from_slice(&[0xfe, 0xe7]);
    let sealed = seal_bl_image(&mut bl, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE).unwrap();
    assert_eq!(sealed.body_len as usize, bl.len());
    assert_eq!(
        verify_bl_slot(&bl, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE),
        Some(SLOT_B_BASE + 17)
    );
    let slot = package_app(ImageVersion::try_new(9).unwrap(), &bl).unwrap();
    assert_eq!(verify_app(&slot).unwrap().get(), 9);
    // Corrupting a byte breaks both verify_bl_slot and verify_app.
    bl[BL_HEADER_LEN] ^= 1;
    assert_eq!(
        verify_bl_slot(&bl, BL_SLOT_B_MAGIC, SLOT_B_BASE, APP_BODY_SIZE),
        None
    );
}

#[test]
fn sender_responds_to_valid_request() {
    let image = package_app(ImageVersion::try_new(3).unwrap(), &body()).unwrap();
    let sender = Sender::new(&image).unwrap();
    let req = request(MANIFEST_PAGE_INDEX);
    let mut out = [0; RESPONSE_LEN];
    assert!(sender.respond(&req, &mut out).unwrap());
    let payload = parse_short_frame(&out).expect("valid short frame");
    assert_eq!(payload.len(), REQUEST_PAYLOAD_LEN + PAGE_SIZE);
    assert_eq!(&payload[..5], &FRAME_PREFIX);
}

#[cfg(not(target_arch = "arm"))]
mod properties;
