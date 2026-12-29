//! Host build commands for the light controller.
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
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
        Task::Lcm => run_lcm(&root),
        Task::LcmSize => run_lcm_size(&root),
        Task::LcmBuild(invocation) => run_lcm_build(&root, &invocation),
        Task::LcmOta(invocation) => run_lcm_ota(&root, &invocation),
        Task::Stage0 => run_stage0(&root),
    }
}

fn print_usage() {
    println!(
        "Usage: xtask <lcm|lcm-build|lcm-size|lcm-ota|stage0> [ARGS...]\n\
 lcm: build, audit, and report PintV and ADV2 bench-OTA budgets\n\
 lcm-build [--board pintv|adv2] [--bench-ota] [--out-dir DIR]\n\
 lcm-size: link all six Cortex-M0 profiles against budget.ld\n\
 lcm-ota --slot <0|1> --version <N> --factory <PATH> [--board B] [--ble-name NAME] [--bench-ota] [--dry-run]\n\
 stage0: build and audit Stage 0, Stage 1 + App, and legacy migrator profiles"
    )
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
    Lcm,
    LcmSize,
    LcmBuild(LcmBuildInvocation),
    LcmOta(LcmOtaInvocation),
    Stage0,
}

fn parse_args(args: &[String]) -> Result<Task, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("missing LCM task".into());
    };
    match command.as_str() {
        "lcm" if rest.is_empty() => Ok(Task::Lcm),
        "lcm-size" if rest.is_empty() => Ok(Task::LcmSize),
        "lcm" | "lcm-size" => Err(format!(
            "task `{command}` does not accept extra arguments: {rest:?}"
        )),
        "lcm-build" => parse_lcm_build(rest).map(Task::LcmBuild),
        "lcm-ota" => parse_lcm_ota(rest).map(Task::LcmOta),
        "stage0" if rest.is_empty() => Ok(Task::Stage0),
        "stage0" => Err(format!(
            "task `stage0` does not accept extra arguments: {rest:?}"
        )),
        _ => Err(format!("unknown LCM task `{command}`")),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage0AuditPolicy {
    Standalone,
    Stage1App,
    LegacyMigratorSlotA,
    LegacyMigratorSlotB,
}

impl Stage0AuditPolicy {
    const fn cli_args(self) -> &'static [&'static str] {
        match self {
            Self::Standalone => &[],
            Self::Stage1App => &["--stage1"],
            Self::LegacyMigratorSlotA => &["--migrate", "--migrate-slot", "0"],
            Self::LegacyMigratorSlotB => &["--migrate", "--migrate-slot", "1"],
        }
    }
}

fn pad_stage0_image(image: &Path, out: &Path) -> Result<(), String> {
    let mut padded = vec![0xff; 2560];
    let raw = fs::read(image).map_err(|e| format!("{}: {e}", image.display()))?;
    if raw.len() > padded.len() {
        return Err(format!(
            "{} exceeds Stage 0 2,560 B region",
            image.display()
        ));
    }
    padded[..raw.len()].copy_from_slice(&raw);
    fs::write(out, padded).map_err(|e| format!("{}: {e}", out.display()))
}

fn build_stage0_migrator_pair(
    root: &Path,
    target_dir: &Path,
    release: &Path,
    label: &str,
    suffix: &str,
    padded_stage0: &Path,
    rows: &mut Vec<(String, u64, usize, usize)>,
) -> Result<(PathBuf, PathBuf), String> {
    const MIGRATE_A_BASE: u32 = 0x0800_2000;
    const MIGRATE_A_END: u32 = 0x0800_2f80;
    const MIGRATE_B_BASE: u32 = 0x0800_3000;
    const MIGRATE_B_END: u32 = 0x0800_3f80;

    let mut out = Vec::with_capacity(2);
    for (bin, base, end, policy) in [
        (
            "lcm-stage0-migrate",
            MIGRATE_A_BASE,
            MIGRATE_A_END,
            Stage0AuditPolicy::LegacyMigratorSlotA,
        ),
        (
            "lcm-stage0-migrate-b",
            MIGRATE_B_BASE,
            MIGRATE_B_END,
            Stage0AuditPolicy::LegacyMigratorSlotB,
        ),
    ] {
        build_stage0_bin(root, target_dir, bin, "pintv", Some(padded_stage0))?;
        let elf = release.join(bin);
        let image = release.join(format!("{bin}-{suffix}.bin"));
        objcopy_binary(&elf, &image)?;
        verify_stage0_artifact(root, target_dir, &elf, &image, base, end, policy)?;
        let bytes = fs::metadata(&image)
            .map_err(|e| format!("{}: {e}", image.display()))?
            .len();
        let ramcode = elf_section_size(&elf, ".ramcode")?;
        rows.push((
            format!("{bin} {label}"),
            bytes,
            ramcode,
            2048usize.saturating_sub(ramcode),
        ));
        out.push(image);
    }
    let migrate_b = out
        .pop()
        .ok_or_else(|| "missing Slot B migrator".to_owned())?;
    let migrate_a = out
        .pop()
        .ok_or_else(|| "missing Slot A migrator".to_owned())?;
    Ok((migrate_a, migrate_b))
}

fn run_lcm_flash_stage0(
    root: &Path,
    target_dir: &Path,
    subcommand: &str,
    args: &[&OsStr],
    out_path: &Path,
) -> Result<(PathBuf, usize, String), String> {
    let _ = fs::remove_file(out_path);
    let mut command = Command::new(cargo_program());
    command
        .current_dir(root)
        .args(["run", "--locked", "-p", "lcm-flash", "--target-dir"])
        .arg(target_dir)
        .args(["--", "stage0", subcommand]);
    for arg in args {
        command.arg(arg);
    }
    command.arg(out_path);
    command_status(&mut command)?;
    let bytes = fs::read(out_path).map_err(|e| format!("{}: {e}", out_path.display()))?;
    let digest = sha256_hex(&bytes);
    Ok((out_path.to_path_buf(), bytes.len(), digest))
}

