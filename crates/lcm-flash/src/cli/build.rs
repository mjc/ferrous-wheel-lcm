//! Firmware build orchestration exposed by `cargo vesc lcm build`.

use anyhow::{Context, Result, ensure};
use clap::Args;
use lcm_protocol::update::ImageVersion;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const TARGET: &str = "thumbv6m-none-eabi";

/// Build all board images, or package a custom app binary as an update image.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct BuildArgs {
    /// Firmware version embedded in generated `.lcm` files (default: 1).
    #[arg(long, default_value_t = 1)]
    pub version: u32,
    /// Package this already-built raw app instead of building the standard matrix.
    #[arg(long, requires = "output")]
    pub app: Option<PathBuf>,
    /// Custom `.lcm` output path; requires `--app`.
    #[arg(long, requires = "app")]
    pub output: Option<PathBuf>,
}

pub(crate) fn run_build(args: BuildArgs) -> Result<()> {
    let version = ImageVersion::try_new(args.version).context("image version must be non-zero")?;
    if let Some(app) = args.app {
        let raw = fs::read(&app).with_context(|| format!("read {}", app.display()))?;
        let image = crate::firmware::update::package_app(version, &raw)?;
        let output = args.output.context("--output is required with --app")?;
        crate::programmer::save_new_file(&output, &image)?;
        println!(
            "Built {} bytes for v{} at {}",
            image.len(),
            version.get(),
            output.display()
        );
        return Ok(());
    }

    let root = workspace_root()?;
    let target_dir = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let release = target_dir.join(TARGET).join("release");
    let mut rows = Vec::new();
    let mut exports = Vec::new();
    for bench in [false, true] {
        let suffix = if bench { "-bench" } else { "" };
        let loader = release.join(format!("lcm-bootloader{suffix}.bin"));
        for (bin, board) in [
            ("lcm-bootloader", "pintv"),
            ("lcm-app", "pintv"),
            ("lcm-app", "adv2"),
        ] {
            let features = if bench {
                format!("{board},bench-ota")
            } else {
                board.to_owned()
            };
            let (image, base, end, app) = if bin == "lcm-bootloader" {
                (loader.clone(), 0x0800_0000, 0x0800_0a00, false)
            } else {
                (
                    release.join(format!("lcm-app-{board}{suffix}.bin")),
                    0x0800_0a00,
                    0x0800_3f80,
                    true,
                )
            };
            build_binary(&root, &target_dir, bin, &features)?;
            let elf = release.join(bin);
            run(Command::new("arm-none-eabi-objcopy")
                .args(["-O", "binary"])
                .arg(&elf)
                .arg(&image))?;
            audit_artifact(&elf, &image, base, end, app)?;
            let bytes = fs::metadata(&image)
                .with_context(|| format!("stat {}", image.display()))?
                .len();
            let ramcode = section_size(&elf, ".ramcode")?;
            rows.push((
                format!("{bin} {features}"),
                bytes,
                ramcode,
                2048usize.saturating_sub(ramcode),
            ));
            if app {
                let raw = fs::read(&image).with_context(|| format!("read {}", image.display()))?;
                let slot = crate::firmware::update::package_app(version, &raw)?;
                let lcm_path =
                    release.join(format!("lcm-app-{board}{suffix}-v{}.lcm", version.get()));
                replace_file(&lcm_path, &slot)?;
                exports.push((lcm_path, slot.len(), crate::programmer::digest(&slot)));
                let bundle =
                    crate::firmware::update::create_bundle(&fs::read(&loader)?, version, &raw)?;
                let bundle_path = release.join(format!(
                    "lcm-factory-{board}{suffix}-v{}.bin",
                    version.get()
                ));
                replace_file(&bundle_path, &bundle)?;
                exports.push((
                    bundle_path,
                    bundle.len(),
                    crate::programmer::digest(&bundle),
                ));
                if board == "adv2" && bench && version.get() != 2 {
                    let bench_v2 = crate::firmware::update::package_app(
                        ImageVersion::try_new(2)
                            .context("fixed firmware version must be non-zero")?,
                        &raw,
                    )?;
                    let bench_v2_path = release.join("lcm-app-adv2-bench-v2.lcm");
                    replace_file(&bench_v2_path, &bench_v2)?;
                    exports.push((
                        bench_v2_path,
                        bench_v2.len(),
                        crate::programmer::digest(&bench_v2),
                    ));
                }
            }
        }
    }
    print_budget_table(&rows);
    println!("\nBuilt firmware packages:");
    for (path, len, digest) in exports {
        println!("  {} ({len} B) sha256={digest}", path.display());
    }
    Ok(())
}

