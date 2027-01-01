use super::{
    elf::{audit_symbols, verify_load_bounds},
    target_dir,
};
use hk32f030m::{FLASH_BASE, SRAM_BASE, SRAM_END};
use lcm_protocol::update::{APP_BASE, APP_BODY_SIZE_U32};
use std::path::Path;

#[test]
fn audit_checks_entire_demangled_symbols_and_requires_reset() {
    let path = Path::new("app");
    assert!(audit_symbols("", path).is_err());
    assert!(audit_symbols("08002200 t run_app", path).is_err());
    let clean = "080020c0 T Reset\n08002200 t custom_memcmp_helper\n08002b50 T __aeabi_memcpy";
    audit_symbols(clean, path).unwrap();
    for symbol in [
        "<lcm_fw::Foo as core::fmt::Debug>::panic_fmt::h0123456789abcdef.llvm.999",
        "<core::ops::Range<usize> as core::slice::index::SliceIndex<[u8]>>::slice_index_fail::h0123456789abcdef",
        "core::panicking::custom_helper::h0123456789abcdef",
        "memcmp.constprop.0",
        "__aeabi_uidivmod",
        "__aeabi_uldivmod",
        "__aeabi_ldivmod",
        "__aeabi_uread4",
        "__aeabi_uwrite4",
    ] {
        let error = audit_symbols(&format!("{clean}\n08002c10 t {symbol}"), path).unwrap_err();
        assert!(error.to_string().contains(symbol));
    }
}

#[test]
fn load_segments_must_fit_their_image_and_sram() {
    let mut elf = [0_u8; 52 + 32];
    elf[..6].copy_from_slice(b"\x7fELF\x01\x01");
    elf[28..32].copy_from_slice(&52_u32.to_le_bytes());
    elf[42..44].copy_from_slice(&32_u16.to_le_bytes());
    elf[44..46].copy_from_slice(&1_u16.to_le_bytes());
    elf[52..56].copy_from_slice(&1_u32.to_le_bytes());
    let mut check = |start, end, vaddr: u32, paddr: u32, length: u32| {
        elf[60..64].copy_from_slice(&vaddr.to_le_bytes());
        elf[64..68].copy_from_slice(&paddr.to_le_bytes());
        elf[68..72].copy_from_slice(&length.to_le_bytes());
        elf[72..76].copy_from_slice(&length.to_le_bytes());
        verify_load_bounds(&elf, Path::new("test"), start, end)
    };
    check(FLASH_BASE, APP_BASE, SRAM_BASE, FLASH_BASE, 216).unwrap();
    assert!(check(FLASH_BASE, APP_BASE, SRAM_END, FLASH_BASE, 1).is_err());
    assert!(
        check(
            FLASH_BASE,
            APP_BASE,
            SRAM_BASE,
            hk32f030m::memory::OPT_BYTES_BASE,
            1
        )
        .is_err()
    );
    let end = APP_BASE + APP_BODY_SIZE_U32;
    check(APP_BASE, end, APP_BASE, APP_BASE, APP_BODY_SIZE_U32).unwrap();
    assert!(check(APP_BASE, end, APP_BASE, APP_BASE, APP_BODY_SIZE_U32 + 1).is_err());
    assert!(check(APP_BASE, end, APP_BASE, u32::MAX, 2).is_err());
}

#[test]
fn target_directory_honors_cargo_overrides() {
    let root = Path::new("/workspace");
    assert_eq!(target_dir(root, None), root.join("target"));
    assert_eq!(target_dir(root, Some("out".as_ref())), root.join("out"));
    assert_eq!(
        target_dir(root, Some("/custom".as_ref())),
        Path::new("/custom")
    );
}

#[cfg(not(target_arch = "arm"))]
mod properties;