fn run_stage0(root: &Path) -> Result<(), String> {
    const TARGET: &str = "thumbv6m-none-eabi";
    const STAGE0_BASE: u32 = 0x0800_0000;
    const STAGE0_END: u32 = 0x0800_0a00;
    const STAGE1_BASE: u32 = 0x0800_0a00;
    const STAGE1_END: u32 = 0x0800_3f80;
    let target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let release = target_dir.join(TARGET).join("release");
    let mut rows = Vec::new();
    let mut padded_pintv = None;
    let mut padded_bench = None;
    let mut stage0_pintv_bin = None;
    let mut stage0_bench_bin = None;
    let mut stage1_pintv_bin = None;
    let mut stage1_adv2_bench_bin = None;

    for (bin, board, bench) in [
        ("lcm-stage0", "pintv", false),
        ("lcm-stage0", "pintv", true),
        ("lcm-stage1-app", "pintv", false),
        ("lcm-stage1-app", "pintv", true),
        ("lcm-stage1-app", "adv2", false),
        ("lcm-stage1-app", "adv2", true),
    ] {
        let features = if bench {
            format!("{board},bench-ota")
        } else {
            board.to_owned()
        };
        build_stage0_bin(root, &target_dir, bin, &features, None)?;
        let elf = release.join(bin);
        let image = release.join(format!("{bin}-{features}.bin"));
        objcopy_binary(&elf, &image)?;
        let (base, end, policy) = if bin == "lcm-stage0" {
            (STAGE0_BASE, STAGE0_END, Stage0AuditPolicy::Standalone)
        } else {
            (STAGE1_BASE, STAGE1_END, Stage0AuditPolicy::Stage1App)
        };
        verify_stage0_artifact(root, &target_dir, &elf, &image, base, end, policy)?;
        let bytes = fs::metadata(&image)
            .map_err(|e| format!("{}: {e}", image.display()))?
            .len();
        let ramcode = elf_section_size(&elf, ".ramcode")?;
        rows.push((
            format!("{bin} {features}"),
            bytes,
            ramcode,
            2048usize.saturating_sub(ramcode),
        ));
        if bin == "lcm-stage0" && board == "pintv" && !bench {
            let path = release.join("lcm-stage0-pintv-padded.bin");
            pad_stage0_image(&image, &path)?;
            padded_pintv = Some(path);
            stage0_pintv_bin = Some(image);
        } else if bin == "lcm-stage0" && board == "pintv" && bench {
            let path = release.join("lcm-stage0-pintv-bench-ota-padded.bin");
            pad_stage0_image(&image, &path)?;
            padded_bench = Some(path);
            stage0_bench_bin = Some(image);
        } else if bin == "lcm-stage1-app" && board == "pintv" && !bench {
            stage1_pintv_bin = Some(image);
        } else if bin == "lcm-stage1-app" && board == "adv2" && bench {
            stage1_adv2_bench_bin = Some(image);
        }
    }

    let padded = padded_pintv.ok_or_else(|| "missing padded PintV Stage 0 image".to_owned())?;
    let padded_bench =
        padded_bench.ok_or_else(|| "missing padded bench-ota Stage 0 image".to_owned())?;
    let (migrate_a_bin, migrate_b_bin) = build_stage0_migrator_pair(
        root,
        &target_dir,
        &release,
        "pintv",
        "pintv",
        &padded,
        &mut rows,
    )?;
    let (migrate_a_bench_bin, migrate_b_bench_bin) = build_stage0_migrator_pair(
        root,
        &target_dir,
        &release,
        "pintv,bench-ota",
        "pintv-bench-ota",
        &padded_bench,
        &mut rows,
    )?;

    let stage0_bin = stage0_pintv_bin.ok_or_else(|| "missing PintV Stage 0 image".to_owned())?;
    let stage0_bench_bin =
        stage0_bench_bin.ok_or_else(|| "missing bench-ota Stage 0 image".to_owned())?;
    let stage1_bin = stage1_pintv_bin.ok_or_else(|| "missing PintV Stage 1 image".to_owned())?;
    let stage1_adv2_bench_bin =
        stage1_adv2_bench_bin.ok_or_else(|| "missing ADV2 bench-ota Stage 1 image".to_owned())?;

    let artifacts = [
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "export",
            &[OsStr::new("1"), stage1_bin.as_os_str()],
            &release.join("lcm-stage0-pintv-v1.lcm"),
        )?,
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "migrate-export",
            &[
                stage0_bin.as_os_str(),
                OsStr::new("2"),
                migrate_a_bin.as_os_str(),
                migrate_b_bin.as_os_str(),
            ],
            &release.join("lcm-stage0-migrate-pintv-v2.lcm"),
        )?,
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "bundle",
            &[
                stage0_bin.as_os_str(),
                OsStr::new("1"),
                stage1_bin.as_os_str(),
            ],
            &release.join("lcm-stage0-pintv-v1-stlink.bin"),
        )?,
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "migrate-export",
            &[
                stage0_bench_bin.as_os_str(),
                OsStr::new("10"),
                migrate_a_bench_bin.as_os_str(),
                migrate_b_bench_bin.as_os_str(),
            ],
            &release.join("lcm-stage0-migrate-bench-ota-v10.lcm"),
        )?,
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "export",
            &[OsStr::new("1"), stage1_adv2_bench_bin.as_os_str()],
            &release.join("lcm-stage0-adv2-bench-ota-v1.lcm"),
        )?,
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "export",
            &[OsStr::new("2"), stage1_adv2_bench_bin.as_os_str()],
            &release.join("lcm-stage0-adv2-bench-ota-v2.lcm"),
        )?,
        run_lcm_flash_stage0(
            root,
            &target_dir,
            "bundle",
            &[
                stage0_bench_bin.as_os_str(),
                OsStr::new("1"),
                stage1_adv2_bench_bin.as_os_str(),
            ],
            &release.join("lcm-stage0-adv2-bench-ota-v1-stlink.bin"),
        )?,
    ];

    print!("{}", format_stage0_budget_table(&rows));
    println!("\nExported Stage 0 Artifacts:");
    for (path, len, digest) in artifacts {
        println!("  {} ({len} B) sha256={digest}", path.display());
    }
    Ok(())
}

fn format_stage0_budget_table(rows: &[(String, u64, usize, usize)]) -> String {
    let mut out = String::from("Stage 0 / Stage 1 / Migrator Flash & Stack Budget Summary\n");
    out.push_str(&format!(
        "{:<38} {:>10} {:>12} {:>14}\n",
        "Image", "Flash", ".ramcode", "Stack left"
    ));
    out.push_str(&format!("{}\n", "-".repeat(78)));
    for (name, flash, ram, stack) in rows {
        out.push_str(&format!(
            "{name:<38} {flash:>8} B {ram:>10} B {stack:>12} B\n"
        ));
    }
    out
}

fn build_stage0_bin(
    root: &Path,
    target_dir: &Path,
    bin: &str,
    features: &str,
    migrate: Option<&Path>,
) -> Result<(), String> {
    let mut command = Command::new(cargo_program());
    command
        .current_dir(root)
        .args([
            "rustc",
            "--locked",
            "-p",
            "lcm-fw",
            "--target",
            "thumbv6m-none-eabi",
            "--release",
            "--no-default-features",
            "--features",
            features,
            "--bin",
            bin,
            "--target-dir",
        ])
        .arg(target_dir)
        .args(["--", "-Cllvm-args=-inline-threshold=40"]);
    if let Some(path) = migrate {
        command.env("LCM_STAGE0_MIGRATE_BIN", path);
        let flags = env::var("RUSTFLAGS").unwrap_or_default();
        command.env(
            "RUSTFLAGS",
            format!("{flags} --cfg stage0_migrate_image").trim(),
        );
    }
    command_status(&mut command)
}

