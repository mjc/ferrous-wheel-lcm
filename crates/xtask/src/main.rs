use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("CARGO_MANIFEST_DIR should be crates/xtask")
        .to_path_buf();
    let command = env::args().nth(1).unwrap_or_else(|| "lcm".to_owned());
    let result = match command.as_str() {
        "lcm" => run_lcm(&root),
        "lcm-size" => run_lcm_size(&root),
        _ => Err(format!("expected `lcm` or `lcm-size`, got `{command}`")),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn cargo_program() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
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

fn verify_lcm_forbidden_symbols(elf: &Path, name: &str) -> Result<(), String> {
    let output = Command::new("arm-none-eabi-nm")
        .args(["-C", "--defined-only"])
        .arg(elf)
        .output()
        .map_err(|e| format!("run arm-none-eabi-nm on {}: {e}", elf.display()))?;
    if !output.status.success() {
        return Err(format!(
            "arm-none-eabi-nm failed on {} (status {})",
            elf.display(),
            output.status
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    audit_lcm_nm_output(&stdout, name)
}

fn run_lcm(root: &Path) -> Result<(), String> {
    const TARGET: &str = "thumbv6m-none-eabi";
    let target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    command_status(
        Command::new(cargo_program())
            .current_dir(root)
            .args(["build", "--locked", "-p", "lcm-flash", "--target-dir"])
            .arg(&target_dir),
    )?;
    let tool = target_dir.join("debug").join("lcm-flash");

    // Isolate non-default feature profiles under `lcm-profiles/` so canonical
    // production `pintv` paths in `target/thumbv6m-none-eabi/release/` can never
    // be populated with `bench-ota` binaries after an interrupted build.
    for features in ["pintv,adv2,bench-ota", "pintv"] {
        let profile_target_dir = if features == "pintv" {
            target_dir.clone()
        } else {
            target_dir
                .join("lcm-profiles")
                .join(features.replace(',', "-"))
        };
        let dir = profile_target_dir.join(TARGET).join("release");
        for (name, flash_start, flash_end, allow_sram_vma) in [
            ("lcm-loader", 0x0800_0000u32, 0x0800_1fe0u32, true),
            ("lcm-a", 0x0800_2000u32, 0x0800_2f80u32, false),
            ("lcm-b", 0x0800_3000u32, 0x0800_3f80u32, false),
        ] {
            // Tune inlining only for these final Cortex-M0 binaries. With the pinned
            // toolchain this reduces both flash use and the loader's peak stack.
            command_status(
                Command::new(cargo_program())
                    .current_dir(root)
                    .args([
                        "rustc",
                        "--locked",
                        "--release",
                        "-p",
                        "lcm-fw",
                        "--target",
                        TARGET,
                        "--features",
                        features,
                        "--bin",
                        name,
                        "--target-dir",
                    ])
                    .arg(&profile_target_dir)
                    .args(["--", "-Cllvm-args=-inline-threshold=40"]),
            )?;
            let elf = dir.join(name);
            let elf_bytes = fs::read(&elf).map_err(|e| format!("read {}: {e}", elf.display()))?;
            let label = format!("{name} ({features})");
            verify_elf_pt_load_bounds(&elf_bytes, &label, flash_start, flash_end, allow_sram_vma)?;
            verify_lcm_forbidden_symbols(&elf, &label)?;
            let bin = elf.with_extension("bin");
            command_status(
                Command::new("arm-none-eabi-objcopy")
                    .current_dir(root)
                    .args(["-O", "binary"])
                    .arg(&elf)
                    .arg(&bin),
            )?;
            let bytes = fs::metadata(&bin).map_err(|e| e.to_string())?.len();
            eprintln!("{} [{features}] ({bytes} bytes)", bin.display());
            if name == "lcm-loader" {
                command_status(Command::new(&tool).current_dir(root).arg("audit").arg(&bin))?;
            } else {
                let slot = if name == "lcm-a" { "0" } else { "1" };
                command_status(
                    Command::new(&tool)
                        .current_dir(root)
                        .args(["audit", "--slot", slot])
                        .arg(&bin),
                )?;
            }
        }
    }
    Ok(())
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
