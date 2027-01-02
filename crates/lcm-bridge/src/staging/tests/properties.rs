use super::*;
use proptest::collection::vec;
use proptest::prelude::*;
use std::collections::BTreeSet;

fn page_idx(raw: u8) -> update::PageIndex {
    update::PageIndex::try_new(raw).unwrap()
}

fn version_strategy() -> impl Strategy<Value = u32> {
    prop_oneof![
        1..=20_u32,
        Just(u32::MAX),
        Just(u32::MAX - 1),
        1_u32..=u32::MAX,
    ]
}

fn page_bytes(fill: u8, salt: u8) -> [u8; PAGE_SIZE] {
    let mut out = [fill; PAGE_SIZE];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = fill ^ salt.wrapping_add(u8::try_from(i).unwrap_or(0));
    }
    out
}

fn confirm_frame(version: u32) -> [u8; update::CONFIRM_LEN] {
    request(update::DONE_PAGE_INDEX, version)
}

#[derive(Clone, Debug)]
enum Op {
    Begin,
    WritePage {
        page: u8,
        fill: u8,
        salt: u8,
    },
    Arm {
        valid_crc: bool,
        xor_crc: u16,
    },
    ArmValidCurrentImage,
    ArmFallback {
        version: u8,
        valid_crc: bool,
    },
    Reset,
    Request {
        page: u8,
        current_version: u32,
    },
    Confirm {
        matching_version: bool,
        other_version: u32,
    },
    Garbage(std::vec::Vec<u8>),
    RecordSent {
        gen_pick: u8,
        page: u8,
    },
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => Just(Op::Begin),
        8 => (0..update::APP_PAGES_U8, any::<u8>(), any::<u8>())
            .prop_map(|(page, fill, salt)| Op::WritePage { page, fill, salt }),
        3 => (any::<bool>(), 1_u16..=u16::MAX)
            .prop_map(|(valid_crc, xor_crc)| Op::Arm { valid_crc, xor_crc }),
        3 => Just(Op::ArmValidCurrentImage),
        1 => (1u8..=5, any::<bool>()).prop_map(
            |(version, valid_crc)| Op::ArmFallback { version, valid_crc }
        ),
        2 => Just(Op::Reset),
        6 => (0..update::APP_PAGES_U8, any::<u32>())
            .prop_map(|(page, current_version)| Op::Request { page, current_version }),
        3 => (any::<bool>(), any::<u32>()).prop_map(|(matching_version, other_version)| {
            Op::Confirm {
                matching_version,
                other_version,
            }
        }),
        2 => vec(any::<u8>(), 0..32).prop_map(Op::Garbage),
        6 => (0_u8..3, 0..update::APP_PAGES_U8)
            .prop_map(|(gen_pick, page)| Op::RecordSent { gen_pick, page }),
    ]
}

#[derive(Clone, Debug)]
enum ModelPhase {
    Idle,
    Loading {
        received: BTreeSet<u8>,
    },
    Armed {
        expected_version: u32,
        served: BTreeSet<u8>,
        image: std::boxed::Box<[u8; update::APP_SLOT_SIZE]>,
        fallback: bool,
        sending: bool,
    },
    Done,
}