fn objcopy_binary(elf: &Path, image: &Path) -> Result<(), String> {
    command_status(
        Command::new("arm-none-eabi-objcopy")
            .args(["-O", "binary"])
            .arg(elf)
            .arg(image),
    )
}

fn parse_sysv_section_size(output: &str, section: &str) -> Result<usize, String> {
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some(section) {
            let size = fields
                .next()
                .ok_or_else(|| format!("missing {section} size in arm-none-eabi-size output"))?;
            return size
                .parse::<usize>()
                .map_err(|e| format!("invalid {section} size `{size}`: {e}"));
        }
    }
    Ok(0)
}

fn elf_section_size(elf: &Path, section: &str) -> Result<usize, String> {
    let output = command_stdout(Command::new("arm-none-eabi-size").arg("-A").arg(elf))?;
    parse_sysv_section_size(&output, section)
}

fn verify_stage0_artifact(
    root: &Path,
    target_dir: &Path,
    elf: &Path,
    image: &Path,
    base: u32,
    end: u32,
    policy: Stage0AuditPolicy,
) -> Result<(), String> {
    let elf_bytes = fs::read(elf).map_err(|e| format!("{}: {e}", elf.display()))?;
    verify_elf_pt_load_bounds(&elf_bytes, &elf.display().to_string(), base, end, true)?;
    let ramcode = elf_section_size(elf, ".ramcode")?;
    if ramcode > 256 {
        return Err(format!(
            "{} .ramcode is {ramcode} B (limit 256 B)",
            elf.display()
        ));
    }
    for section in [".data", ".bss"] {
        let size = elf_section_size(elf, section)?;
        if size != 0 {
            return Err(format!(
                "{} {section} is {size} B (must be zero)",
                elf.display()
            ));
        }
    }
    let symbols = command_stdout(Command::new("arm-none-eabi-nm").arg("-C").arg(elf))?;
    audit_lcm_nm_output(&symbols, &elf.display().to_string())?;
    let mut command = Command::new(cargo_program());
    command
        .current_dir(root)
        .args(["run", "--locked", "-p", "lcm-flash", "--target-dir"])
        .arg(target_dir)
        .arg("--")
        .arg("audit");
    command.args(policy.cli_args());
    let output = command_stdout(command.arg(image))?;
    if !output.contains("audit passed") {
        return Err(format!("lcm-flash audit did not pass: {output}"));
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

const LCM_TARGET: &str = "thumbv6m-none-eabi";
const LCM_LOADER_LIMIT: u64 = 8_160;
const LCM_APP_LIMIT: u64 = 3_968;
const LCM_RAMCODE_LIMIT: usize = 256;
const LCM_DEFAULT_BLE_NAME: &str = "VESC BLE UART";
const LCM_INLINE_THRESHOLD_ARG: &str = "-Cllvm-args=-inline-threshold=40";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LcmBoard {
    Pintv,
    Adv2,
}

impl LcmBoard {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "pintv" => Ok(Self::Pintv),
            "adv2" => Ok(Self::Adv2),
            other => Err(format!(
                "invalid LCM board `{other}` (expected `pintv` or `adv2`)"
            )),
        }
    }

    fn features(self, bench_ota: bool) -> &'static str {
        // `lcm-loader`, `lcm-a`, and `lcm-b` declare `required-features = ["pintv"]`
        // in `crates/lcm-fw/Cargo.toml`; adding `adv2` switches `SelectedBoard`
        // to `lcm_core::Adv2`.
        match (self, bench_ota) {
            (Self::Pintv, false) => "pintv",
            (Self::Pintv, true) => "pintv,bench-ota",
            (Self::Adv2, false) => "pintv,adv2",
            (Self::Adv2, true) => "pintv,adv2,bench-ota",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LcmProfile {
    board: LcmBoard,
    bench_ota: bool,
}

impl LcmProfile {
    const PINTV: Self = Self {
        board: LcmBoard::Pintv,
        bench_ota: false,
    };
    const ADV2_BENCH_OTA: Self = Self {
        board: LcmBoard::Adv2,
        bench_ota: true,
    };

    fn label(self) -> &'static str {
        match (self.board, self.bench_ota) {
            (LcmBoard::Pintv, false) => "pintv",
            (LcmBoard::Pintv, true) => "pintv,bench-ota",
            (LcmBoard::Adv2, false) => "adv2",
            (LcmBoard::Adv2, true) => "adv2,bench-ota",
        }
    }

    fn features(self) -> &'static str {
        self.board.features(self.bench_ota)
    }

    fn target_subdir(self) -> Option<&'static str> {
        match (self.board, self.bench_ota) {
            // Keep default `target/thumbv6m-none-eabi/release/lcm-*.bin` as `pintv`.
            (LcmBoard::Pintv, false) => None,
            (LcmBoard::Pintv, true) => Some("lcm-profiles/pintv-bench-ota"),
            (LcmBoard::Adv2, false) => Some("lcm-profiles/adv2"),
            (LcmBoard::Adv2, true) => Some("lcm-profiles/adv2-bench-ota"),
        }
    }

    fn build_target_dir(self, base_target_dir: &Path) -> PathBuf {
        match self.target_subdir() {
            Some(subdir) => base_target_dir.join(subdir),
            None => base_target_dir.to_path_buf(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct LcmBuildInvocation {
    board: LcmBoard,
    bench_ota: bool,
    out_dir: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
struct LcmOtaInvocation {
    board: LcmBoard,
    slot: u8,
    version: u32,
    factory: PathBuf,
    ble_name: String,
    bench_ota: bool,
    dry_run: bool,
}

fn parse_lcm_build(rest: &[String]) -> Result<LcmBuildInvocation, String> {
    let mut board = LcmBoard::Pintv;
    let mut bench_ota = false;
    let mut out_dir = None;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--board" => {
                let value = next_deploy_value(&mut args, arg)?;
                board = LcmBoard::parse(&value)?;
            }
            "--bench-ota" => bench_ota = true,
            "--out-dir" => {
                let value = next_deploy_value(&mut args, arg)?;
                out_dir = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--board=") => {
                let value = value_after_equals(arg, "--board")?;
                board = LcmBoard::parse(&value)?;
            }
            _ if arg.starts_with("--out-dir=") => {
                let value = value_after_equals(arg, "--out-dir")?;
                out_dir = Some(PathBuf::from(value));
            }
            other => {
                return Err(format!(
                    "unknown argument `{other}` for `cargo xtask lcm-build`"
                ));
            }
        }
    }
    Ok(LcmBuildInvocation {
        board,
        bench_ota,
        out_dir,
    })
}

fn parse_lcm_slot(value: &str) -> Result<u8, String> {
    match value {
        "0" => Ok(0),
        "1" => Ok(1),
        other => Err(format!("invalid --slot `{other}` (expected `0` or `1`)")),
    }
}

fn parse_lcm_version(value: &str) -> Result<u32, String> {
    let version = value
        .parse::<u32>()
        .map_err(|_| format!("invalid --version `{value}` (expected integer >= 1)"))?;
    if version == 0 {
        return Err("invalid --version `0` (must be >= 1)".to_owned());
    }
    Ok(version)
}

fn parse_lcm_ota(rest: &[String]) -> Result<LcmOtaInvocation, String> {
    let mut board = LcmBoard::Adv2;
    let mut slot = None;
    let mut version = None;
    let mut factory = None;
    let mut ble_name = LCM_DEFAULT_BLE_NAME.to_owned();
    let mut bench_ota = false;
    let mut dry_run = false;
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--board" => {
                let value = next_deploy_value(&mut args, arg)?;
                board = LcmBoard::parse(&value)?;
            }
            "--slot" => {
                let value = next_deploy_value(&mut args, arg)?;
                slot = Some(parse_lcm_slot(&value)?);
            }
            "--version" => {
                let value = next_deploy_value(&mut args, arg)?;
                version = Some(parse_lcm_version(&value)?);
            }
            "--factory" => {
                let value = next_deploy_value(&mut args, arg)?;
                factory = Some(PathBuf::from(value));
            }
            "--ble-name" => {
                let value = next_deploy_value(&mut args, arg)?;
                if value.is_empty() {
                    return Err("value for `--ble-name` cannot be empty".to_owned());
                }
                ble_name = value;
            }
            "--bench-ota" => bench_ota = true,
            "--dry-run" => dry_run = true,
            _ if arg.starts_with("--board=") => {
                let value = value_after_equals(arg, "--board")?;
                board = LcmBoard::parse(&value)?;
            }
            _ if arg.starts_with("--slot=") => {
                let value = value_after_equals(arg, "--slot")?;
                slot = Some(parse_lcm_slot(&value)?);
            }
            _ if arg.starts_with("--version=") => {
                let value = value_after_equals(arg, "--version")?;
                version = Some(parse_lcm_version(&value)?);
            }
            _ if arg.starts_with("--factory=") => {
                let value = value_after_equals(arg, "--factory")?;
                factory = Some(PathBuf::from(value));
            }
            _ if arg.starts_with("--ble-name=") => {
                ble_name = value_after_equals(arg, "--ble-name")?;
            }
            other => {
                return Err(format!(
                    "unknown argument `{other}` for `cargo xtask lcm-ota`"
                ));
            }
        }
    }
    let slot = slot.ok_or_else(|| "missing required `--slot <0|1>`".to_owned())?;
    let version = version.ok_or_else(|| "missing required `--version <u32>`".to_owned())?;
    let factory = factory.ok_or_else(|| "missing required `--factory <path>`".to_owned())?;
    Ok(LcmOtaInvocation {
        board,
        slot,
        version,
        factory,
        ble_name,
        bench_ota,
        dry_run,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LcmBinaryArtifact {
    name: &'static str,
    elf_path: PathBuf,
    bin_path: PathBuf,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LcmProfileBuild {
    profile: LcmProfile,
    loader: LcmBinaryArtifact,
    app_a: LcmBinaryArtifact,
    app_b: LcmBinaryArtifact,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LcmProfileBudget {
    profile: String,
    loader_bytes: u64,
    ramcode_bytes: Option<usize>,
    app_a_bytes: u64,
    app_b_bytes: u64,
    stack_loader_main: Option<usize>,
    stack_maintenance: Option<usize>,
    stack_run_app: Option<usize>,
}

fn format_commas(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn format_size_with_headroom(bytes: u64, limit: u64) -> String {
    if bytes <= limit {
        format!(
            "{} B (+{} B)",
            format_commas(bytes),
            format_commas(limit - bytes)
        )
    } else {
        format!(
            "{} B (-{} B)",
            format_commas(bytes),
            format_commas(bytes - limit)
        )
    }
}

fn format_ramcode_with_headroom(bytes: Option<usize>, limit: usize) -> String {
    match bytes {
        Some(value) => format_size_with_headroom(value as u64, limit as u64),
        None => "n/a".to_owned(),
    }
}

fn format_stack_cell(bytes: Option<usize>) -> String {
    match bytes {
        Some(value) => format!("{} B", format_commas(value as u64)),
        None => "inlined".to_owned(),
    }
}

fn format_lcm_budget_table(rows: &[LcmProfileBudget]) -> String {
    let headers = [
        "Profile".to_owned(),
        format!("Loader ({} B)", format_commas(LCM_LOADER_LIMIT)),
        format!(".ramcode ({LCM_RAMCODE_LIMIT} B)"),
        format!("App A ({} B)", format_commas(LCM_APP_LIMIT)),
        format!("App B ({} B)", format_commas(LCM_APP_LIMIT)),
        "Stack (loader / maint / app)".to_owned(),
    ];
    let formatted_rows: Vec<[String; 6]> = rows
        .iter()
        .map(|row| {
            [
                row.profile.clone(),
                format_size_with_headroom(row.loader_bytes, LCM_LOADER_LIMIT),
                format_ramcode_with_headroom(row.ramcode_bytes, LCM_RAMCODE_LIMIT),
                format_size_with_headroom(row.app_a_bytes, LCM_APP_LIMIT),
                format_size_with_headroom(row.app_b_bytes, LCM_APP_LIMIT),
                format!(
                    "{} / {} / {}",
                    format_stack_cell(row.stack_loader_main),
                    format_stack_cell(row.stack_maintenance),
                    format_stack_cell(row.stack_run_app),
                ),
            ]
        })
        .collect();
    let mut widths = [0usize; 6];
    for col in 0..6 {
        widths[col] = headers[col].len();
        for row in &formatted_rows {
            widths[col] = widths[col].max(row[col].len());
        }
    }
    let sep_len: usize = widths.iter().sum::<usize>() + 2 * 5;
    let mut out = String::new();
    out.push_str("LCM Flash & Stack Budget Summary\n");
    push_table_row(&mut out, &headers, &widths);
    out.push_str(&"-".repeat(sep_len));
    out.push('\n');
    for row in &formatted_rows {
        push_table_row(&mut out, row, &widths);
    }
    out
}

fn push_table_row(out: &mut String, cols: &[String; 6], widths: &[usize; 6]) {
    for col in 0..6 {
        if col > 0 {
            out.push_str("  ");
        }
        out.push_str(&cols[col]);
        if col < 5 {
            let pad = widths[col].saturating_sub(cols[col].len());
            for _ in 0..pad {
                out.push(' ');
            }
        }
    }
    out.push('\n');
}

fn parse_ramcode_size(size_a_output: &str) -> Option<usize> {
    for line in size_a_output.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some(".ramcode")
            && let Some(size_str) = parts.next()
            && let Ok(size) = size_str.parse::<usize>()
        {
            return Some(size);
        }
    }
    None
}

fn is_rust_hash_segment(segment: &str) -> bool {
    let Some(hex) = segment.strip_prefix('h') else {
        return false;
    };
    hex.len() >= 8 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

fn header_symbol_matches(header_line: &str, target: &str) -> bool {
    let trimmed = header_line.trim();
    let Some(start) = trimmed.rfind('<') else {
        return false;
    };
    let Some(rest) = trimmed.get(start + 1..) else {
        return false;
    };
    let Some(symbol) = rest.strip_suffix(">:") else {
        return false;
    };
    let symbol = symbol.split(".llvm.").next().unwrap_or(symbol);
    let mut parts: Vec<&str> = symbol.split("::").collect();
    if let Some(last) = parts.last()
        && is_rust_hash_segment(last)
    {
        parts.pop();
    }
    parts.last().copied() == Some(target)
}

fn strip_disasm_instruction(line: &str) -> Option<&str> {
    let no_comment = line
        .split(';')
        .next()
        .unwrap_or(line)
        .split('@')
        .next()
        .unwrap_or(line)
        .split("//")
        .next()
        .unwrap_or(line);
    let (_, after_addr) = no_comment.split_once(':')?;
    // In `arm-none-eabi-objdump -d`, columns are `<addr>:\t<hex words>\t<insn>`.
    // Prefer tab splitting when available; fall back to skipping 1-2 hex tokens.
    if after_addr.contains('\t') {
        let mut fields = after_addr
            .split('\t')
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let first = fields.next()?;
        let is_hex_bytes = first
            .split_whitespace()
            .all(|tok| !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_hexdigit()));
        if is_hex_bytes {
            let rest_start = after_addr.find(first)? + first.len();
            let insn = after_addr.get(rest_start..)?.trim();
            return (!insn.is_empty()).then_some(insn);
        }
    }
    let mut remaining = after_addr.trim_start();
    let mut skipped_hex = 0usize;
    while skipped_hex < 2 {
        let Some((tok, tail)) = remaining.split_once(char::is_whitespace) else {
            break;
        };
        if (tok.len() == 4 || tok.len() == 8) && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
            remaining = tail.trim_start();
            skipped_hex += 1;
        } else {
            break;
        }
    }
    let insn = remaining.trim();
    (!insn.is_empty()).then_some(insn)
}

fn parse_register_list_count(insn: &str) -> Option<usize> {
    let open = insn.find('{')?;
    let close = insn.find('}')?;
    if close <= open {
        return None;
    }
    let body = insn.get(open + 1..close)?;
    let mut count = 0usize;
    for item in body.split(',') {
        let reg = item.trim();
        if reg.is_empty() {
            continue;
        }
        if let Some((start, end)) = reg.split_once('-') {
            let start_num = start
                .trim()
                .strip_prefix('r')
                .and_then(|s| s.parse::<usize>().ok());
            let end_num = end
                .trim()
                .strip_prefix('r')
                .and_then(|s| s.parse::<usize>().ok());
            match (start_num, end_num) {
                (Some(s), Some(e)) if e >= s => count += e - s + 1,
                _ => return None,
            }
        } else {
            count += 1;
        }
    }
    Some(count)
}

fn parse_sub_sp_immediate(operands: &str) -> Option<usize> {
    let first_op = operands.split(',').next()?.trim();
    if first_op != "sp" {
        return None;
    }
    let (_, after_hash) = operands.split_once('#')?;
    let token = after_hash
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .next()?
        .trim();
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        usize::from_str_radix(hex, 16).ok()
    } else {
        token.parse::<usize>().ok()
    }
}

fn is_high_or_sp_reg(reg: &str) -> bool {
    let r = reg.trim().to_ascii_lowercase();
    r == "r8"
        || r == "r9"
        || r == "r10"
        || r == "r11"
        || r == "r12"
        || r == "sl"
        || r == "fp"
        || r == "ip"
        || r == "sp"
}

fn parse_thumb_stack_frame(disassembly: &str, function_name: &str) -> Option<usize> {
    let mut in_func = false;
    let mut frame_bytes = 0usize;
    let mut saw_alloc = false;

    for line in disassembly.lines() {
        let trimmed = line.trim();
        if !in_func {
            if header_symbol_matches(trimmed, function_name) {
                in_func = true;
            }
            continue;
        }
        if trimmed.is_empty() || (trimmed.ends_with(">:") && trimmed.contains('<')) {
            break;
        }
        let Some(insn) = strip_disasm_instruction(line) else {
            continue;
        };
        let (mnemonic, operands) = match insn.split_once(char::is_whitespace) {
            Some((m, rest)) => (m.trim().to_ascii_lowercase(), rest.trim()),
            None => (insn.to_ascii_lowercase(), ""),
        };
        if mnemonic == "push" || mnemonic == "push.w" {
            if let Some(regs) = parse_register_list_count(operands) {
                frame_bytes = frame_bytes.saturating_add(regs.saturating_mul(4));
                saw_alloc = true;
                continue;
            }
            break;
        }
        if (mnemonic == "sub" || mnemonic == "sub.w")
            && let Some(imm) = parse_sub_sp_immediate(operands)
        {
            frame_bytes = frame_bytes.saturating_add(imm);
            saw_alloc = true;
            continue;
        }
        if mnemonic == "mov"
            && let Some((_, src)) = operands.split_once(',')
            && is_high_or_sp_reg(src)
        {
            continue;
        }
        if mnemonic == "add" && operands.starts_with("r7, sp") {
            continue;
        }
        if mnemonic == "nop" {
            continue;
        }
        if saw_alloc
            || mnemonic == "pop"
            || mnemonic == "pop.w"
            || mnemonic == "bx"
            || mnemonic == "bl"
            || mnemonic == "blx"
            || mnemonic == "b"
            || mnemonic.starts_with("b.")
        {
            break;
        }
    }

    in_func.then_some(frame_bytes)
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

fn ensure_lcm_flash(root: &Path, base_target_dir: &Path) -> Result<PathBuf, String> {
    command_status(
        Command::new(cargo_program())
            .current_dir(root)
            .args(["build", "--locked", "-p", "lcm-flash", "--target-dir"])
            .arg(base_target_dir),
    )?;
    Ok(base_target_dir.join("debug").join("lcm-flash"))
}

fn build_and_audit_lcm_profile(
    root: &Path,
    base_target_dir: &Path,
    lcm_flash: &Path,
    profile: LcmProfile,
) -> Result<LcmProfileBuild, String> {
    let target_dir = profile.build_target_dir(base_target_dir);
    let release_dir = target_dir.join(LCM_TARGET).join("release");
    let features = profile.features();
    let mut built = Vec::with_capacity(3);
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
                    LCM_TARGET,
                    "--no-default-features",
                    "--features",
                    features,
                    "--bin",
                    name,
                    "--target-dir",
                ])
                .arg(&target_dir)
                .args(["--", LCM_INLINE_THRESHOLD_ARG]),
        )?;
        let elf = release_dir.join(name);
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
        let bin_bytes = fs::read(&bin).map_err(|e| format!("read {}: {e}", bin.display()))?;
        let bytes = bin_bytes.len() as u64;
        let sha256 = sha256_hex(&bin_bytes);
        eprintln!("[{}] {} ({bytes} bytes)", profile.label(), bin.display());
        built.push(LcmBinaryArtifact {
            name,
            elf_path: elf,
            bin_path: bin,
            bytes,
            sha256,
        });
    }

    let mut iter = built.into_iter();
    let loader = iter
        .next()
        .ok_or_else(|| "missing built lcm-loader artifact".to_owned())?;
    let app_a = iter
        .next()
        .ok_or_else(|| "missing built lcm-a artifact".to_owned())?;
    let app_b = iter
        .next()
        .ok_or_else(|| "missing built lcm-b artifact".to_owned())?;

    command_status(
        Command::new(lcm_flash)
            .current_dir(root)
            .arg("audit")
            .arg(&loader.bin_path),
    )?;
    for (bin_path, slot) in [(&app_a.bin_path, "0"), (&app_b.bin_path, "1")] {
        command_status(
            Command::new(lcm_flash)
                .current_dir(root)
                .args(["audit", "--slot", slot])
                .arg(bin_path),
        )?;
    }

    Ok(LcmProfileBuild {
        profile,
        loader,
        app_a,
        app_b,
    })
}