pub(crate) fn run_size() -> Result<()> {
    let root = workspace_root()?;
    let target_dir = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let elf = target_dir.join(TARGET).join("release/lcm-size");
    for board in ["pintv", "xrv", "gtv", "adv-p42a", "adv-dg40", "adv2"] {
        eprintln!("Checking LCM budget for {board}");
        run(Command::new(cargo_program())
            .current_dir(&root)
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
            .arg(&target_dir))?;
        run(Command::new("arm-none-eabi-size")
            .current_dir(&root)
            .arg(&elf))?;
    }
    Ok(())
}

fn build_binary(root: &Path, target_dir: &Path, bin: &str, features: &str) -> Result<()> {
    run(Command::new(cargo_program())
        .current_dir(root)
        .args([
            "rustc",
            "--locked",
            "-p",
            "lcm-fw",
            "--target",
            TARGET,
            "--release",
            "--no-default-features",
            "--features",
            features,
            "--bin",
            bin,
            "--target-dir",
        ])
        .arg(target_dir)
        .args(["--", "-Cllvm-args=-inline-threshold=40"]))
}

fn audit_artifact(elf: &Path, image: &Path, base: u32, end: u32, app: bool) -> Result<()> {
    let bytes = fs::read(elf).with_context(|| format!("read {}", elf.display()))?;
    verify_load_bounds(&bytes, elf, base, end)?;
    let ramcode = section_size(elf, ".ramcode")?;
    ensure!(
        ramcode <= 256,
        "{} .ramcode is {ramcode} B (limit 256 B)",
        elf.display()
    );
    for section in [".data", ".bss"] {
        let size = section_size(elf, section)?;
        ensure!(
            size == 0,
            "{} {section} is {size} B (must be zero)",
            elf.display()
        );
    }
    let nm = command_output(Command::new("arm-none-eabi-nm").arg("-C").arg(elf))?;
    audit_symbols(&nm, elf)?;
    if app {
        let raw = fs::read(image).with_context(|| format!("read {}", image.display()))?;
        crate::firmware::update::validate_app(&raw)?;
    } else {
        let loaded = crate::firmware::load_main_flash(image)?;
        crate::firmware::validate_standalone_vectors(&loaded.bytes)?;
        crate::firmware::audit::verify_binary(
            crate::firmware::audit::Policy::Standalone,
            crate::chip::FLASH_BASE,
            &loaded.bytes[..loaded.used_len],
        )?;
    }
    Ok(())
}

fn verify_load_bounds(elf: &[u8], path: &Path, start: u32, end: u32) -> Result<()> {
    ensure!(
        elf.len() >= 52 && &elf[..4] == b"\x7fELF" && elf[4] == 1 && elf[5] == 1,
        "{}: expected 32-bit little-endian ELF",
        path.display()
    );
    let u16at = |n: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(
            elf.get(n..n + 2).context("truncated ELF")?.try_into()?,
        ))
    };
    let u32at = |n: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            elf.get(n..n + 4).context("truncated ELF")?.try_into()?,
        ))
    };
    let phoff = usize::try_from(u32at(28)?)?;
    let entsize = usize::from(u16at(42)?);
    let count = usize::from(u16at(44)?);
    ensure!(
        entsize >= 32 && count > 0,
        "{}: invalid ELF program header table",
        path.display()
    );
    let mut loads = 0;
    for i in 0..count {
        let p = phoff
            .checked_add(i.checked_mul(entsize).context("ELF offset overflow")?)
            .context("ELF offset overflow")?;
        if u32at(p)? != 1 {
            continue;
        }
        let vaddr = u32at(p + 8)?;
        let paddr = u32at(p + 12)?;
        let filesz = u32at(p + 16)?;
        let memsz = u32at(p + 20)?;
        if filesz == 0 && memsz == 0 {
            continue;
        }
        loads += 1;
        if filesz > 0 {
            let e = paddr.checked_add(filesz).context("ELF LMA overflow")?;
            ensure!(
                paddr >= start && e <= end,
                "{}: PT_LOAD LMA {paddr:#010x}..{e:#010x} escapes {start:#010x}..{end:#010x}",
                path.display()
            );
        }
        if memsz > 0 {
            let e = vaddr.checked_add(memsz).context("ELF VMA overflow")?;
            let flash = vaddr >= start && e <= end;
            let sram = vaddr >= 0x2000_0000 && e <= 0x2000_0800;
            ensure!(
                flash || sram,
                "{}: PT_LOAD VMA {vaddr:#010x}..{e:#010x} escapes flash and SRAM",
                path.display()
            );
        }
    }
    ensure!(
        loads > 0,
        "{}: no non-empty PT_LOAD segments",
        path.display()
    );
    Ok(())
}