fn fill_all_pages(
    staging: &mut StagedImage,
    model_buf: &mut [u8; update::APP_SLOT_SIZE],
    image: &[u8; update::APP_SLOT_SIZE],
) {
    staging.begin();
    for (idx, chunk) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
        let page = page_idx(u8::try_from(idx).unwrap());
        assert_eq!(staging.write_page(page, chunk), Ok(()));
        let start = idx * PAGE_SIZE;
        model_buf[start..start + PAGE_SIZE].copy_from_slice(chunk);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn page_bitmap_matches_btreeset_model_under_duplicates(
        pages in vec(0..update::APP_PAGES_U8, 0..400),
    ) {
        let mut bitmap = PageBitmap::EMPTY;
        let mut model = BTreeSet::new();
        for raw in pages {
            let page = page_idx(raw);
            let already = model.contains(&raw);
            prop_assert_eq!(bitmap.contains(page), already);
            bitmap.mark(page);
            model.insert(raw);
            prop_assert!(bitmap.contains(page));
            prop_assert_eq!(usize::from(bitmap.count()), model.len());
            prop_assert_eq!(bitmap.is_complete(), model.len() == usize::from(update::APP_PAGES_U8));
        }
        for raw in 0..update::APP_PAGES_U8 {
            prop_assert_eq!(bitmap.contains(page_idx(raw)), model.contains(&raw));
        }
    }

    #[test]
    fn arm_checks_generated_crc_and_rejects_corrupted_images(
        version in version_strategy(),
        fill in any::<u8>(),
        bad_crc_delta in 1_u16..=u16::MAX,
        corrupt_index in 0..update::APP_SLOT_SIZE,
        corrupt_xor in 1_u8..=u8::MAX,
    ) {
        let image = valid_image(version, fill);
        let good_crc = lcm_protocol::crc(&image);
        let bad_crc = good_crc ^ bad_crc_delta;
        let mut transfer = StagedImage::new();
        upload(&mut transfer, &image, None);
        prop_assert_eq!(transfer.arm(bad_crc), Err(ArmError::CrcMismatch));
        prop_assert_eq!(transfer.armed_generation(), None);
        prop_assert_eq!(transfer.arm(good_crc), Ok(()));
        prop_assert_eq!(transfer.armed_generation(), Some(transfer.generation()));

        // Flipping any byte with recomputed CRC must either fail InvalidImage
        // (manifest/vector/body CRC) or stay consistent with update::verify_app.
        let mut mutated = image;
        mutated[corrupt_index] ^= corrupt_xor;
        let mut transfer2 = StagedImage::new();
        upload(&mut transfer2, &mutated, None);
        let arm_res = transfer2.arm(lcm_protocol::crc(&mutated));
        if update::verify_app(&mutated).is_some() {
            prop_assert_eq!(arm_res, Ok(()));
        } else {
            prop_assert_eq!(arm_res, Err(ArmError::InvalidImage));
            prop_assert_eq!(transfer2.armed_generation(), None);
        }

        // A uniform fill image with valid CRC must always fail manifest/vector verification.
        let junk = [fill; update::APP_SLOT_SIZE];
        let mut junk_transfer = StagedImage::new();
        upload(&mut junk_transfer, &junk, None);
        prop_assert_eq!(
            junk_transfer.arm(lcm_protocol::crc(&junk)),
            Err(ArmError::InvalidImage)
        );
        prop_assert_eq!(junk_transfer.armed_generation(), None);
    }

    #[test]
    fn upload_arbitrary_order_with_overwrites_last_write_wins(
        version in version_strategy(),
        fill in any::<u8>(),
        perm in Just((0..update::APP_PAGES_U8).collect::<std::vec::Vec<_>>()).prop_shuffle(),
        overwrites in vec((0..update::APP_PAGES_U8, any::<u8>(), any::<u8>()), 0..40),
    ) {
        let image = valid_image(version, fill);
        let mut transfer = StagedImage::new();
        transfer.begin();

        // Write noise overwrites first, then write the valid image in shuffled order.
        for (raw, f, s) in overwrites {
            prop_assert_eq!(transfer.write_page(page_idx(raw), &page_bytes(f, s)), Ok(()));
        }
        for raw in perm {
            let start = usize::from(raw) * PAGE_SIZE;
            let bytes = <&[u8; PAGE_SIZE]>::try_from(&image[start..start + PAGE_SIZE]).unwrap();
            prop_assert_eq!(transfer.write_page(page_idx(raw), bytes), Ok(()));
        }

        prop_assert_eq!(transfer.arm(lcm_protocol::crc(&image)), Ok(()));
        let generation = transfer.generation();
        let mut response = [0_u8; update::RESPONSE_LEN];
        for raw in 0..update::APP_PAGES_U8 {
            let page = page_idx(raw);
            prop_assert_eq!(
                handle_frame(&mut transfer, &request(raw, 1), &mut response),
                FrameStatus::Response { generation, page }
            );
            let payload = vesc_protocol::parse_short_frame(&response).unwrap();
            let start = usize::from(raw) * PAGE_SIZE;
            prop_assert_eq!(&payload[update::REQUEST_PAYLOAD_LEN..], &image[start..start + PAGE_SIZE]);
        }
    }

    #[test]
    fn staging_state_machine_matches_reference_model(
        ops in vec(op_strategy(), 1..60),
    ) {
        let mut staging = StagedImage::new();
        let mut phase = ModelPhase::Idle;
        let mut gen_num = 0_u32;
        let mut staged_bytes = std::boxed::Box::new([0_u8; update::APP_SLOT_SIZE]);
        let mut stale_gens: std::vec::Vec<SessionGen> = std::vec::Vec::new();

        for op in ops {
            let cur_gen = SessionGen(gen_num);
            match op {
                Op::Begin => {
                    stale_gens.push(cur_gen);
                    gen_num = gen_num.wrapping_add(1);
                    let next_gen = staging.begin();
                    prop_assert_eq!(next_gen, SessionGen(gen_num));
                    phase = ModelPhase::Loading {
                        received: BTreeSet::new(),
                    };
                }
                Op::WritePage { page, fill, salt } => {
                    let data = page_bytes(fill, salt);
                    let res = staging.write_page(page_idx(page), &data);
                    if let ModelPhase::Loading { received } = &mut phase {
                        prop_assert_eq!(res, Ok(()));
                        let start = usize::from(page) * PAGE_SIZE;
                        staged_bytes[start..start + PAGE_SIZE].copy_from_slice(&data);
                        received.insert(page);
                    } else {
                        prop_assert_eq!(res, Err(WritePageError::NotLoading));
                    }
                }
                Op::Arm { valid_crc, xor_crc } => {
                    let real_crc = lcm_protocol::crc(staged_bytes.as_ref());
                    let crc = if valid_crc { real_crc } else { real_crc ^ xor_crc };
                    let res = staging.arm(crc);
                    if let ModelPhase::Loading { received } = &phase {
                        if received.len() != usize::from(update::APP_PAGES_U8) {
                            prop_assert_eq!(res, Err(ArmError::IncompletePages));
                        } else if crc != real_crc {
                            prop_assert_eq!(res, Err(ArmError::CrcMismatch));
                        } else if let Some(ver) = update::verify_app(staged_bytes.as_ref()) {
                            prop_assert_eq!(res, Ok(()));
                            phase = ModelPhase::Armed {
                                expected_version: ver.get(),
                                served: BTreeSet::new(),
                                image: staged_bytes.clone(),
                                fallback: false,
                                sending: false,
                            };
                        } else {
                            prop_assert_eq!(res, Err(ArmError::InvalidImage));
                        }
                    } else if let ModelPhase::Armed {
                        fallback: false,
                        sending: false,
                        ..
                    } = &phase
                    {
                        if crc == real_crc {
                            prop_assert_eq!(res, Ok(()));
                        } else {
                            prop_assert_eq!(res, Err(ArmError::CrcMismatch));
                        }
                    } else {
                        prop_assert_eq!(res, Err(ArmError::NotLoading));
                    }
                }
                Op::ArmValidCurrentImage => {
                    let image = valid_image(gen_num.saturating_add(1), 0x33);
                    stale_gens.push(cur_gen);
                    gen_num = gen_num.wrapping_add(1);
                    fill_all_pages(&mut staging, staged_bytes.as_mut(), &image);
                    prop_assert_eq!(staging.arm(lcm_protocol::crc(&image)), Ok(()));
                    phase = ModelPhase::Armed {
                        expected_version: gen_num,
                        served: BTreeSet::new(),
                        image: std::boxed::Box::new(image),
                        fallback: false,
                        sending: false,
                    };
                }
                Op::ArmFallback { version, valid_crc } => {
                    let img = fallback(version);
                    let crc = if valid_crc {
                        lcm_protocol::crc(img)
                    } else {
                        lcm_protocol::crc(img) ^ 0x00ff
                    };
                    let res = staging.arm_fallback(img, crc);
                    if valid_crc {
                        stale_gens.push(cur_gen);
                        gen_num = gen_num.wrapping_add(1);
                        prop_assert_eq!(res, Ok(()));
                        phase = ModelPhase::Armed {
                            expected_version: u32::from(version),
                            served: BTreeSet::new(),
                            image: std::boxed::Box::new(*img),
                            fallback: true,
                            sending: false,
                        };
                    } else {
                        prop_assert_eq!(res, Err(ArmError::CrcMismatch));
                    }
                }
                Op::Reset => {
                    stale_gens.push(cur_gen);
                    gen_num = gen_num.wrapping_add(1);
                    staging.reset();
                    phase = ModelPhase::Idle;
                }
                Op::Request {
                    page,
                    current_version,
                } => {
                    let mut resp = [0_u8; update::RESPONSE_LEN];
                    let status = handle_frame(&mut staging, &request(page, current_version), &mut resp);
                    if let ModelPhase::Armed { image, sending, .. } = &mut phase {
                        *sending = true;
                        prop_assert_eq!(
                            status,
                            FrameStatus::Response {
                                generation: SessionGen(gen_num),
                                page: page_idx(page),
                            }
                        );
                        let payload = vesc_protocol::parse_short_frame(&resp).unwrap();
                        let start = usize::from(page) * PAGE_SIZE;
                        prop_assert_eq!(
                            &payload[update::REQUEST_PAYLOAD_LEN..],
                            &image[start..start + PAGE_SIZE]
                        );
                    } else {
                        prop_assert_eq!(status, FrameStatus::Ignored);
                    }
                }
                Op::Confirm {
                    matching_version,
                    other_version,
                } => {
                    let mut resp = [0_u8; update::RESPONSE_LEN];
                    let confirm_ver = match (&phase, matching_version) {
                        (ModelPhase::Armed { expected_version, .. }, true) => *expected_version,
                        _ => other_version,
                    };
                    let status = handle_frame(&mut staging, &confirm_frame(confirm_ver), &mut resp);
                    match &phase {
                        ModelPhase::Armed {
                            expected_version,
                            served,
                            ..
                        } if confirm_ver == *expected_version
                            && served.len() == usize::from(update::APP_PAGES_U8) =>
                        {
                            stale_gens.push(SessionGen(gen_num));
                            gen_num = gen_num.wrapping_add(1);
                            prop_assert_eq!(
                                status,
                                FrameStatus::Confirmed {
                                    generation: SessionGen(gen_num),
                                }
                            );
                            phase = ModelPhase::Done;
                        }
                        _ => prop_assert_eq!(status, FrameStatus::Ignored),
                    }
                }
                Op::Garbage(bytes) => {
                    let mut resp = [0xa5_u8; update::RESPONSE_LEN];
                    if vesc_protocol::parse_short_frame(&bytes)
                        .and_then(update::decode_request_payload)
                        .is_none()
                    {
                        prop_assert_eq!(handle_frame(&mut staging, &bytes, &mut resp), FrameStatus::Ignored);
                    }
                }
                Op::RecordSent { gen_pick, page } => {
                    let chosen = match gen_pick {
                        0 => SessionGen(gen_num),
                        1 => stale_gens
                            .last()
                            .copied()
                            .unwrap_or_else(|| SessionGen(gen_num.wrapping_sub(1))),
                        _ => stale_gens
                            .first()
                            .copied()
                            .unwrap_or_else(|| SessionGen(gen_num.wrapping_add(7))),
                    };
                    let ok = staging.record_response_sent(chosen, page_idx(page));
                    match &mut phase {
                        ModelPhase::Armed { served, .. } if chosen == SessionGen(gen_num) => {
                            prop_assert!(ok);
                            served.insert(page);
                        }
                        _ => prop_assert!(!ok),
                    }
                }
            }

            // Invariants verified after every single transition.
            prop_assert_eq!(staging.generation(), SessionGen(gen_num));
            match &phase {
                ModelPhase::Armed { served, .. } => {
                    prop_assert_eq!(staging.armed_generation(), Some(SessionGen(gen_num)));
                    prop_assert_eq!(usize::from(staging.served_count()), served.len());
                }
                ModelPhase::Done => {
                    prop_assert_eq!(staging.armed_generation(), None);
                    prop_assert_eq!(staging.served_count(), update::APP_PAGES_U8);
                }
                ModelPhase::Idle | ModelPhase::Loading { .. } => {
                    prop_assert_eq!(staging.armed_generation(), None);
                    prop_assert_eq!(staging.served_count(), 0);
                }
            }
        }
    }
}
