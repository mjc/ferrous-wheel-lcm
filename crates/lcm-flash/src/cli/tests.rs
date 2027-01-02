use super::probe::select_single_probe;
use super::*;
use crate::chip::FLASH_BASE;
use crate::firmware::update::{test_app_image, test_bl_image, test_shim_image};
use lcm_protocol::update::ImageVersion;

fn reference_crc16_xmodem(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[test]
fn default_build_uses_the_v0_0_2_manifest_id() {
    let cli = Cli::try_parse_from(["lcm-flash", "build"]).unwrap();
    let Command::Build(args) = cli.command else {
        panic!("expected build")
    };
    assert_eq!(args.version.get(), 2);
    for (id, label) in [(1, "v1"), (2, "v0.0.2"), (19, "v19")] {
        assert_eq!(
            build::image_tag(ImageVersion::try_new(id).unwrap()).as_ref(),
            label
        );
    }
}

#[test]
fn zero_image_version_is_rejected_by_every_command() {
    for args in [
        &["build", "--version", "0"][..],
        &["update", "bundle", "shim", "loader", "0", "app", "out"],
        &["update", "uart", "0", "app", "port"],
        &["update", "ble", "--usb", "0", "app"],
    ] {
        let err = Cli::try_parse_from(["lcm-flash"].iter().chain(args)).unwrap_err();
        assert!(
            err.to_string().contains("image version must be non-zero"),
            "{args:?}: {err}"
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
fn probe_inspect_json_writes_only_json_to_stdout_when_auto_selecting() -> Result<()> {
    struct StubDevice;

    impl crate::programmer::FlashDevice for StubDevice {
        fn read_flash(&mut self) -> Result<Vec<u8>> {
            Err(anyhow::anyhow!("inspect must not read full flash"))
        }

        fn protection(&mut self) -> Result<u32> {
            Ok(0xffff_ffff)
        }

        fn option_bytes(&mut self) -> Result<crate::chip::OptionBytes> {
            Ok(crate::chip::OptionBytes {
                obr: 0x03ff_ff00,
                words: [
                    0x00ff_55aa,
                    0x00ff_00ff,
                    0x00ff_00ff,
                    0x00ff_00ff,
                    0x00ff_00ff,
                    0x00ff_00ff,
                ],
            })
        }

        fn halt(&mut self) -> Result<()> {
            Err(anyhow::anyhow!("inspect must not halt"))
        }

        fn program(&mut self, _image: &[u8]) -> Result<()> {
            Err(anyhow::anyhow!("inspect must not program"))
        }

        fn reset_after_verify(&mut self) -> Result<()> {
            Err(anyhow::anyhow!("inspect must not reset"))
        }
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let selector = "0483:3748:ABC".to_owned();
    probe::inspect_with(
        None,
        true,
        || vec![selector.clone()],
        |chosen| {
            assert_eq!(chosen, selector);
            Ok(StubDevice)
        },
        &mut stdout,
        &mut stderr,
    )?;

    let report: serde_json::Value = serde_json::from_slice(&stdout)?;
    assert_eq!(report["probe"], selector);
    assert_eq!(report["flash_wrpr"], 0xffff_ffffu64);
    assert_eq!(report["flash_obr"], 0x03ff_ff00u64);
    let err_text = String::from_utf8(stderr)?;
    assert!(
        err_text.contains("Auto-selected ST-Link 0483:3748:ABC"),
        "stderr={err_text:?}"
    );
    Ok(())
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
    assert!(
        packaged[app.len()..lcm_protocol::update::APP_BODY_SIZE]
            .iter()
            .all(|&byte| byte == 0xff)
    );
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
    let mut crc_input = Vec::with_capacity(
        lcm_protocol::update::MANIFEST_FIELDS_LEN + lcm_protocol::update::APP_BODY_SIZE,
    );
    crc_input.extend_from_slice(&manifest[..lcm_protocol::update::MANIFEST_FIELDS_LEN]);
    crc_input.extend_from_slice(&packaged[..lcm_protocol::update::APP_BODY_SIZE]);
    let expected_crc = reference_crc16_xmodem(&crc_input);
    let crc_offset = lcm_protocol::update::MANIFEST_CRC_OFFSET;
    assert_eq!(
        u16::from_be_bytes(manifest[crc_offset..crc_offset + 2].try_into().unwrap()),
        expected_crc
    );
    assert!(
        manifest[lcm_protocol::update::MANIFEST_FIELDS_LEN..crc_offset]
            .iter()
            .all(|&byte| byte == 0xff)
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