fn collect_lcm_profile_budget(
    root: &Path,
    build: &LcmProfileBuild,
) -> Result<LcmProfileBudget, String> {
    let size_out = command_stdout(
        Command::new("arm-none-eabi-size")
            .current_dir(root)
            .arg("-A")
            .arg(&build.loader.elf_path),
    )?;
    let loader_disasm = command_stdout(
        Command::new("arm-none-eabi-objdump")
            .current_dir(root)
            .args(["-d", "-C"])
            .arg(&build.loader.elf_path),
    )?;
    let app_a_disasm = command_stdout(
        Command::new("arm-none-eabi-objdump")
            .current_dir(root)
            .args(["-d", "-C"])
            .arg(&build.app_a.elf_path),
    )?;
    Ok(LcmProfileBudget {
        profile: build.profile.label().to_owned(),
        loader_bytes: build.loader.bytes,
        ramcode_bytes: parse_ramcode_size(&size_out),
        app_a_bytes: build.app_a.bytes,
        app_b_bytes: build.app_b.bytes,
        stack_loader_main: parse_thumb_stack_frame(&loader_disasm, "loader_main"),
        stack_maintenance: parse_thumb_stack_frame(&loader_disasm, "maintenance"),
        stack_run_app: parse_thumb_stack_frame(&app_a_disasm, "run_app"),
    })
}

