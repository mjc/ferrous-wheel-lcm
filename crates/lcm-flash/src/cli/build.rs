//! Firmware build orchestration exposed by `cargo vesc lcm build`.

use crate::firmware::update;
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use hk32f030m::{SRAM_BASE, SRAM_END};
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE_U32, BL_BASE, BL_SIZE, BOOTLOADER_SIZE, ImageVersion, SHIM_BASE,
    SHIM_SIZE, SLOT_B_BASE, V0_0_2_IMAGE_ID, V0_0_2_IMAGE_TAG,
};
use std::{
    borrow::Cow,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

const SRAM_SIZE: usize = 0x800;
const _: () = assert!(SRAM_END == SRAM_BASE + 0x800);

mod elf;

const TARGET: &str = "thumbv6m-none-eabi";
const FIRMWARE_LLVM_ARGS: &str = include_str!("../../../lcm-fw/firmware-llvm-args.txt");

fn firmware_llvm_args() -> impl Iterator<Item = &'static str> {
    FIRMWARE_LLVM_ARGS
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

// Image IDs are non-zero integers on the wire. Only named releases have a
// separate display label, so existing custom image numbers stay unambiguous.
pub(super) fn image_tag(version: ImageVersion) -> Cow<'static, str> {
    match version.get() {
        V0_0_2_IMAGE_ID => Cow::Borrowed(V0_0_2_IMAGE_TAG),
        id => Cow::Owned(format!("v{id}")),
    }
}

/// Build all board images, or package a custom app binary as an update image.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct BuildArgs {
    /// Numeric firmware ID embedded in the image (2 for v0.0.2).
    #[arg(long, default_value_t = V0_0_2_IMAGE_ID)]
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
    let mode = match (args.app, args.output) {
        (Some(app), Some(output)) => BuildMode::Package { app, output },
        (None, None) => BuildMode::Matrix,
        (Some(_), None) => bail!("--output is required with --app"),
        (None, Some(_)) => bail!("--app is required with --output"),
    };
    if let BuildMode::Package { app, output } = mode {
        let raw = fs::read(&app).with_context(|| format!("read {}", app.display()))?;
        let image = update::package_app(version, &raw)?;
        crate::programmer::save_new_file(&output, &image)?;
        println!(
            "Built {} bytes for {} at {}",
            image.len(),
            image_tag(version),
            output.display()
        );
        return Ok(());
    }

    let root = workspace_root()?;
    let target_dir = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let release = target_dir.join(TARGET).join("release");
    let mut rows = Vec::new();
    let mut packages = Vec::new();
    let shim = compile_and_audit(
        BuildSpec {
            root: &root,
            target_dir: &target_dir,
            release: &release,
            bin: "lcm-shim",
            region: SHIM_BASE..BL_BASE,
            extra_args: &[],
            env_kv: None,
        },
        OutputMode::Bytes,
    )?;
    rows.push(shim.row);
    let mut loader = compile_and_audit(
        BuildSpec {
            root: &root,
            target_dir: &target_dir,
            release: &release,
            bin: "lcm-bootloader",
            region: BL_BASE..APP_BASE,
            extra_args: &[],
            env_kv: None,
        },
        OutputMode::Bytes,
    )?;
    rows.push(loader.row);
    update::seal_bootloader(&mut loader.bytes)?;
    replace_file(&loader.path, &loader.bytes)?;
    let mut updater = compile_and_audit(
        BuildSpec {
            root: &root,
            target_dir: &target_dir,
            release: &release,
            bin: "lcm-bl-updater",
            region: SLOT_B_BASE..SLOT_B_BASE + APP_BODY_SIZE_U32,
            extra_args: &["--features", "bl-updater"],
            env_kv: Some(("LCM_BL_IMAGE_PATH", &loader.path)),
        },
        OutputMode::Bytes,
    )?;
    rows.push(updater.row);
    update::seal_bl_updater(&mut updater.bytes)?;
    replace_file(&updater.path, &updater.bytes)?;
    let app = compile_and_audit(
        BuildSpec {
            root: &root,
            target_dir: &target_dir,
            release: &release,
            bin: "lcm-app",
            region: APP_BASE..APP_BASE + APP_BODY_SIZE_U32,
            extra_args: &[],
            env_kv: None,
        },
        OutputMode::Bytes,
    )?;
    rows.push(app.row);
    // create_bundle audits shim, bootloader, and app and verifies the packaged slot.
    let factory = update::create_bundle(&shim.bytes, &loader.bytes, version, &app.bytes)?;
    let bl_updater_slot = update::package_app(version, &updater.bytes)?;
    let mut save = |name: String, bytes: &[u8]| -> Result<()> {
        let path = release.join(name);
        replace_file(&path, bytes)?;
        packages.push((path, bytes.len(), crate::programmer::digest(bytes)));
        Ok(())
    };
    let tag = image_tag(version);
    save(format!("lcm-app-{tag}.lcm"), &factory[BOOTLOADER_SIZE..])?;
    save(format!("lcm-bl-updater-{tag}.lcm"), &bl_updater_slot)?;
    save(format!("lcm-factory-{tag}.bin"), &factory)?;
    print_budget_table(&rows);
    println!("\nBuilt firmware packages:");
    for (path, len, digest) in packages {
        println!("  {} ({len} B) sha256={digest}", path.display());
    }
    Ok(())
}