fn section_size(elf: &Path, section: &str) -> Result<usize> {
    let output = command_output(Command::new("arm-none-eabi-size").arg("-A").arg(elf))?;
    for line in output.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some(section) {
            return fields
                .next()
                .context("missing section size")?
                .parse()
                .context("invalid section size");
        }
    }
    Ok(0)
}

fn audit_symbols(output: &str, elf: &Path) -> Result<()> {
    let mut reset = false;
    let mut defined = 0usize;
    for line in output.lines() {
        // Demangled Rust names can contain spaces, including before a forbidden tail.
        let Some((_, rest)) = line.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((_, symbol)) = rest.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let symbol = symbol.trim();
        if symbol.is_empty() {
            continue;
        }
        defined += 1;
        let normalized = normalize_symbol(symbol);
        let tail = normalized.rsplit("::").next().unwrap_or(normalized);
        reset |= tail == "Reset";
        let forbidden = [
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
        ensure!(
            !normalized.contains("::panicking::")
                && !tail.starts_with("panic_const_")
                && !tail.starts_with("panic_nounwind")
                && !tail.starts_with("__aeabi_f")
                && !tail.starts_with("__aeabi_d")
                && !forbidden.contains(&tail),
            "{}: forbidden Cortex-M0 symbol {symbol}",
            elf.display()
        );
    }
    ensure!(
        defined > 0,
        "{}: arm-none-eabi-nm returned zero defined symbols",
        elf.display()
    );
    ensure!(
        reset,
        "{}: missing required Reset entry symbol",
        elf.display()
    );
    Ok(())
}

fn normalize_symbol(symbol: &str) -> &str {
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

fn print_budget_table(rows: &[(String, u64, usize, usize)]) {
    println!(
        "Firmware memory budgets\n{:<38} {:>10} {:>12} {:>14}",
        "Image", "Flash", ".ramcode", "Free SRAM"
    );
    println!("{}", "-".repeat(78));
    for (name, flash, ram, free) in rows {
        println!("{name:<38} {flash:>8} B {ram:>10} B {free:>12} B");
    }
}
fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
    }
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}
fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("spawn {}", cmd.get_program().to_string_lossy()))?;
    ensure!(
        status.success(),
        "command {} failed: {status}",
        cmd.get_program().to_string_lossy()
    );
    Ok(())
}
fn command_output(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("spawn {}", cmd.get_program().to_string_lossy()))?;
    ensure!(
        out.status.success(),
        "command {} failed: {}",
        cmd.get_program().to_string_lossy(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).context("command output is not UTF-8")
}
fn cargo_program() -> std::ffi::OsString {
    env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}
fn workspace_root() -> Result<PathBuf> {
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .context("resolve workspace root")?
        .to_path_buf())
}
fn target_dir(root: &Path, value: Option<&std::ffi::OsStr>) -> PathBuf {
    match value {
        Some(path) if Path::new(path).is_absolute() => PathBuf::from(path),
        Some(path) => root.join(path),
        None => root.join("target"),
    }
}

#[cfg(test)]
mod tests;
