use super::*;
use proptest::prelude::*;

fn build_elf(ph_entsize: u16, headers: &[(u32, u32, u32, u32, u32)]) -> Vec<u8> {
    let phoff = 52usize;
    let stride = usize::from(ph_entsize);
    let mut elf = vec![0u8; phoff + headers.len() * stride];
    elf[..6].copy_from_slice(b"\x7fELF\x01\x01");
    elf[28..32].copy_from_slice(&(phoff as u32).to_le_bytes());
    elf[42..44].copy_from_slice(&ph_entsize.to_le_bytes());
    elf[44..46].copy_from_slice(&(headers.len() as u16).to_le_bytes());
    for (i, &(ptype, vaddr, paddr, filesz, memsz)) in headers.iter().enumerate() {
        let p = phoff + i * stride;
        if stride >= 32 {
            elf[p..p + 4].copy_from_slice(&ptype.to_le_bytes());
            elf[p + 8..p + 12].copy_from_slice(&vaddr.to_le_bytes());
            elf[p + 12..p + 16].copy_from_slice(&paddr.to_le_bytes());
            elf[p + 16..p + 20].copy_from_slice(&filesz.to_le_bytes());
            elf[p + 20..p + 24].copy_from_slice(&memsz.to_le_bytes());
        }
    }
    elf
}

fn elf_addr_strategy(start: u32, end: u32) -> impl Strategy<Value = u32> {
    let anchors = [
        0u32,
        start.saturating_sub(1),
        start,
        start.saturating_add(4),
        end.saturating_sub(1),
        end,
        SRAM_BASE.saturating_sub(1),
        SRAM_BASE,
        SRAM_END.saturating_sub(1),
        SRAM_END,
        hk32f030m::memory::OPT_BYTES_BASE,
        u32::MAX,
    ];
    prop_oneof![
        3 => prop::sample::select(anchors.to_vec()),
        1 => any::<u32>(),
    ]
}

fn ph_header_strategy(start: u32, end: u32) -> impl Strategy<Value = (u32, u32, u32, u32, u32)> {
    let ptype = prop_oneof![3 => Just(1u32), 1 => prop::sample::select(vec![0u32, 2, 4, 6])];
    let size = prop_oneof![
        2 => Just(0u32),
        2 => prop::sample::select(vec![1u32, 4, 128, 216, end.saturating_sub(start), end.saturating_sub(start).saturating_add(1)]),
        1 => 0u32..=4096,
    ];
    (
        ptype,
        elf_addr_strategy(start, end),
        elf_addr_strategy(start, end),
        size.clone(),
        size,
    )
}

fn model_load_bounds(headers: &[(u32, u32, u32, u32, u32)], start: u32, end: u32) -> bool {
    let mut loads = 0usize;
    for &(ptype, vaddr, paddr, filesz, memsz) in headers {
        if ptype != 1 || (filesz == 0 && memsz == 0) {
            continue;
        }
        loads += 1;
        if filesz > 0 {
            let Some(e) = paddr.checked_add(filesz) else {
                return false;
            };
            if paddr < start || e > end {
                return false;
            }
        }
        if memsz > 0 {
            let Some(e) = vaddr.checked_add(memsz) else {
                return false;
            };
            let in_flash = vaddr >= start && e <= end;
            let in_sram = vaddr >= SRAM_BASE && e <= SRAM_END;
            if !in_flash && !in_sram {
                return false;
            }
        }
    }
    loads > 0
}