fn copy_lcm_bins_to_out_dir(
    build: &LcmProfileBuild,
    out_dir: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    fs::create_dir_all(out_dir)
        .map_err(|e| format!("create output dir `{}`: {e}", out_dir.display()))?;
    let loader_dst = out_dir.join("lcm-loader.bin");
    let app_a_dst = out_dir.join("lcm-a.bin");
    let app_b_dst = out_dir.join("lcm-b.bin");
    for (src, dst) in [
        (&build.loader.bin_path, &loader_dst),
        (&build.app_a.bin_path, &app_a_dst),
        (&build.app_b.bin_path, &app_b_dst),
    ] {
        fs::copy(src, dst)
            .map_err(|e| format!("copy {} -> {}: {e}", src.display(), dst.display()))?;
    }
    Ok((loader_dst, app_a_dst, app_b_dst))
}

fn run_lcm(root: &Path) -> Result<(), String> {
    let base_target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let lcm_flash = ensure_lcm_flash(root, &base_target_dir)?;

    // Build `adv2,bench-ota` into its own subdir and `pintv` into the default
    // target dir last so existing callers see `pintv` at `target/.../release/lcm-*.bin`.
    let adv2_build = build_and_audit_lcm_profile(
        root,
        &base_target_dir,
        &lcm_flash,
        LcmProfile::ADV2_BENCH_OTA,
    )?;
    let pintv_build =
        build_and_audit_lcm_profile(root, &base_target_dir, &lcm_flash, LcmProfile::PINTV)?;

    let budgets = vec![
        collect_lcm_profile_budget(root, &pintv_build)?,
        collect_lcm_profile_budget(root, &adv2_build)?,
    ];
    print!("{}", format_lcm_budget_table(&budgets));
    Ok(())
}

