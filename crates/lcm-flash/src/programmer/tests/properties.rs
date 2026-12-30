use super::*;
use crate::chip::{
    EEPROM_END, EEPROM_START, FLASH_BASE, FLASH_END, OPT_BYTES_BASE, OPT_BYTES_WORD_END,
    PERIPH_START, SRAM_BASE, SYSTEM_MEM_START,
};
use proptest::prelude::*;

fn chunk_addr_strategy() -> impl Strategy<Value = u64> {
    let anchors: Vec<u64> = vec![
        0,
        u64::from(FLASH_BASE),
        u64::from(FLASH_END),
        u64::from(EEPROM_START),
        u64::from(EEPROM_END),
        u64::from(SYSTEM_MEM_START),
        u64::from(OPT_BYTES_BASE),
        u64::from(OPT_BYTES_WORD_END),
        u64::from(SRAM_BASE),
        u64::from(PERIPH_START),
        u64::MAX,
    ];
    prop_oneof![
        4 => (prop::sample::select(anchors), -32i64..=32i64)
            .prop_map(|(a, d)| a.saturating_add_signed(d)),
        1 => any::<u64>(),
    ]
}

fn stlink_pid_strategy() -> impl Strategy<Value = u16> {
    prop::sample::select(vec![
        0x3742u16, 0x3748, 0x374a, 0x374b, 0x374e, 0x374f, 0x3752, 0x3753, 0x3754, 0x3757,
    ])
}

fn serial_strategy() -> impl Strategy<Value = String> {
    "[A-Z0-9]{1,24}"
}

fn option_bytes_strategy() -> impl Strategy<Value = OptionBytes> {
    let obr = prop_oneof![
        3 => Just(0u32),
        1 => Just(OBR_OPTERR),
        1 => Just(OBR_RDPRT1),
        1 => Just(OBR_RDPRT2),
        1 => any::<u32>(),
    ];
    let ob0 = prop_oneof![
        3 => Just(0x00ff_55aau32),
        1 => Just(0x00ff_33ccu32),
        1 => Just(0xffff_ffffu32),
        1 => any::<u32>(),
    ];
    (
        obr,
        ob0,
        any::<u32>(),
        any::<u32>(),
        any::<u32>(),
        any::<u32>(),
        any::<u32>(),
    )
        .prop_map(|(obr, ob0, ob1, ob2, ob3, ob4, ob5)| OptionBytes {
            obr,
            words: [ob0, ob1, ob2, ob3, ob4, ob5],
        })
}

fn make_image(pattern: u8, flip_at: Option<usize>) -> Vec<u8> {
    let mut v = vec![pattern; FLASH_SIZE];
    if let Some(idx) = flip_at {
        v[idx] ^= 0x55;
    }
    v
}

struct ModelFake {
    bytes: Vec<u8>,
    protection: u32,
    option_bytes: OptionBytes,
    mutate_ob_on_program: Option<OptionBytes>,
    corrupt_byte_on_program: Option<usize>,
    halted: bool,
    writes: usize,
    resets: usize,
}

impl FlashDevice for ModelFake {
    fn read_flash(&mut self) -> Result<Vec<u8>> {
        Ok(self.bytes.clone())
    }
    fn protection(&mut self) -> Result<u32> {
        assert!(self.halted);
        Ok(self.protection)
    }
    fn option_bytes(&mut self) -> Result<OptionBytes> {
        assert!(self.halted);
        Ok(self.option_bytes)
    }
    fn halt(&mut self) -> Result<()> {
        self.halted = true;
        Ok(())
    }
    fn program(&mut self, image: &[u8]) -> Result<()> {
        self.writes += 1;
        self.bytes.copy_from_slice(image);
        if let Some(idx) = self.corrupt_byte_on_program {
            self.bytes[idx] ^= 1;
        }
        if let Some(next_ob) = self.mutate_ob_on_program {
            self.option_bytes = next_ob;
        }
        Ok(())
    }
    fn reset_after_verify(&mut self) -> Result<()> {
        self.resets += 1;
        Ok(())
    }
}

