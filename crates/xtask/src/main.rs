//! Host build commands for the light controller.
mod firmware;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.is_empty() || ["-h", "--help", "help"].contains(&args[0].as_str()) {
        print_usage();
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let root = repo_root()?;
    match parse_args(args)? {
        Task::LcmSize => run_lcm_size(&root),
        Task::Firmware => firmware::run(&root),
    }
}
fn print_usage() {
    println!("Usage: cargo xtask firmware | lcm-size");
}
fn repo_root() -> Result<PathBuf, String> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "failed to resolve repository root from CARGO_MANIFEST_DIR".to_owned())
}

#[derive(Debug, PartialEq, Eq)]
enum Task {
    LcmSize,
    Firmware,
}
fn parse_args(args: &[String]) -> Result<Task, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("missing LCM task".into());
    };
    match command.as_str() {
        "firmware" if rest.is_empty() => Ok(Task::Firmware),
        "lcm-size" if rest.is_empty() => Ok(Task::LcmSize),
        _ => Err(format!("unknown task or invalid arguments: {args:?}")),
    }
}
fn lcm_target_dir(root: &Path, target_dir: Option<&OsStr>) -> PathBuf {
    target_dir.map_or_else(|| root.join("target"), |dir| root.join(dir))
}

fn run_lcm_size(root: &Path) -> Result<(), String> {
    const TARGET: &str = "thumbv6m-none-eabi";
    let target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let elf = target_dir.join(TARGET).join("release/lcm-size");
    for board in ["pintv", "xrv", "gtv", "adv-p42a", "adv-dg40", "adv2"] {
        eprintln!("Checking LCM budget for {board}");
        command_status(
            Command::new(cargo_program())
                .current_dir(root)
                .args([
                    "build",
                    "--locked",
                    "--release",
                    "-p",
                    "lcm-fw",
                    "--bin",
                    "lcm-size",
                    "--target",
                    TARGET,
                    "--no-default-features",
                    "--features",
                    board,
                    "--target-dir",
                ])
                .arg(&target_dir),
        )?;
        command_status(
            Command::new("arm-none-eabi-size")
                .current_dir(root)
                .arg(&elf),
        )?;
    }
    Ok(())
}

fn verify_elf_pt_load_bounds(
    elf_bytes: &[u8],
    name: &str,
    flash_start: u32,
    flash_end: u32,
    allow_sram_vma: bool,
) -> Result<(), String> {
    const PT_LOAD: u32 = 1;
    const SRAM_START: u32 = 0x2000_0000;
    const SRAM_END: u32 = 0x2000_0800;

    if elf_bytes.len() < 52 || &elf_bytes[0..4] != b"\x7fELF" {
        return Err(format!("{name}: invalid ELF header"));
    }
    if elf_bytes[4] != 1 || elf_bytes[5] != 1 {
        return Err(format!("{name}: expected 32-bit little-endian ELF"));
    }
    let read_u16 = |off: usize| -> Result<u16, String> {
        let bytes: [u8; 2] = elf_bytes
            .get(off..off + 2)
            .ok_or_else(|| format!("{name}: truncated ELF at offset {off}"))?
            .try_into()
            .map_err(|_| format!("{name}: invalid u16 slice"))?;
        Ok(u16::from_le_bytes(bytes))
    };
    let read_u32 = |off: usize| -> Result<u32, String> {
        let bytes: [u8; 4] = elf_bytes
            .get(off..off + 4)
            .ok_or_else(|| format!("{name}: truncated ELF at offset {off}"))?
            .try_into()
            .map_err(|_| format!("{name}: invalid u32 slice"))?;
        Ok(u32::from_le_bytes(bytes))
    };

    let phoff = read_u32(28)? as usize;
    let phentsize = usize::from(read_u16(42)?);
    let phnum = usize::from(read_u16(44)?);
    if phentsize < 32 || phnum == 0 {
        return Err(format!(
            "{name}: unexpected program header table (phentsize={phentsize}, phnum={phnum})"
        ));
    }

    let mut load_count = 0usize;
    for idx in 0..phnum {
        let base = phoff
            .checked_add(idx * phentsize)
            .ok_or_else(|| format!("{name}: program header offset overflow"))?;
        let p_type = read_u32(base)?;
        if p_type != PT_LOAD {
            continue;
        }
        let p_vaddr = read_u32(base + 8)?;
        let p_paddr = read_u32(base + 12)?;
        let p_filesz = read_u32(base + 16)?;
        let p_memsz = read_u32(base + 20)?;
        if p_filesz == 0 && p_memsz == 0 {
            continue;
        }
        load_count += 1;
        if p_filesz > 0 {
            let p_end = p_paddr
                .checked_add(p_filesz)
                .ok_or_else(|| format!("{name}: PT_LOAD[{idx}] LMA overflow"))?;
            if p_paddr < flash_start || p_end > flash_end {
                return Err(format!(
                    "{name}: PT_LOAD[{idx}] LMA {p_paddr:#010x}..{p_end:#010x} escapes allowed main flash {flash_start:#010x}..{flash_end:#010x}"
                ));
            }
        }
        if p_memsz > 0 {
            let v_end = p_vaddr
                .checked_add(p_memsz)
                .ok_or_else(|| format!("{name}: PT_LOAD[{idx}] VMA overflow"))?;
            let in_flash = p_vaddr >= flash_start && v_end <= flash_end;
            let in_sram = allow_sram_vma && p_vaddr >= SRAM_START && v_end <= SRAM_END;
            if !in_flash && !in_sram {
                return Err(format!(
                    "{name}: PT_LOAD[{idx}] VMA {p_vaddr:#010x}..{v_end:#010x} escapes allowed region"
                ));
            }
        }
    }
    if load_count == 0 {
        return Err(format!("{name}: no non-empty PT_LOAD segments found"));
    }
    Ok(())
}