fn run_lcm_build(root: &Path, invocation: &LcmBuildInvocation) -> Result<(), String> {
    let base_target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let lcm_flash = ensure_lcm_flash(root, &base_target_dir)?;
    let profile = LcmProfile {
        board: invocation.board,
        bench_ota: invocation.bench_ota,
    };
    let build = build_and_audit_lcm_profile(root, &base_target_dir, &lcm_flash, profile)?;
    let copied = match &invocation.out_dir {
        Some(dir) => {
            let resolved = resolve_caller_path(dir)?;
            Some(copy_lcm_bins_to_out_dir(&build, &resolved)?)
        }
        None => None,
    };
    let paths = match copied {
        Some((loader, app_a, app_b)) => [loader, app_a, app_b],
        None => [
            build.loader.bin_path.clone(),
            build.app_a.bin_path.clone(),
            build.app_b.bin_path.clone(),
        ],
    };
    println!(
        "Built LCM profile `{}` (features: {})",
        profile.label(),
        profile.features()
    );
    for (artifact, path) in [
        (&build.loader, &paths[0]),
        (&build.app_a, &paths[1]),
        (&build.app_b, &paths[2]),
    ] {
        println!(
            "  {}: {} ({} bytes, sha256 {})",
            artifact.name,
            path.display(),
            artifact.bytes,
            artifact.sha256
        );
    }
    Ok(())
}

fn build_lcm_ota_args(
    ble_name: &str,
    slot: u8,
    factory: &Path,
    version: u32,
    app_a: &Path,
    app_b: &Path,
) -> Vec<String> {
    // `lcm-flash ota ble` uses `vescpkg_client::DeviceArgs`, whose BLE name flag is `--device`.
    vec![
        "ota".to_owned(),
        "ble".to_owned(),
        "--device".to_owned(),
        ble_name.to_owned(),
        "--slot".to_owned(),
        slot.to_string(),
        factory.display().to_string(),
        version.to_string(),
        app_a.display().to_string(),
        app_b.display().to_string(),
    ]
}

fn format_command_arg(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\'' || ch == '\\')
    {
        format!("'{}'", arg.replace('\'', "'\\''"))
    } else {
        arg.to_owned()
    }
}