fn is_valid_ob(ob: OptionBytes) -> bool {
    (ob.obr & (OBR_RDPRT2 | OBR_RDPRT1 | OBR_OPTERR)) == 0
        && (ob.words[0] & 0xffff) == hk32f030m::regs::RDP_UNLOCKED_HALFWORD
}

#[derive(Clone, Debug)]
struct ProbeSpec {
    is_stlink: bool,
    vid: u16,
    pid: u16,
    serial: Option<String>,
    interface: Option<u8>,
    accessible: bool,
}

fn probe_spec_strategy() -> impl Strategy<Value = ProbeSpec> {
    let vid = prop_oneof![3 => Just(STLINK_USB_VID), 1 => Just(0x1366u16)];
    let pid = prop_oneof![3 => stlink_pid_strategy(), 1 => Just(0x5740u16)];
    let serial = prop_oneof![
        2 => Just(Some("SN01".to_owned())),
        2 => Just(Some("SN02".to_owned())),
        1 => Just(Some("AB".to_owned())),
        1 => Just(None),
    ];
    let interface = prop_oneof![3 => Just(None), 1 => Just(Some(0u8))];
    (any::<bool>(), vid, pid, serial, interface, any::<bool>()).prop_map(
        |(is_stlink, vid, pid, serial, interface, accessible)| ProbeSpec {
            is_stlink,
            vid,
            pid,
            serial,
            interface,
            accessible,
        },
    )
}

fn materialize_probe(spec: &ProbeSpec) -> ProbeListItem {
    let factory: &'static dyn ProbeFactory = if spec.is_stlink {
        &StLinkFactory
    } else {
        &OtherFactory
    };
    ProbeListItem {
        info: DebugProbeInfo::new(
            "Test Probe",
            spec.vid,
            spec.pid,
            spec.serial.clone(),
            factory,
            spec.interface,
            false,
        ),
        accessibility: if spec.accessible {
            Accessibility::Accessible
        } else {
            Accessibility::PermissionDenied
        },
    }
}

