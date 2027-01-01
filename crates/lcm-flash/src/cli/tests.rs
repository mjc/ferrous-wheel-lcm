use super::probe::select_single_probe;
use super::*;
use crate::chip::FLASH_BASE;
use crate::firmware::update::{test_app_image, test_bl_image, test_shim_image};
use lcm_protocol::update::ImageVersion;

#[test]
fn default_build_uses_the_v0_0_2_manifest_id() {
    let cli = Cli::try_parse_from(["lcm-flash", "build"]).unwrap();
    let Command::Build(args) = cli.command else {
        panic!("expected build")
    };
    assert_eq!(args.version, 2);
    for (id, label) in [(1, "v1"), (2, "v0.0.2"), (19, "v19")] {
        assert_eq!(
            build::image_tag(ImageVersion::try_new(id).unwrap()).as_ref(),
            label
        );
    }
}

#[test]
fn writes_require_explicit_consent_probe_and_backup() {
    for (command, extras) in [
        (&["flash"][..], &[][..]),
        (&["probe", "restore"][..], &["--sha256", "digest"][..]),
    ] {
        let mut args = vec!["lcm-flash"];
        args.extend_from_slice(command);
        args.push("image.bin");
        args.extend_from_slice(extras);
        assert!(Cli::try_parse_from(&args).is_err(), "{command:?} no flags");
        args.extend(["--probe", "0483:3748:123"]);
        assert!(
            Cli::try_parse_from(&args).is_err(),
            "{command:?} probe only"
        );
        args.extend(["--current", "before.bin"]);
        assert!(
            Cli::try_parse_from(&args).is_err(),
            "{command:?} missing --write"
        );
        args.push("--write");
        Cli::try_parse_from(args).unwrap();
    }
}