fn format_lcm_ota_command(lcm_flash: &Path, ota_args: &[String]) -> String {
    let mut parts = Vec::with_capacity(1 + ota_args.len());
    parts.push(format_command_arg(&lcm_flash.display().to_string()));
    parts.extend(ota_args.iter().map(|arg| format_command_arg(arg)));
    parts.join(" ")
}

fn run_lcm_ota(root: &Path, invocation: &LcmOtaInvocation) -> Result<(), String> {
    let base_target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let lcm_flash = ensure_lcm_flash(root, &base_target_dir)?;
    let profile = LcmProfile {
        board: invocation.board,
        bench_ota: invocation.bench_ota,
    };
    let build = build_and_audit_lcm_profile(root, &base_target_dir, &lcm_flash, profile)?;
    let factory = resolve_caller_path(&invocation.factory)?;
    let ota_args = build_lcm_ota_args(
        &invocation.ble_name,
        invocation.slot,
        &factory,
        invocation.version,
        &build.app_a.bin_path,
        &build.app_b.bin_path,
    );
    if invocation.dry_run {
        println!("Dry run (no BLE access). Would execute:");
        println!("  {}", format_lcm_ota_command(&lcm_flash, &ota_args));
        println!(
            "  profile: {} (features: {})",
            profile.label(),
            profile.features()
        );
        println!(
            "  lcm-a.bin: {} ({} bytes, sha256 {})",
            build.app_a.bin_path.display(),
            build.app_a.bytes,
            build.app_a.sha256
        );
        println!(
            "  lcm-b.bin: {} ({} bytes, sha256 {})",
            build.app_b.bin_path.display(),
            build.app_b.bytes,
            build.app_b.sha256
        );
        return Ok(());
    }
    command_status(Command::new(&lcm_flash).current_dir(root).args(&ota_args))
}

fn next_deploy_value<'a>(
    args: &mut impl Iterator<Item = &'a String>,
    flag: &str,
) -> Result<String, String> {
    match args.next() {
        Some(value) => Ok(value.clone()),
        None => Err(format!("missing value for `{flag}`")),
    }
}

