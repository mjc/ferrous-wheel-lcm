//! Build, audit and export the bootloader, application and factory images.
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{
    audit_lcm_nm_output, cargo_program, command_status, command_stdout, lcm_target_dir, sha256_hex,
    verify_elf_pt_load_bounds,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuditPolicy {
    Standalone,
    App,
}

impl AuditPolicy {
    const fn cli_args(self) -> &'static [&'static str] {
        match self {
            Self::Standalone => &[],
            Self::App => &["--app"],
        }
    }
}

fn export_image(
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
        .args(["--", "update", subcommand]);
    for arg in args {
        command.arg(arg);
    }
    command.arg(out_path);
    command_status(&mut command)?;
    let bytes = fs::read(out_path).map_err(|e| format!("{}: {e}", out_path.display()))?;
    let digest = sha256_hex(&bytes);
    Ok((out_path.to_path_buf(), bytes.len(), digest))
}

pub(crate) fn run(root: &Path) -> Result<(), String> {
    const TARGET: &str = "thumbv6m-none-eabi";
    const BOOTLOADER_BASE: u32 = 0x0800_0000;
    const BOOTLOADER_END: u32 = 0x0800_0a00;
    const APP_BASE: u32 = 0x0800_0a00;
    const APP_END: u32 = 0x0800_3f80;
    let target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let release = target_dir.join(TARGET).join("release");
    let mut rows = Vec::new();
    let mut artifacts = Vec::new();
    for bench in [false, true] {
        let suffix = if bench { "-bench" } else { "" };
        let loader = release.join(format!("lcm-bootloader{suffix}.bin"));
        for (bin, board) in [
            ("lcm-stage0", "pintv"),
            ("lcm-stage1-app", "pintv"),
            ("lcm-stage1-app", "adv2"),
        ] {
            let features = if bench {
                format!("{board},bench-ota")
            } else {
                board.to_owned()
            };
            let (image, base, end, policy) = if bin == "lcm-stage0" {
                (
                    loader.clone(),
                    BOOTLOADER_BASE,
                    BOOTLOADER_END,
                    AuditPolicy::Standalone,
                )
            } else {
                (
                    release.join(format!("lcm-app-{board}{suffix}.bin")),
                    APP_BASE,
                    APP_END,
                    AuditPolicy::App,
                )
            };
            build_binary(root, &target_dir, bin, &features)?;
            let elf = release.join(bin);
            objcopy_binary(&elf, &image)?;
            verify_artifact(root, &target_dir, &elf, &image, base, end, policy)?;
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
            if policy == AuditPolicy::App {
                artifacts.push(export_image(
                    root,
                    &target_dir,
                    "export",
                    &[OsStr::new("1"), image.as_os_str()],
                    &release.join(format!("lcm-app-{board}{suffix}-v1.lcm")),
                )?);
                artifacts.push(export_image(
                    root,
                    &target_dir,
                    "bundle",
                    &[loader.as_os_str(), OsStr::new("1"), image.as_os_str()],
                    &release.join(format!("lcm-factory-{board}{suffix}-v1.bin")),
                )?);
                if bench && board == "adv2" {
                    artifacts.push(export_image(
                        root,
                        &target_dir,
                        "export",
                        &[OsStr::new("2"), image.as_os_str()],
                        &release.join("lcm-app-adv2-bench-v2.lcm"),
                    )?);
                }
            }
        }
    }
    print!("{}", format_budget_table(&rows));
    println!("\nExported firmware:");
    for (path, len, digest) in artifacts {
        println!("  {} ({len} B) sha256={digest}", path.display());
    }
    Ok(())
}

pub(crate) fn format_budget_table(rows: &[(String, u64, usize, usize)]) -> String {
    let mut out = String::from("Firmware memory budgets\n");
    out.push_str(&format!(
        "{:<38} {:>10} {:>12} {:>14}\n",
        "Image", "Flash", ".ramcode", "Free SRAM"
    ));
    out.push_str(&format!("{}\n", "-".repeat(78)));
    for (name, flash, ram, stack) in rows {
        out.push_str(&format!(
            "{name:<38} {flash:>8} B {ram:>10} B {stack:>12} B\n"
        ));
    }
    out
}

fn build_binary(root: &Path, target_dir: &Path, bin: &str, features: &str) -> Result<(), String> {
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

fn verify_artifact(
    root: &Path,
    target_dir: &Path,
    elf: &Path,
    image: &Path,
    base: u32,
    end: u32,
    policy: AuditPolicy,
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
