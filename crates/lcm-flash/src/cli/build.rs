//! Firmware build orchestration exposed by `cargo vesc lcm build`.

use crate::firmware::update;
use anyhow::{Context, Result, ensure};
use clap::Args;
use hk32f030m::{FLASH_BASE, SRAM_BASE, SRAM_END};
use lcm_protocol::update::{APP_BASE, APP_BODY_SIZE_U32, BOOTLOADER_SIZE, ImageVersion};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

mod elf;

enum Image {
    Bootloader,
    App(&'static str),
}

const TARGET: &str = "thumbv6m-none-eabi";

/// Build all board images, or package a custom app binary as an update image.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct BuildArgs {
    /// Firmware version embedded in generated `.lcm` files.
    #[arg(long, default_value_t = 1)]
    pub version: u32,
    /// Package this already-built raw app instead of building the standard matrix.
    #[arg(long, requires = "output")]
    pub app: Option<PathBuf>,
    /// Custom `.lcm` output path for `--app`.
    #[arg(long, requires = "app")]
    pub output: Option<PathBuf>,
}

pub(crate) fn run_build(args: BuildArgs) -> Result<()> {
    let version = ImageVersion::try_new(args.version).context("image version must be non-zero")?;
    if let Some(app) = args.app {
        let raw = fs::read(&app).with_context(|| format!("read {}", app.display()))?;
        let image = update::package_app(version, &raw)?;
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
    let mut packages = Vec::new();
    for bench in [false, true] {
        let suffix = if bench { "-bench" } else { "" };
        let mut compile = |image: Image| -> Result<Vec<u8>> {
            let (bin, board, name, region) = match image {
                Image::Bootloader => (
                    "lcm-bootloader",
                    "pintv",
                    format!("lcm-bootloader{suffix}"),
                    FLASH_BASE..APP_BASE,
                ),
                Image::App(board) => (
                    "lcm-app",
                    board,
                    format!("lcm-app-{board}{suffix}"),
                    APP_BASE..APP_BASE + APP_BODY_SIZE_U32,
                ),
            };
            let features = if bench {
                format!("{board},bench-ota")
            } else {
                board.to_owned()
            };
            build_binary(&root, &target_dir, bin, &features)?;
            let elf = release.join(bin);
            let ramcode = elf::audit(&elf, region)?;
            let path = release.join(format!("{name}.bin"));
            run(Command::new("arm-none-eabi-objcopy")
                .args(["-O", "binary"])
                .arg(&elf)
                .arg(&path))?;
            let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            let sram = usize::try_from(SRAM_END - SRAM_BASE)?;
            rows.push((
                format!("{bin} {features}"),
                bytes.len(),
                ramcode,
                sram - ramcode,
            ));
            Ok(bytes)
        };

        let loader = compile(Image::Bootloader)?;
        for board in ["pintv", "adv2"] {
            let app = compile(Image::App(board))?;
            // create_bundle audits both binaries and verifies the packaged slot.
            let factory = update::create_bundle(&loader, version, &app)?;
            let mut save = |name: String, bytes: &[u8]| -> Result<()> {
                let path = release.join(name);
                replace_file(&path, bytes)?;
                packages.push((path, bytes.len(), crate::programmer::digest(bytes)));
                Ok(())
            };
            let tag = format!("{board}{suffix}-v{}", version.get());
            save(format!("lcm-app-{tag}.lcm"), &factory[BOOTLOADER_SIZE..])?;
            save(format!("lcm-factory-{tag}.bin"), &factory)?;
            if board == "adv2" && bench && version.get() != 2 {
                const V2: ImageVersion = ImageVersion::try_new(2).unwrap();
                save(
                    "lcm-app-adv2-bench-v2.lcm".into(),
                    &update::package_app(V2, &app)?,
                )?;
            }
        }
    }
    print_budget_table(&rows);
    println!("\nBuilt firmware packages:");
    for (path, len, digest) in packages {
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

fn print_budget_table(rows: &[(String, usize, usize, usize)]) {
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
    let parent = path.parent().context("firmware output directory")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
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