enum BuildMode {
    Matrix,
    Package { app: PathBuf, output: PathBuf },
}

pub(crate) fn run_size() -> Result<()> {
    let root = workspace_root()?;
    let target_dir = target_dir(&root, env::var_os("CARGO_TARGET_DIR").as_deref());
    let release = target_dir.join(TARGET).join("release");
    let mut rows = Vec::new();
    for (bin, region, budget) in [
        ("lcm-shim", SHIM_BASE..BL_BASE, SHIM_SIZE),
        ("lcm-bootloader", BL_BASE..APP_BASE, BL_SIZE),
        (
            "lcm-app",
            APP_BASE..APP_BASE + APP_BODY_SIZE_U32,
            usize::try_from(APP_BODY_SIZE_U32)?,
        ),
    ] {
        let compiled = compile_and_audit(
            BuildSpec {
                root: &root,
                target_dir: &target_dir,
                release: &release,
                bin,
                region,
                extra_args: &[],
                env_kv: None,
            },
            OutputMode::SizeBudget(budget),
        )?;
        rows.push(compiled.row);
        run(Command::new("arm-none-eabi-size")
            .current_dir(&root)
            .arg(release.join(bin)))?;
    }
    print_budget_table(&rows);
    Ok(())
}

struct BudgetRow {
    label: String,
    flash: usize,
    ramcode: usize,
    free_sram: usize,
}

struct CompiledBinary {
    bytes: Vec<u8>,
    path: PathBuf,
    row: BudgetRow,
}

struct BuildSpec<'a> {
    root: &'a Path,
    target_dir: &'a Path,
    release: &'a Path,
    bin: &'a str,
    region: std::ops::Range<u32>,
    extra_args: &'a [&'a str],
    env_kv: Option<(&'a str, &'a Path)>,
}

#[derive(Clone, Copy)]
enum OutputMode {
    Bytes,
    SizeBudget(usize),
}

fn compile_and_audit(spec: BuildSpec<'_>, output_mode: OutputMode) -> Result<CompiledBinary> {
    let BuildSpec {
        root,
        target_dir,
        release,
        bin,
        region,
        extra_args,
        env_kv,
    } = spec;
    build_binary(root, target_dir, bin, extra_args, env_kv)?;
    let elf = release.join(bin);
    let ramcode = elf::audit(&elf, region)?;
    let path = release.join(match output_mode {
        OutputMode::Bytes => format!("{bin}.bin"),
        OutputMode::SizeBudget(_) => format!(".{bin}.size.bin"),
    });
    run(Command::new("arm-none-eabi-objcopy")
        .args(["-O", "binary"])
        .arg(&elf)
        .arg(&path))?;
    let (bytes, flash, label) = if let OutputMode::SizeBudget(max) = output_mode {
        let len = fs::metadata(&path)
            .with_context(|| format!("stat {}", path.display()))?
            .len();
        let _ = fs::remove_file(&path);
        let flash = usize::try_from(len)?;
        ensure!(
            flash <= max,
            "{bin} ({flash} B) exceeds flash budget ({max} B)"
        );
        (Vec::new(), flash, format!("{bin} (/ {max} B)"))
    } else {
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        let flash = bytes.len();
        (bytes, flash, bin.to_owned())
    };
    let sram = SRAM_SIZE;
    Ok(CompiledBinary {
        bytes,
        path,
        row: BudgetRow {
            label,
            flash,
            ramcode,
            free_sram: sram - ramcode,
        },
    })
}

fn build_binary(
    root: &Path,
    target_dir: &Path,
    bin: &str,
    extra_args: &[&str],
    env_kv: Option<(&str, &Path)>,
) -> Result<()> {
    let mut cmd = Command::new(cargo_program());
    cmd.current_dir(root)
        .args([
            "rustc",
            "--locked",
            "-p",
            "lcm-fw",
            "--target",
            TARGET,
            "--release",
            "--bin",
            bin,
        ])
        .args(extra_args)
        .arg("--target-dir")
        .arg(target_dir)
        .arg("--")
        .args(firmware_llvm_args());
    if let Some((k, v)) = env_kv {
        cmd.env(k, v);
    }
    run(&mut cmd)
}

fn print_budget_table(rows: &[BudgetRow]) {
    println!(
        "Firmware memory budgets\n{:<38} {:>10} {:>12} {:>14}",
        "Image", "Flash", ".ramcode", "Free SRAM"
    );
    println!("{}", "-".repeat(78));
    for row in rows {
        println!(
            "{:<38} {:>8} B {:>10} B {:>12} B",
            row.label, row.flash, row.ramcode, row.free_sram
        );
    }
}
fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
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