const FORBIDDEN_LCM_SYMBOLS: &[&str] = &[
    "u32_div_rem",
    "__aeabi_uidiv",
    "__aeabi_uidivmod",
    "__aeabi_idiv",
    "__aeabi_idivmod",
    "__aeabi_uldivmod",
    "__aeabi_ldivmod",
    "memcmp",
    "bcmp",
    "slice_index_fail",
    "panic",
    "panic_explicit",
    "panic_nounwind",
    "panic_bounds_check",
    "panic_fmt",
];

fn normalize_demangled_symbol(symbol: &str) -> &str {
    let mut normalized = symbol.trim();
    loop {
        let mut stripped = false;
        for marker in [".llvm.", ".constprop.", ".cold."] {
            if let Some((prefix, _)) = normalized.rsplit_once(marker) {
                normalized = prefix;
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    if let Some((prefix, hash)) = normalized.rsplit_once("::h")
        && hash.len() == 16
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return prefix;
    }
    normalized
}

fn is_forbidden_lcm_symbol(normalized: &str) -> bool {
    let tail = normalized.rsplit("::").next().unwrap_or(normalized);
    normalized.contains("::panicking::")
        || tail.starts_with("panic_const_")
        || tail.starts_with("panic_nounwind")
        || tail.starts_with("__aeabi_f")
        || tail.starts_with("__aeabi_d")
        || FORBIDDEN_LCM_SYMBOLS.contains(&tail)
        || FORBIDDEN_LCM_SYMBOLS.contains(&normalized)
}

#[cfg(test)]
fn find_forbidden_lcm_symbols(nm_output: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in nm_output.lines() {
        let trimmed = line.trim_start();
        let Some((_addr, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some((_kind, rest)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let symbol = rest.trim();
        if symbol.is_empty() {
            continue;
        }
        let normalized = normalize_demangled_symbol(symbol);
        if is_forbidden_lcm_symbol(normalized) {
            found.push(symbol.to_owned());
        }
    }
    found
}

fn audit_lcm_nm_output(nm_output: &str, name: &str) -> Result<(), String> {
    let mut defined_count = 0usize;
    let mut has_reset = false;
    let mut forbidden = Vec::new();
    for line in nm_output.lines() {
        let trimmed = line.trim_start();
        let Some((_addr, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some((_kind, rest)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let symbol = rest.trim();
        if symbol.is_empty() {
            continue;
        }
        defined_count += 1;
        let normalized = normalize_demangled_symbol(symbol);
        let tail = normalized.rsplit("::").next().unwrap_or(normalized);
        if normalized == "Reset" || tail == "Reset" {
            has_reset = true;
        }
        if is_forbidden_lcm_symbol(normalized) {
            forbidden.push(symbol.to_owned());
        }
    }
    if defined_count == 0 {
        return Err(format!(
            "{name}: arm-none-eabi-nm returned zero defined symbols (empty or stripped ELF?)"
        ));
    }
    if !has_reset {
        return Err(format!(
            "{name}: missing required `Reset` entry symbol in arm-none-eabi-nm output"
        ));
    }
    if !forbidden.is_empty() {
        return Err(format!(
            "{name}: forbidden symbol(s) linked into Cortex-M0 ELF: {}",
            forbidden.join(", ")
        ));
    }
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (slot, word_bytes) in w.iter_mut().take(16).zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word_bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            hex.push(char::from(HEX[usize::from(byte >> 4)]));
            hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    hex
}

fn cargo_program() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

fn command_status(cmd: &mut Command) -> Result<(), String> {
    let status = cmd
        .status()
        .map_err(|error| format!("failed to spawn `{}`: {error}", cmd.get_program().display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "command `{}` failed with {status}",
            cmd.get_program().display()
        ))
    }
}

fn command_stdout(cmd: &mut Command) -> Result<String, String> {
    let output = cmd
        .output()
        .map_err(|error| format!("failed to spawn `{}`: {error}", cmd.get_program().display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "command `{}` failed with {}: {}",
            cmd.get_program().display(),
            output.status,
            stderr.trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("non-UTF-8 command stdout: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{Task, parse_args};
    #[test]
    fn firmware_task_parses_without_arguments() {
        assert_eq!(parse_args(&["firmware".to_owned()]), Ok(Task::Firmware));
        assert!(parse_args(&["firmware".to_owned(), "--extra".to_owned()]).is_err());
    }
    #[test]
    fn firmware_budget_table_formats_flash_ramcode_and_stack() {
        let table =
            super::firmware::format_budget_table(&[("lcm-bootloader".to_owned(), 2300, 192, 1856)]);
        assert!(table.contains("Firmware memory budgets"));
        assert!(table.contains("lcm-bootloader"));
        assert!(table.contains("2300 B"));
        assert!(table.contains("192 B"));
        assert!(table.contains("1856 B"));
    }
    #[test]
    fn lcm_target_dir_resolves_unset_relative_and_absolute_paths() {
        let root = std::path::Path::new("/workspace/repo");
        let abs = std::path::PathBuf::from("/custom/target");
        assert_eq!(super::lcm_target_dir(root, None), root.join("target"));
        assert_eq!(
            super::lcm_target_dir(root, Some(std::ffi::OsStr::new("target/devenv"))),
            root.join("target/devenv")
        );
        assert_eq!(super::lcm_target_dir(root, Some(abs.as_os_str())), abs);
    }
    #[test]
    fn verify_elf_pt_load_bounds_accepts_flash_and_ramcode_and_rejects_option_bytes() {
        fn make_elf(segments: &[(u32, u32, u32, u32)]) -> Vec<u8> {
            let mut elf = vec![0u8; 52 + segments.len() * 32];
            elf[0..4].copy_from_slice(b"\x7fELF");
            elf[4] = 1; // ELFCLASS32
            elf[5] = 1; // ELFDATA2LSB
            elf[28..32].copy_from_slice(&52u32.to_le_bytes()); // e_phoff
            elf[42..44].copy_from_slice(&32u16.to_le_bytes()); // e_phentsize
            elf[44..46].copy_from_slice(&(segments.len() as u16).to_le_bytes()); // e_phnum
            for (i, &(vaddr, paddr, filesz, memsz)) in segments.iter().enumerate() {
                let off = 52 + i * 32;
                elf[off..off + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
                elf[off + 8..off + 12].copy_from_slice(&vaddr.to_le_bytes());
                elf[off + 12..off + 16].copy_from_slice(&paddr.to_le_bytes());
                elf[off + 16..off + 20].copy_from_slice(&filesz.to_le_bytes());
                elf[off + 20..off + 24].copy_from_slice(&memsz.to_le_bytes());
            }
            elf
        }

        // Valid loader: text in flash + .ramcode VMA in SRAM with LMA in flash
        let loader = make_elf(&[
            (0x0800_0000, 0x0800_0000, 2000, 2000),
            (0x2000_0000, 0x0800_0800, 164, 164),
        ]);
        super::verify_elf_pt_load_bounds(&loader, "lcm-bootloader", 0x0800_0000, 0x0800_0a00, true)
            .expect("valid loader ELF");

        // Reject Option Bytes segment
        let opt_bytes = make_elf(&[
            (0x0800_0000, 0x0800_0000, 256, 256),
            (0x1fff_f800, 0x1fff_f800, 16, 16),
        ]);
        assert!(
            super::verify_elf_pt_load_bounds(
                &opt_bytes,
                "lcm-bootloader",
                0x0800_0000,
                0x0800_0a00,
                true
            )
            .is_err()
        );

        // Reject app segment overlapping manifest page or SRAM VMA
        let bad_app = make_elf(&[(0x0800_0a00, 0x0800_0a00, 13700, 13700)]);
        assert!(
            super::verify_elf_pt_load_bounds(&bad_app, "lcm-app", 0x0800_0a00, 0x0800_3f80, false)
                .is_err()
        );
    }
    #[test]
    fn find_forbidden_lcm_symbols_matches_exact_symbol_names_and_rust_tails() {
        let nm = "\
080020c0 T Reset
08002200 t lcm_fw::board::run_app::h0123456789abcdef
08002af0 T memcmp.constprop.0
08002b10 t core::panicking::panic_bounds_check::h0123456789abcdef
08002b20 t core::panicking::panic_fmt::h0123456789abcdef.llvm.1234567890
08002b28 t core::panicking::panic_const::panic_const_div_by_zero::h0123456789abcdef.cold.0
08002b2c t core::panicking::custom_helper::h0123456789abcdef
08002b30 t custom_memcmp_helper
08002b40 T __aeabi_uidivmod
08002b44 T __aeabi_uldivmod
08002b48 T __aeabi_ldivmod
08002b50 T __aeabi_memcpy
08002b60 t core::panicking::panic_nounwind_fmt::h0123456789abcdef
";
        assert_eq!(
            super::find_forbidden_lcm_symbols(nm),
            vec![
                "memcmp.constprop.0",
                "core::panicking::panic_bounds_check::h0123456789abcdef",
                "core::panicking::panic_fmt::h0123456789abcdef.llvm.1234567890",
                "core::panicking::panic_const::panic_const_div_by_zero::h0123456789abcdef.cold.0",
                "core::panicking::custom_helper::h0123456789abcdef",
                "__aeabi_uidivmod",
                "__aeabi_uldivmod",
                "__aeabi_ldivmod",
                "core::panicking::panic_nounwind_fmt::h0123456789abcdef",
            ]
        );
        let nm_err = super::audit_lcm_nm_output(nm, "lcm-app")
            .expect_err("forbidden symbols must make audit_lcm_nm_output fail");
        assert!(
            nm_err.contains("memcmp.constprop.0") && nm_err.contains("__aeabi_uidivmod"),
            "expected forbidden symbol names in error: {nm_err}"
        );
        let clean = "\
080020c0 T Reset
08002200 t lcm_fw::board::run_app::h0123456789abcdef
";
        assert!(super::find_forbidden_lcm_symbols(clean).is_empty());
        super::audit_lcm_nm_output(clean, "lcm-app").expect("clean ELF with Reset should pass");
        assert!(
            super::audit_lcm_nm_output("", "stripped").is_err(),
            "empty/stripped nm output must fail"
        );
        assert!(
            super::audit_lcm_nm_output(
                "08002200 t lcm_fw::board::run_app::h0123456789abcdef\n",
                "no-reset"
            )
            .is_err(),
            "nm output missing Reset must fail"
        );
    }
    #[test]
    fn sha256_hex_matches_fips_180_4_vectors() {
        assert_eq!(
            super::sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            super::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            super::sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }
    #[test]
    fn find_forbidden_lcm_symbols_preserves_spaced_demangled_names() {
        let nm = "\
08002c00 t <lcm_fw::Foo as core::cmp::PartialEq>::eq::h0123456789abcdef
08002c10 t <lcm_fw::Foo as core::fmt::Debug>::panic_fmt::h0123456789abcdef.llvm.999
08002c20 t <core::ops::Range<usize> as core::slice::index::SliceIndex<[u8]>>::slice_index_fail::h0123456789abcdef
08002c30 t <alloc::vec::Vec<u8> as core::ops::Index<usize>>::index::h0123456789abcdef
";
        assert_eq!(
            super::find_forbidden_lcm_symbols(nm),
            vec![
                "<lcm_fw::Foo as core::fmt::Debug>::panic_fmt::h0123456789abcdef.llvm.999",
                "<core::ops::Range<usize> as core::slice::index::SliceIndex<[u8]>>::slice_index_fail::h0123456789abcdef",
            ]
        );
    }
}