fn value_after_equals(arg: &str, flag: &str) -> Result<String, String> {
    match arg.split_once('=') {
        Some((_, value)) if !value.is_empty() => Ok(value.to_owned()),
        _ => Err(format!("missing value for `{flag}`")),
    }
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

fn resolve_caller_path(candidate: &Path) -> Result<PathBuf, String> {
    if candidate.is_absolute() {
        return Ok(candidate.to_path_buf());
    }
    env::current_dir()
        .map(|cwd| cwd.join(candidate))
        .map_err(|error| format!("failed to resolve current directory: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{Task, parse_args};
    #[test]
    fn stage0_task_parses_without_arguments() {
        assert_eq!(parse_args(&["stage0".to_owned()]), Ok(Task::Stage0));
        assert!(parse_args(&["stage0".to_owned(), "--extra".to_owned()]).is_err());
    }
    #[test]
    fn stage0_budget_table_formats_flash_ramcode_and_stack() {
        let table =
            super::format_stage0_budget_table(&[("lcm-stage0 pintv".to_owned(), 2300, 192, 1856)]);
        assert!(table.contains("Stage 0 / Stage 1 / Migrator Flash & Stack Budget Summary"));
        assert!(table.contains("lcm-stage0 pintv"));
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
        super::verify_elf_pt_load_bounds(&loader, "lcm-loader", 0x0800_0000, 0x0800_1fe0, true)
            .expect("valid loader ELF");

        // Reject Option Bytes segment
        let opt_bytes = make_elf(&[
            (0x0800_0000, 0x0800_0000, 256, 256),
            (0x1fff_f800, 0x1fff_f800, 16, 16),
        ]);
        assert!(
            super::verify_elf_pt_load_bounds(
                &opt_bytes,
                "lcm-loader",
                0x0800_0000,
                0x0800_1fe0,
                true
            )
            .is_err()
        );

        // Reject app segment overlapping manifest page or SRAM VMA
        let bad_app = make_elf(&[(0x0800_2000, 0x0800_2000, 4000, 4000)]);
        assert!(
            super::verify_elf_pt_load_bounds(&bad_app, "lcm-a", 0x0800_2000, 0x0800_2f80, false)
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
        let nm_err = super::audit_lcm_nm_output(nm, "lcm-a")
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
        super::audit_lcm_nm_output(clean, "lcm-a").expect("clean ELF with Reset should pass");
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
    fn lcm_board_feature_selection_and_target_subdirs() {
        assert_eq!(super::LcmBoard::Pintv.features(false), "pintv");
        assert_eq!(super::LcmBoard::Pintv.features(true), "pintv,bench-ota");
        assert_eq!(super::LcmBoard::Adv2.features(false), "pintv,adv2");
        assert_eq!(super::LcmBoard::Adv2.features(true), "pintv,adv2,bench-ota");

        let base = std::path::Path::new("/repo/target");
        assert_eq!(super::LcmProfile::PINTV.build_target_dir(base), base);
        assert_eq!(
            super::LcmProfile::ADV2_BENCH_OTA.build_target_dir(base),
            base.join("lcm-profiles/adv2-bench-ota")
        );
    }
    #[test]
    fn parse_args_lcm_build_defaults_options_and_errors() {
        assert_eq!(
            parse_args(&["lcm-build".to_owned()]),
            Ok(Task::LcmBuild(super::LcmBuildInvocation {
                board: super::LcmBoard::Pintv,
                bench_ota: false,
                out_dir: None,
            }))
        );
        assert_eq!(
            parse_args(&[
                "lcm-build".to_owned(),
                "--board".to_owned(),
                "adv2".to_owned(),
                "--bench-ota".to_owned(),
                "--out-dir".to_owned(),
                "/tmp/out".to_owned(),
            ]),
            Ok(Task::LcmBuild(super::LcmBuildInvocation {
                board: super::LcmBoard::Adv2,
                bench_ota: true,
                out_dir: Some(std::path::PathBuf::from("/tmp/out")),
            }))
        );
        assert_eq!(
            parse_args(&[
                "lcm-build".to_owned(),
                "--board=pintv".to_owned(),
                "--out-dir=/tmp/eq".to_owned(),
            ]),
            Ok(Task::LcmBuild(super::LcmBuildInvocation {
                board: super::LcmBoard::Pintv,
                bench_ota: false,
                out_dir: Some(std::path::PathBuf::from("/tmp/eq")),
            }))
        );
        assert!(
            parse_args(&[
                "lcm-build".to_owned(),
                "--board".to_owned(),
                "xrv".to_owned()
            ])
            .is_err()
        );
        assert!(parse_args(&["lcm-build".to_owned(), "--out-dir".to_owned()]).is_err());
        assert!(parse_args(&["lcm-build".to_owned(), "--bogus".to_owned()]).is_err());
    }
    #[test]
    fn parse_args_lcm_ota_defaults_options_and_errors() {
        assert_eq!(
            parse_args(&[
                "lcm-ota".to_owned(),
                "--slot".to_owned(),
                "1".to_owned(),
                "--version".to_owned(),
                "6".to_owned(),
                "--factory".to_owned(),
                "/tmp/lcm-bench-factory.bin".to_owned(),
            ]),
            Ok(Task::LcmOta(super::LcmOtaInvocation {
                board: super::LcmBoard::Adv2,
                slot: 1,
                version: 6,
                factory: std::path::PathBuf::from("/tmp/lcm-bench-factory.bin"),
                ble_name: "VESC BLE UART".to_owned(),
                bench_ota: false,
                dry_run: false,
            }))
        );
        assert_eq!(
            parse_args(&[
                "lcm-ota".to_owned(),
                "--board=pintv".to_owned(),
                "--slot=0".to_owned(),
                "--version=42".to_owned(),
                "--factory=/tmp/f.bin".to_owned(),
                "--ble-name=Bench Board".to_owned(),
                "--bench-ota".to_owned(),
                "--dry-run".to_owned(),
            ]),
            Ok(Task::LcmOta(super::LcmOtaInvocation {
                board: super::LcmBoard::Pintv,
                slot: 0,
                version: 42,
                factory: std::path::PathBuf::from("/tmp/f.bin"),
                ble_name: "Bench Board".to_owned(),
                bench_ota: true,
                dry_run: true,
            }))
        );
        assert!(parse_args(&["lcm-ota".to_owned()]).is_err());
        assert!(
            parse_args(&[
                "lcm-ota".to_owned(),
                "--slot".to_owned(),
                "2".to_owned(),
                "--version".to_owned(),
                "1".to_owned(),
                "--factory".to_owned(),
                "f.bin".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args(&[
                "lcm-ota".to_owned(),
                "--slot".to_owned(),
                "0".to_owned(),
                "--version".to_owned(),
                "0".to_owned(),
                "--factory".to_owned(),
                "f.bin".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args(&[
                "lcm-ota".to_owned(),
                "--slot".to_owned(),
                "0".to_owned(),
                "--version".to_owned(),
                "1".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_args(&[
                "lcm-ota".to_owned(),
                "--slot".to_owned(),
                "0".to_owned(),
                "--version".to_owned(),
                "1".to_owned(),
                "--factory".to_owned(),
                "f.bin".to_owned(),
                "--ble-name=".to_owned(),
            ])
            .is_err()
        );

        let args = super::build_lcm_ota_args(
            "VESC BLE UART",
            1,
            std::path::Path::new("/tmp/factory.bin"),
            6,
            std::path::Path::new("/tmp/lcm-a.bin"),
            std::path::Path::new("/tmp/lcm-b.bin"),
        );
        assert_eq!(
            args,
            vec![
                "ota",
                "ble",
                "--device",
                "VESC BLE UART",
                "--slot",
                "1",
                "/tmp/factory.bin",
                "6",
                "/tmp/lcm-a.bin",
                "/tmp/lcm-b.bin",
            ]
        );
        assert_eq!(
            super::format_lcm_ota_command(std::path::Path::new("/bin/lcm-flash"), &args),
            "/bin/lcm-flash ota ble --device 'VESC BLE UART' --slot 1 /tmp/factory.bin 6 /tmp/lcm-a.bin /tmp/lcm-b.bin"
        );
    }
    #[test]
    fn parse_ramcode_size_extracts_exact_section() {
        let output = "\
lcm-loader  :
section              size        addr
.vectors              192   134217728
.marker                 8   134217920
.text                7120   134217928
.ramcode_extra         32   536870912
.ramcode              164   536870912
Total                7516
";
        assert_eq!(super::parse_ramcode_size(output), Some(164));
        assert_eq!(
            super::parse_ramcode_size("section size addr\n.text 100 0\n"),
            None
        );
    }
    #[test]
    fn parse_thumb_stack_frame_handles_push_sub_and_inlined_symbols() {
        let asm = "\
08000200 <lcm_loader::target::loader_main::h0123456789abcdef>:
 8000200:\tb5f0      \tpush\t{r4, r5, r6, r7, lr}
 8000202:\t4646      \tmov\tr6, r8
 8000204:\tb440      \tpush\t{r6}
 8000206:\tb0be      \tsub\tsp, #248\t@ 0xf8
 8000208:\t4810      \tldr\tr0, [pc, #64]
 800020a:\tf000 f810 \tbl\t8000230 <helper>

08000300 <lcm_loader::target::maintenance::hdeadbeefcafebabe>:
 8000300:\tb5f0      \tpush\t{r4-r7, lr}
 8000302:\tb0ff      \tsub\tsp, #0x1fc
 8000304:\tb084      \tsub\tsp, #16
 8000306:\taf00      \tadd\tr7, sp, #0
 8000308:\t4604      \tmov\tr4, r0

08000400 <lcm_loader::target::maintenance::{{closure}}>:
 8000400:\tb510      \tpush\t{r4, lr}

08000500 <lcm_fw::board::run_app>:
 8000500:\tb580      \tpush\t{r7, lr}
 8000502:\tb090      \tsub\tsp, #64
 8000504:\t2000      \tmovs\tr0, #0
";
        assert_eq!(
            super::parse_thumb_stack_frame(asm, "loader_main"),
            Some(272)
        );
        assert_eq!(
            super::parse_thumb_stack_frame(asm, "maintenance"),
            Some(544)
        );
        assert_eq!(super::parse_thumb_stack_frame(asm, "run_app"), Some(72));
        assert_eq!(super::parse_thumb_stack_frame(asm, "inlined_fn"), None);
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
    fn format_lcm_budget_table_aligns_columns_and_marks_missing_values() {
        let table = super::format_lcm_budget_table(&[
            super::LcmProfileBudget {
                profile: "pintv".to_owned(),
                loader_bytes: 7_412,
                ramcode_bytes: Some(164),
                app_a_bytes: 3_620,
                app_b_bytes: 3_620,
                stack_loader_main: Some(272),
                stack_maintenance: Some(544),
                stack_run_app: Some(72),
            },
            super::LcmProfileBudget {
                profile: "adv2,bench-ota".to_owned(),
                loader_bytes: 8_170,
                ramcode_bytes: None,
                app_a_bytes: 3_612,
                app_b_bytes: 3_612,
                stack_loader_main: Some(260),
                stack_maintenance: None,
                stack_run_app: None,
            },
        ]);
        assert!(table.contains("LCM Flash & Stack Budget Summary"));
        assert!(table.contains("7,412 B (+748 B)"));
        assert!(table.contains("8,170 B (-10 B)"));
        assert!(table.contains("164 B (+92 B)"));
        assert!(table.contains("n/a"));
        assert!(table.contains("272 B / 544 B / 72 B"));
        assert!(table.contains("260 B / inlined / inlined"));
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
