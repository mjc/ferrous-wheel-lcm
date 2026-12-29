use super::bundle::{BundleInput, prepare};
use super::probe::select_single_probe;
use super::*;
use crate::chip::FLASH_BASE;
use crate::firmware::dual_slot;
use crate::programmer;
use lcm_protocol::recovery::{ImageVersion, KEY_OFFSET, slot_base};

#[test]
fn writes_require_explicit_consent_probe_and_backup() {
    for (command, extras) in [
        (&["bundle", "install"][..], &["loader.bin"][..]),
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
fn ota_subcommands_parse_shared_device_args_and_uart() {
    let parsed = Cli::try_parse_from([
        "lcm-flash",
        "ota",
        "ble",
        "--device",
        "VESC BLE UART",
        "--slot",
        "1",
        "--no-reboot",
        "2",
        "a.bin",
        "b.bin",
    ])
    .unwrap();
    assert!(matches!(
        parsed.command,
        Command::Ota(ota::OtaArgs {
            command: ota::OtaCommand::Ble(ota::BleOtaArgs {
                slot: 1,
                no_reboot: true,
                version: 2,
                ..
            })
        })
    ));

    Cli::try_parse_from([
        "lcm-flash",
        "ota",
        "ble",
        "--usb",
        "--slot",
        "0",
        "3",
        "a.bin",
        "b.bin",
    ])
    .unwrap();

    Cli::try_parse_from([
        "lcm-flash",
        "ota",
        "uart",
        "2",
        "a.bin",
        "b.bin",
        "/dev/ttyUSB0",
    ])
    .unwrap();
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
fn plan_checks_loader_code_and_padding() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let input = BundleInput {
        bundle: directory.path().join("private"),
        loader: directory.path().join("loader"),
    };
    let loader = dual_slot::test_image(FLASH_BASE, *dual_slot::LOADER_MARKER, 256);
    let bytes = dual_slot::create_bundle(
        &loader,
        ImageVersion::try_new(1).unwrap(),
        &dual_slot::test_image(slot_base(0), *dual_slot::APP_MARKER, 256),
        &dual_slot::test_image(slot_base(1), *dual_slot::APP_MARKER, 256),
    )?;
    fs::write(&input.loader, &loader)?;
    programmer::save(&input.bundle, &bytes)?;
    assert!(prepare(&input).is_ok());
    for i in [210, KEY_OFFSET - 1] {
        let mut corrupted = bytes.clone();
        corrupted[i] ^= 1;
        fs::write(&input.bundle, corrupted)?;
        assert!(prepare(&input).is_err());
    }
    Ok(())
}

#[test]
fn ota_export_contains_only_the_two_audited_slots_and_never_overwrites() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = |name| dir.path().join(name);
    let a = dual_slot::test_image(slot_base(0), *dual_slot::APP_MARKER, 256);
    let b = dual_slot::test_image(slot_base(1), *dual_slot::APP_MARKER, 256);
    fs::write(path("a"), &a)?;
    fs::write(path("b"), &b)?;
    let export = || -> Result<()> {
        let cli = Cli::try_parse_from([
            PathBuf::from("lcm-flash"),
            "ota".into(),
            "export".into(),
            "7".into(),
            path("a"),
            path("b"),
            path("update.lcm"),
        ])?;
        dispatch(cli.command)
    };
    export()?;
    let expected = dual_slot::package(ImageVersion::try_new(7).unwrap(), &a, &b)?;
    assert_eq!(fs::read(path("update.lcm"))?, expected.as_flattened());
    assert!(export().is_err());
    fs::remove_file(path("update.lcm"))?;
    fs::write(path("b"), &a)?;
    assert!(export().is_err());
    assert!(!path("update.lcm").exists());
    Ok(())
}

#[test]
fn stage0_commands_parse_and_audit_options_select_migrate_slot() {
    for args in [
        vec!["lcm-flash", "stage0", "export", "7", "app.bin", "out.lcm"],
        vec![
            "lcm-flash",
            "stage0",
            "migrate-export",
            "loader.bin",
            "2",
            "migrate-a.bin",
            "migrate-b.bin",
            "migrate.lcm",
        ],
        vec![
            "lcm-flash",
            "stage0",
            "bundle",
            "loader.bin",
            "7",
            "app.bin",
            "out.bin",
        ],
        vec![
            "lcm-flash",
            "stage0",
            "uart",
            "7",
            "app.bin",
            "unix:/tmp/lcm",
        ],
        vec!["lcm-flash", "stage0", "ble", "--usb", "7", "app.bin"],
        vec!["lcm-flash", "stage0", "reset", "--usb"],
        vec![
            "lcm-flash",
            "stage0",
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
    let parsed = Cli::try_parse_from([
        "lcm-flash",
        "audit",
        "--migrate",
        "--slot",
        "1",
        "image.bin",
    ])
    .unwrap();
    let Command::Audit(args) = parsed.command else {
        panic!("expected audit")
    };
    assert_eq!(args.migrate_slot, None);
    assert_eq!(args.slot, Some(1));
}

#[test]
fn stage0_export_and_bundle_are_offline_validated_and_never_overwrite() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stage1 = dual_slot::test_image(
        lcm_protocol::stage0::APP_BASE,
        *lcm_protocol::stage0::STAGE1_APP_MARKER,
        256,
    );
    let mut loader = dual_slot::test_image(FLASH_BASE, *lcm_protocol::stage0::STAGE0_MARKER, 512);
    loader[hk32f030m::VECTORS_LEN..hk32f030m::VECTORS_LEN + 8]
        .copy_from_slice(lcm_protocol::stage0::STAGE0_MARKER);
    let stage1_path = dir.path().join("stage1.bin");
    let loader_path = dir.path().join("stage0.bin");
    fs::write(&stage1_path, &stage1)?;
    fs::write(&loader_path, &loader)?;
    let export_path = dir.path().join("app.lcm");
    let export_args = || {
        Cli::try_parse_from([
            PathBuf::from("lcm-flash"),
            "stage0".into(),
            "export".into(),
            "7".into(),
            stage1_path.clone(),
            export_path.clone(),
        ])
    };
    dispatch(export_args()?.command)?;
    let expected =
        crate::firmware::stage0::package_app(ImageVersion::try_new(7).unwrap(), &stage1)?;
    assert_eq!(fs::read(&export_path)?, expected);
    assert!(dispatch(export_args()?.command).is_err());

    let bundle_path = dir.path().join("first-install.bin");
    let bundle_args = || {
        Cli::try_parse_from([
            PathBuf::from("lcm-flash"),
            "stage0".into(),
            "bundle".into(),
            loader_path.clone(),
            "7".into(),
            stage1_path.clone(),
            bundle_path.clone(),
        ])
    };
    dispatch(bundle_args()?.command)?;
    let bundle = fs::read(&bundle_path)?;
    assert_eq!(bundle.len(), FLASH_SIZE);
    assert_eq!(
        crate::firmware::stage0::validate_bundle(&bundle)?,
        ImageVersion::try_new(7).unwrap()
    );
    assert!(dispatch(bundle_args()?.command).is_err());

    // Audit --stage1 rejects packaged 13,824-byte .lcm (must audit raw Stage 1 body <= 13,696 B).
    let audit_packaged = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "audit".into(),
        "--stage1".into(),
        export_path.clone(),
    ])?;
    assert!(dispatch(audit_packaged.command).is_err());

    // Stage 0 migrator export validates the full 2,560-byte embedded Stage 0 image,
    // rejects stub/tampered migrators, rejects version 1, and rejects swapped slots.
    let mut padded_loader = vec![0xffu8; lcm_protocol::stage0::STAGE0_SIZE];
    padded_loader[..loader.len()].copy_from_slice(&loader);

    let mut stub_mig_a = dual_slot::test_image(slot_base(0), *dual_slot::APP_MARKER, 256);
    stub_mig_a.extend_from_slice(lcm_protocol::stage0::STAGE0_MARKER);
    let stub_mig_a_path = dir.path().join("stub-mig-a.bin");
    fs::write(&stub_mig_a_path, &stub_mig_a)?;
    let audit_stub = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "audit".into(),
        "--migrate".into(),
        "--migrate-slot".into(),
        "0".into(),
        stub_mig_a_path,
    ])?;
    assert!(dispatch(audit_stub.command).is_err());

    let mut mig_a = dual_slot::test_image(slot_base(0), *dual_slot::APP_MARKER, 256);
    mig_a.extend_from_slice(&padded_loader);
    let mut mig_b = dual_slot::test_image(slot_base(1), *dual_slot::APP_MARKER, 256);
    mig_b.extend_from_slice(&padded_loader);
    let mig_a_path = dir.path().join("mig-a.bin");
    let mig_b_path = dir.path().join("mig-b.bin");
    let mig_lcm_path = dir.path().join("migrate.lcm");
    fs::write(&mig_a_path, &mig_a)?;
    fs::write(&mig_b_path, &mig_b)?;
    let audit_wrong_slot = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "audit".into(),
        "--migrate".into(),
        "--migrate-slot".into(),
        "0".into(),
        mig_b_path.clone(),
    ])?;
    assert!(dispatch(audit_wrong_slot.command).is_err());
    let export_v1 = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "stage0".into(),
        "migrate-export".into(),
        loader_path.clone(),
        "1".into(),
        mig_a_path.clone(),
        mig_b_path.clone(),
        mig_lcm_path.clone(),
    ])?;
    assert!(dispatch(export_v1.command).is_err());
    let export_swapped = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "stage0".into(),
        "migrate-export".into(),
        loader_path.clone(),
        "11".into(),
        mig_b_path.clone(),
        mig_a_path.clone(),
        mig_lcm_path.clone(),
    ])?;
    assert!(dispatch(export_swapped.command).is_err());
    assert!(!mig_lcm_path.exists());
    // Tampering with a single byte of the embedded Stage 0 image must fail equality check.
    let mut tampered_b = mig_b.clone();
    tampered_b[256 + 500] ^= 0x01;
    let tampered_b_path = dir.path().join("mig-b-tampered.bin");
    fs::write(&tampered_b_path, &tampered_b)?;
    let export_tampered = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "stage0".into(),
        "migrate-export".into(),
        loader_path.clone(),
        "11".into(),
        mig_a_path.clone(),
        tampered_b_path,
        mig_lcm_path.clone(),
    ])?;
    assert!(dispatch(export_tampered.command).is_err());
    assert!(!mig_lcm_path.exists());
    let export_mig = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "stage0".into(),
        "migrate-export".into(),
        loader_path.clone(),
        "11".into(),
        mig_a_path.clone(),
        mig_b_path.clone(),
        mig_lcm_path.clone(),
    ])?;
    dispatch(export_mig.command)?;
    assert_eq!(fs::read(&mig_lcm_path)?.len(), 8192);
    let parsed_mig_ble = Cli::try_parse_from([
        PathBuf::from("lcm-flash"),
        "stage0".into(),
        "migrate-ble".into(),
        "--device".into(),
        "VESC BLE UART".into(),
        "--slot".into(),
        "1".into(),
        loader_path,
        "10".into(),
        mig_a_path,
        mig_b_path,
    ])?;
    assert!(matches!(
        parsed_mig_ble.command,
        Command::Stage0(stage0::Stage0Args {
            command: stage0::Stage0Command::MigrateBle(_)
        })
    ));
    Ok(())
}
