//! Rev 3 Stage 0, Stage 1 + App, and legacy migrator build/audit/export task.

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

pub(crate) fn run(root: &Path) -> Result<(), String> {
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

    print!("{}", format_budget_table(&rows));
    println!("\nExported Stage 0 Artifacts:");
    for (path, len, digest) in artifacts {
        println!("  {} ({len} B) sha256={digest}", path.display());
    }
    Ok(())
}

pub(crate) fn format_budget_table(rows: &[(String, u64, usize, usize)]) -> String {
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