proptest! {
    #[test]
    fn verify_load_bounds_matches_independent_flash_sram_model(
        (start, end, phs) in any::<bool>().prop_flat_map(|is_app| {
            let (start, end) = if is_app {
                (APP_BASE, APP_BASE + APP_BODY_SIZE_U32)
            } else {
                (FLASH_BASE, APP_BASE)
            };
            proptest::collection::vec(ph_header_strategy(start, end), 1..=4)
                .prop_map(move |h| (start, end, h))
        }),
    ) {
        let elf = build_elf(32, &phs);
        let expected = model_load_bounds(&phs, start, end);
        prop_assert_eq!(
            verify_load_bounds(&elf, Path::new("prop.elf"), start, end).is_ok(),
            expected
        );
    }

    #[test]
    fn verify_load_bounds_rejects_malformed_headers_and_truncations(
        bad_magic in any::<[u8; 4]>().prop_filter("not elf magic", |m| m != b"\x7fELF"),
        bad_class in any::<u8>().prop_filter("not 32-bit", |&c| c != 1),
        bad_endian in any::<u8>().prop_filter("not LE", |&e| e != 1),
        bad_entsize in 0u16..32,
        trunc_len in 0usize..52,
    ) {
        let valid = build_elf(32, &[(1, SRAM_BASE, FLASH_BASE, 16, 16)]);
        let path = Path::new("bad.elf");
        prop_assert!(verify_load_bounds(&valid[..trunc_len], path, FLASH_BASE, APP_BASE).is_err());

        let mut m = valid.clone();
        m[..4].copy_from_slice(&bad_magic);
        prop_assert!(verify_load_bounds(&m, path, FLASH_BASE, APP_BASE).is_err());

        let mut c = valid.clone();
        c[4] = bad_class;
        prop_assert!(verify_load_bounds(&c, path, FLASH_BASE, APP_BASE).is_err());

        let mut e = valid.clone();
        e[5] = bad_endian;
        prop_assert!(verify_load_bounds(&e, path, FLASH_BASE, APP_BASE).is_err());

        let s = build_elf(bad_entsize, &[(1, SRAM_BASE, FLASH_BASE, 16, 16)]);
        prop_assert!(verify_load_bounds(&s, path, FLASH_BASE, APP_BASE).is_err());

        let empty = build_elf(32, &[]);
        prop_assert!(verify_load_bounds(&empty, path, FLASH_BASE, APP_BASE).is_err());
    }

    #[test]
    fn audit_symbols_accepts_safe_names_and_rejects_forbidden_variants(
        forbidden_tail in prop::sample::select(vec![
            "u32_div_rem",
            "__aeabi_uidiv",
            "__aeabi_uidivmod",
            "__aeabi_idiv",
            "__aeabi_idivmod",
            "__aeabi_uldivmod",
            "__aeabi_ldivmod",
            "__aeabi_uread4",
            "__aeabi_uwrite4",
            "memcmp",
            "bcmp",
            "slice_index_fail",
            "panic",
            "panic_explicit",
            "panic_nounwind",
            "panic_bounds_check",
            "panic_fmt",
        ]),
        with_hash in any::<bool>(),
        hash in "[0-9a-f]{16}",
        suffix in prop::sample::select(vec!["", ".llvm.1234", ".constprop.0", ".cold.7"]),
        safe_names in proptest::collection::vec("app_helper_[a-z0-9_]{1,12}", 0..=8),
        include_reset in any::<bool>(),
    ) {
        let path = Path::new("prop.elf");
        let mut safe_nm = String::new();
        if include_reset {
            safe_nm.push_str("080020c0 T Reset\n");
        }
        for (i, name) in safe_names.iter().enumerate() {
            safe_nm.push_str(&format!("{:08x} t lcm_fw::{name}\n", 0x0800_2100 + i * 4));
        }
        prop_assert_eq!(audit_symbols(&safe_nm, path).is_ok(), include_reset);

        let mut bad_sym = format!("core::test::{forbidden_tail}");
        if with_hash {
            bad_sym.push_str("::h");
            bad_sym.push_str(&hash);
        }
        bad_sym.push_str(suffix);
        let bad_nm = format!("080020c0 T Reset\n08002c00 t {bad_sym}\n");
        let err = audit_symbols(&bad_nm, path).unwrap_err().to_string();
        prop_assert!(err.contains(&bad_sym));
    }

    #[test]
    fn target_dir_honors_relative_absolute_and_unset_overrides(
        root_seg in "[a-z0-9_-]{1,12}",
        rel_seg in "[a-z0-9_-]{1,12}",
        abs_seg in "[a-z0-9_-]{1,12}",
    ) {
        let root = Path::new("/").join(&root_seg);
        let abs = Path::new("/").join(&abs_seg);
        prop_assert_eq!(target_dir(&root, None), root.join("target"));
        prop_assert_eq!(target_dir(&root, Some(rel_seg.as_ref())), root.join(&rel_seg));
        prop_assert_eq!(target_dir(&root, Some(abs.as_os_str())), abs);
    }
}