#[test]
fn read_commands_allow_optional_probe_and_flash_supports_dry_run() {
    Cli::try_parse_from(["lcm-flash", "size"]).unwrap();
    Cli::try_parse_from(["lcm-flash", "build"]).unwrap();
    Cli::try_parse_from([
        "lcm-flash",
        "build",
        "--version",
        "3",
        "--app",
        "app.bin",
        "--output",
        "app-v3.lcm",
    ])
    .unwrap();
    assert!(Cli::try_parse_from(["lcm-flash", "build", "--app", "app.bin"]).is_err());
    Cli::try_parse_from(["lcm-flash", "probe", "list"]).unwrap();
    Cli::try_parse_from(["lcm-flash", "probe", "inspect"]).unwrap();
    Cli::try_parse_from(["lcm-flash", "probe", "inspect", "--json"]).unwrap();
    Cli::try_parse_from(["lcm-flash", "probe", "backup", "out.bin"]).unwrap();
    Cli::try_parse_from(["lcm-flash", "probe", "verify", "in.bin"]).unwrap();
    Cli::try_parse_from(["lcm-flash", "flash", "--dry-run", "fw.bin"]).unwrap();
    assert!(
        Cli::try_parse_from([
            "lcm-flash",
            "flash",
            "--dry-run",
            "--probe",
            "0483:3748:123",
            "fw.bin",
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["lcm-flash", "flash", "--dry-run", "--write", "fw.bin"]).is_err());
}

#[test]
fn single_probe_selection_handles_zero_one_and_many() {
    assert!(select_single_probe(&[]).is_err());
    let one = ["0483:3748:ABC".to_owned()];
    assert_eq!(select_single_probe(&one).unwrap(), "0483:3748:ABC");
    let two = ["0483:3748:ABC".to_owned(), "0483:374b:DEF".to_owned()];
    let err = select_single_probe(&two).unwrap_err().to_string();
    assert!(err.contains("0483:3748:ABC") && err.contains("0483:374b:DEF"));
}

#[test]
fn update_commands_parse() {
    for args in [
        vec![
            "lcm-flash",
            "build",
            "--version",
            "7",
            "--app",
            "app.bin",
            "--output",
            "out.lcm",
        ],
        vec![
            "lcm-flash",
            "update",
            "bundle",
            "shim.bin",
            "loader.bin",
            "7",
            "app.bin",
            "out.bin",
        ],
        vec![
            "lcm-flash",
            "update",
            "uart",
            "7",
            "app.bin",
            "unix:/tmp/lcm",
        ],
        vec!["lcm-flash", "update", "ble", "--usb", "7", "app.bin"],
        vec!["lcm-flash", "update", "reset", "--usb"],
        vec![
            "lcm-flash",
            "update",
            "ble",
            "--no-reboot",
            "--device",
            "VES C",
            "7",
            "app.bin",
        ],
    ] {
        Cli::try_parse_from(args).unwrap();
    }
    Cli::try_parse_from(["lcm-flash", "audit", "--app", "app.bin"]).unwrap();
}

#[test]
fn build_custom_app_and_update_bundle_are_offline_validated_and_never_overwrite() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = test_app_image(256);
    let shim = test_shim_image(256);
    let loader = test_bl_image(512);
    let app_path = dir.path().join("app.bin");
    let shim_path = dir.path().join("shim.bin");
    let loader_path = dir.path().join("bl.bin");
    fs::write(&app_path, &app)?;
    fs::write(&shim_path, &shim)?;
    fs::write(&loader_path, &loader)?;
    let export_path = dir.path().join("app.lcm");
    let build_args = || {
        Cli::try_parse_from([
            PathBuf::from("lcm-flash"),
            "build".into(),
            "--version".into(),
            "7".into(),
            "--app".into(),
            app_path.clone(),
            "--output".into(),
            export_path.clone(),
        ])
    };
    dispatch(build_args()?.command)?;
    let packaged = fs::read(&export_path)?;
    assert_eq!(packaged.len(), lcm_protocol::update::APP_SLOT_SIZE);
    assert_eq!(&packaged[..app.len()], app.as_slice());
    assert!(packaged[app.len()..lcm_protocol::update::APP_BODY_SIZE]
        .iter()
        .all(|&byte| byte == 0xff));
    let manifest = &packaged[lcm_protocol::update::APP_BODY_SIZE..];
    assert_eq!(&manifest[..8], b"PVAPP004");
    assert_eq!(
        u32::from_le_bytes(manifest[8..12].try_into().unwrap()),
        lcm_protocol::update::APP_BASE
    );
    assert_eq!(u32::from_le_bytes(manifest[12..16].try_into().unwrap()), 7);
    assert_eq!(
        u32::from_le_bytes(manifest[16..20].try_into().unwrap()),
        u32::try_from(app.len()).unwrap()
    );
    assert_eq!(
        u32::from_le_bytes(manifest[20..24].try_into().unwrap()),
        lcm_protocol::update::APP_BASE + lcm_protocol::update::APP_CODE_OFFSET as u32 + 1
    );
    assert!(dispatch(build_args()?.command).is_err());

    let bundle_path = dir.path().join("first-install.bin");
    let bundle_args = || {
        Cli::try_parse_from([
            PathBuf::from("lcm-flash"),
            "update".into(),
            "bundle".into(),
            shim_path.clone(),
            loader_path.clone(),
            "7".into(),
            app_path.clone(),
            bundle_path.clone(),
        ])
    };
    dispatch(bundle_args()?.command)?;
    let bundle = fs::read(&bundle_path)?;
    assert_eq!(bundle.len(), FLASH_SIZE);
    assert_eq!(
        crate::firmware::update::validate_bundle(&bundle)?,
        ImageVersion::try_new(7).unwrap()
    );
    assert!(dispatch(bundle_args()?.command).is_err());

    // Preserve a legacy 13,824-byte packaged .lcm fixture; --app audits raw App bodies only
    // (currently up to APP_BODY_SIZE, 14,208 bytes).
    let audit_packaged = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "audit".into(),
        "--app".into(),
        export_path.clone(),
    ])?;
    assert!(dispatch(audit_packaged.command).is_err());

    for index in [
        hk32f030m::SHIM_VECTORS_LEN,
        usize::try_from(lcm_protocol::update::BL_BASE - FLASH_BASE)?,
        lcm_protocol::update::BOOTLOADER_SIZE,
        FLASH_SIZE - 1,
    ] {
        let mut damaged = bundle.clone();
        damaged[index] ^= 1;
        assert!(crate::firmware::update::validate_bundle(&damaged).is_err());
    }
    Ok(())
}

#[cfg(not(target_arch = "arm"))]
mod properties;