proptest! {
    #[test]
    fn check_identity_matches_mask_model(
        cpuid in prop_oneof![
            2 => Just(0x410c_c200u32),
            1 => (0u32..=0xff).prop_map(|rev| 0x4100_c200 | (rev << 16) | (rev & 0xf)),
            2 => any::<u32>(),
        ],
        id in proptest::option::of(prop_oneof![
            2 => (0u32..=0xfffffu32).prop_map(|hi| (hi << 12) | 3),
            2 => any::<u32>(),
        ]),
    ) {
        let expected = (cpuid & 0xff00_fff0) == 0x4100_c200
            && id.is_none_or(|raw| (raw & 0xfff) == 3);
        prop_assert_eq!(check_identity(cpuid, id).is_ok(), expected);
    }

    #[test]
    fn validate_staged_chunks_rejects_non_main_flash_and_splits(
        addr in chunk_addr_strategy(),
        data in proptest::collection::vec(any::<u8>(), 0..=64),
        split_at in 1usize..FLASH_SIZE,
    ) {
        let full = vec![0x33u8; test_consts::FLASH_LEN];

        // Any partial chunk (len <= 64 < FLASH_SIZE) must be rejected.
        let res = validate_staged_chunks(&[(addr, &data)], &full);
        prop_assert!(res.is_err());

        // Extra chunk appended to a complete main-flash image must be rejected.
        let res_extra = validate_staged_chunks(
            &[(test_consts::FLASH_BASE, &full), (addr, &data)],
            &full,
        );
        prop_assert!(res_extra.is_err());

        // Even a valid contiguous split covering exact main flash must be rejected.
        let (left, right) = full.split_at(split_at);
        let res_split = validate_staged_chunks(
            &[
                (test_consts::FLASH_BASE, left),
                (test_consts::FLASH_BASE + split_at as u64, right),
            ],
            &full,
        );
        prop_assert!(res_split.is_err());
    }

    #[test]
    fn validate_staged_chunks_checks_exact_area_error_and_overflow(
        addr in chunk_addr_strategy(),
        len in 1usize..=64,
    ) {
        let full = vec![0x5au8; test_consts::FLASH_LEN];
        let data = vec![0xa5u8; len];
        let err = validate_staged_chunks(&[(addr, &data)], &full)
            .unwrap_err()
            .to_string();
        match addr.checked_add(len as u64) {
            None => prop_assert!(err.contains("overflow"), "err={err}"),
            Some(end) => match crate::chip::classify_range(addr, end) {
                crate::chip::MemoryArea::MainFlash => {
                    prop_assert!(err.contains("complete main flash image"), "err={err}");
                }
                area => {
                    prop_assert!(err.contains(area.description()), "area={area:?} err={err}");
                }
            },
        }
    }

    #[test]
    fn parse_selector_accepts_valid_stlink_and_rejects_mutations(
        pid in stlink_pid_strategy(),
        serial in serial_strategy(),
        bad_vid in any::<u16>().prop_filter("not STLINK VID", |&v| v != STLINK_USB_VID),
        bad_pid in any::<u16>().prop_filter("not STLINK PID", |&p| {
            ![0x3742, 0x3748, 0x374a, 0x374b, 0x374e, 0x374f, 0x3752, 0x3753, 0x3754, 0x3757]
                .contains(&p)
        }),
        iface in 0u8..=7,
    ) {
        let valid = format!("{STLINK_USB_VID:04x}:{pid:04x}:{serial}");
        let parsed = parse_and_validate_selector(&valid).unwrap();
        prop_assert_eq!(parsed.vendor_id, STLINK_USB_VID);
        prop_assert_eq!(parsed.product_id, pid);
        prop_assert_eq!(parsed.interface, None);
        prop_assert_eq!(parsed.serial_number.as_deref(), Some(serial.as_str()));

        for bad in [
            format!(" {valid}"),
            format!("{valid} "),
            format!("{STLINK_USB_VID:04x}:{pid:04x}"),
            format!("{STLINK_USB_VID:04x}:{pid:04x}:"),
            format!("{STLINK_USB_VID:04x}:{pid:04x}:   "),
            format!("{STLINK_USB_VID:04x}:{pid:04x}: {serial}"),
            format!("{STLINK_USB_VID:04x}:{pid:04x}-{iface}:{serial}"),
            format!("{bad_vid:04x}:{pid:04x}:{serial}"),
            format!("{STLINK_USB_VID:04x}:{bad_pid:04x}:{serial}"),
        ] {
            prop_assert!(
                parse_and_validate_selector(&bad).is_err(),
                "should reject {bad:?}"
            );
        }
    }

    #[test]
    fn stlink_selectors_filters_and_preserves_order(
        specs in proptest::collection::vec(probe_spec_strategy(), 0..=8),
    ) {
        let items: Vec<ProbeListItem> = specs.iter().map(materialize_probe).collect();
        let infos: Vec<DebugProbeInfo> = items.into_iter().map(|i| i.info).collect();
        let expected: Vec<String> = infos
            .iter()
            .zip(&specs)
            .filter(|(_, s)| s.is_stlink)
            .map(|(info, _)| DebugProbeSelector::from(info).to_string())
            .collect();
        prop_assert_eq!(stlink_selectors(&infos), expected);
    }

    #[test]
    fn select_unique_stlink_matches_independent_uniqueness_model(
        pid in stlink_pid_strategy(),
        target_serial in prop::sample::select(vec!["SN01", "SN02", "4142"]),
        specs in proptest::collection::vec(probe_spec_strategy(), 0..=6),
    ) {
        let sel = parse_and_validate_selector(&format!("{STLINK_USB_VID:04x}:{pid:04x}:{target_serial}")).unwrap();
        let items: Vec<ProbeListItem> = specs.iter().map(materialize_probe).collect();
        let matches: Vec<(usize, &ProbeSpec)> = specs
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_stlink && s.serial.as_deref() == Some(target_serial))
            .collect();
        let expected = match matches.as_slice() {
            [(idx, s)]
                if s.vid == STLINK_USB_VID
                    && s.pid == pid
                    && s.interface.is_none()
                    && s.accessible =>
            {
                Some(*idx)
            }
            _ => None,
        };
        prop_assert_eq!(select_unique_stlink(&sel, &items).ok(), expected);
    }

    #[test]
    fn mock_write_flash_and_recover_flash_enforce_safety_model(
        recover in any::<bool>(),
        cur_pat in any::<u8>(),
        exp_diff in prop_oneof![2 => Just(None), 1 => (0usize..FLASH_SIZE).prop_map(Some)],
        new_pat in any::<u8>(),
        new_short in prop_oneof![4 => Just(false), 1 => Just(true)],
        protection in prop_oneof![
            3 => Just(u32::MAX),
            1 => Just(LOADER_PROTECTED),
            1 => Just(0u32),
            1 => any::<u32>(),
        ],
        before_ob in option_bytes_strategy(),
        mutate_ob in prop_oneof![3 => Just(None), 1 => option_bytes_strategy().prop_map(Some)],
        corrupt_byte in prop_oneof![4 => Just(None), 1 => (0usize..FLASH_SIZE).prop_map(Some)],
    ) {
        let current = make_image(cur_pat, None);
        let expected = make_image(cur_pat, exp_diff);
        let new_full = make_image(new_pat, None);
        let new_slice = if new_short {
            &new_full[..FLASH_SIZE - 1]
        } else {
            &new_full[..]
        };

        let mut dev = ModelFake {
            bytes: current.clone(),
            protection,
            option_bytes: before_ob,
            mutate_ob_on_program: mutate_ob,
            corrupt_byte_on_program: corrupt_byte,
            halted: false,
            writes: 0,
            resets: 0,
        };

        let result = if recover {
            recover_flash(&mut dev, new_slice)
        } else {
            write_flash(&mut dev, &expected, new_slice)
        };

        let expected_pre_ok = !new_short
            && is_valid_ob(before_ob)
            && protection == u32::MAX
            && (recover || current == expected);

        if !expected_pre_ok {
            prop_assert!(result.is_err());
            prop_assert_eq!(dev.writes, 0);
            prop_assert_eq!(dev.resets, 0);
            prop_assert_eq!(&dev.bytes, &current);
            if !new_short {
                prop_assert!(dev.halted);
            }
        } else if !recover && expected == new_full {
            prop_assert!(result.is_ok());
            prop_assert_eq!(dev.writes, 0);
            prop_assert_eq!(dev.resets, 0);
        } else {
            prop_assert_eq!(dev.writes, 1);
            let after_ob = mutate_ob.unwrap_or(before_ob);
            let post_ok = corrupt_byte.is_none()
                && is_valid_ob(after_ob)
                && after_ob == before_ob;
            prop_assert_eq!(result.is_ok(), post_ok);
            prop_assert_eq!(dev.resets, usize::from(post_ok));
            if post_ok {
                prop_assert_eq!(&dev.bytes, &new_full);
            }
        }
    }

}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn mock_backup_enforces_matching_reads_and_no_clobber(
        pattern in any::<u8>(),
        flip_at in prop_oneof![2 => Just(None), 1 => (0usize..FLASH_SIZE).prop_map(Some)],
        second_flip in 0usize..FLASH_SIZE,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prop-backup.bin");
        let mut dev = Fake {
            bytes: make_image(pattern, None),
            corrupt_at: flip_at.map(|_| 2),
            ..Fake::default()
        };
        let first = backup(&mut dev, &path);
        if flip_at.is_some() {
            prop_assert!(first.is_err());
            prop_assert!(!path.exists());
        } else {
            prop_assert!(first.is_ok());
            let saved = std::fs::read(&path).unwrap();
            prop_assert_eq!(&saved, &dev.bytes);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                prop_assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
            }
            dev.corrupt_at = None;
            dev.bytes[second_flip] ^= 1;
            prop_assert!(backup(&mut dev, &path).is_err());
            prop_assert_eq!(std::fs::read(&path).unwrap(), saved);
        }
        prop_assert_eq!(dev.writes, 0);
    }
}

#[test]
fn plan_rejects_boundary_lengths_and_accepts_only_flash_size() {
    for len in [
        0,
        1,
        127,
        128,
        FLASH_SIZE - 1,
        FLASH_SIZE + 1,
        FLASH_SIZE + 128,
    ] {
        let img = vec![0x5a; len];
        assert!(plan(&img).is_err(), "expected len={len} to fail");
    }
    plan(&vec![0xa5; FLASH_SIZE]).unwrap();
}
