//! Host build commands for the light controller.
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() -> Result<(), String> {
    let root = repo_root()?;
    match env::args().nth(1).as_deref() {
        Some("lcm-size") => run_lcm_size(&root),
        Some("lcm") => run_lcm(&root),
        _ => Err("usage: cargo xtask lcm-size | lcm".into()),
    }
}

fn repo_root() -> Result<PathBuf, String> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "failed to resolve repository root from CARGO_MANIFEST_DIR".to_owned())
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

fn run_lcm(root: &Path) -> Result<(), String> {
    const TARGET: &str = "thumbv6m-none-eabi";
    let target_dir = lcm_target_dir(root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let dir = target_dir.join(TARGET).join("release");
    for name in ["lcm-loader", "lcm-a", "lcm-b"] {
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
                    "pintv",
                    "--bin",
                    name,
                    "--target-dir",
                ])
                .arg(&target_dir)
                .args(["--", "-Cllvm-args=-inline-threshold=40"]),
        )?;
        let elf = dir.join(name);
        let bin = elf.with_extension("bin");
        command_status(
            Command::new("arm-none-eabi-objcopy")
                .current_dir(root)
                .args(["-O", "binary"])
                .arg(&elf)
                .arg(&bin),
        )?;
        let bytes = fs::metadata(&bin).map_err(|e| e.to_string())?.len();
        eprintln!("{} ({bytes} bytes)", bin.display());
    }
    command_status(
        Command::new(cargo_program())
            .current_dir(root)
            .args(["build", "--locked", "-p", "lcm-flash", "--target-dir"])
            .arg(target_dir),
    )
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
