//! End-to-end CLI integration tests for the compiled `lcm-flash` binary.
#![forbid(unsafe_code)]
#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test harness"
)]

use lcm_flash::{chip, firmware::update::MARKER_LEN, programmer};
use lcm_protocol::update::{APP_BASE, APP_MARKER};
use std::{
    fmt::Write as _,
    fs,
    path::Path,
    process::{Command, Output},
};

fn lcm_flash() -> Command {
    Command::new(env!("CARGO_BIN_EXE_lcm-flash"))
}

fn run(args: &[&str]) -> Output {
    lcm_flash().args(args).output().expect("spawn lcm-flash")
}

fn build_thumb_image(
    base: u32,
    marker: Option<&[u8; MARKER_LEN]>,
    insns: &[u16],
    pool: &[u32],
) -> Vec<u8> {
    let mut out = if let Some(m) = marker {
        m.to_vec()
    } else {
        let mut hdr = vec![0u8; 16];
        hdr[..4].copy_from_slice(&chip::INITIAL_MSP.to_le_bytes());
        let entry = base + 17;
        for i in 1..4 {
            hdr[i * 4..i * 4 + 4].copy_from_slice(&entry.to_le_bytes());
        }
        hdr
    };
    for &hw in insns {
        out.extend_from_slice(&hw.to_le_bytes());
    }
    while !out.len().is_multiple_of(4) {
        out.extend_from_slice(&0x46c0u16.to_le_bytes());
    }
    for &w in pool {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

fn hex_record(addr: u16, rec_type: u8, data: &[u8]) -> String {
    let mut bytes = vec![u8::try_from(data.len()).unwrap()];
    bytes.extend_from_slice(&addr.to_be_bytes());
    bytes.push(rec_type);
    bytes.extend_from_slice(data);
    let sum = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    bytes.push(sum.wrapping_neg());
    let mut out = String::from(":");
    for b in bytes {
        let _ = write!(out, "{b:02X}");
    }
    out
}

fn build_intel_hex(upper: u16, addr: u16, payload: &[u8]) -> String {
    let mut lines = vec![hex_record(0, 0x04, &upper.to_be_bytes())];
    for (i, chunk) in payload.chunks(16).enumerate() {
        let chunk_addr = addr + u16::try_from(i * 16).unwrap();
        lines.push(hex_record(chunk_addr, 0x00, chunk));
    }
    lines.push(hex_record(0, 0x01, &[]));
    lines.join("\n")
}

fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> String {
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write fixture");
    path.to_str().expect("utf8 path").to_owned()
}

#[test]
fn audit_and_flash_dry_run_reject_missing_reset_handler() {
    let dir = tempfile::tempdir().unwrap();
    let mut vector_only = Vec::new();
    vector_only.extend_from_slice(&0x2000_0800u32.to_le_bytes());
    vector_only.extend_from_slice(&0x0800_0009u32.to_le_bytes());
    let bin = write_file(dir.path(), "vector-only.bin", &vector_only);
    for args in [vec!["audit", &bin], vec!["flash", "--dry-run", &bin]] {
        let output = run(&args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "unexpected success: {stderr}");
        assert!(
            stderr.contains("reset handler is not in the image"),
            "stderr: {stderr}"
        );
    }

    let gap_hex = [
        hex_record(0, 0x04, &0x0800u16.to_be_bytes()),
        hex_record(0, 0x00, &vector_only),
        hex_record(12, 0x00, &[0xfe, 0xe7]),
        hex_record(0, 0x01, &[]),
    ]
    .join("\n");
    let hex = write_file(dir.path(), "handler-gap.hex", gap_hex.as_bytes());
    for args in [vec!["audit", &hex], vec!["flash", "--dry-run", &hex]] {
        let output = run(&args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "unexpected success: {stderr}");
        assert!(
            stderr.contains("reset handler is not in the image"),
            "stderr: {stderr}"
        );
    }
}

#[test]
fn flash_dry_run_accepts_valid_bin_and_intel_hex_offline() {
    let dir = tempfile::tempdir().unwrap();
    // Safe GPIOD RMW touching PD1/PD6 while preserving PD5 (SWDIO).
    let payload = build_thumb_image(
        chip::FLASH_BASE,
        None,
        &[0x4802, 0x6801, 0x4a02, 0x4391, 0x6001, 0xe7fe],
        &[chip::GPIOD_BASE, 0x0000_300c],
    );
    let mut full = [0xffu8; chip::FLASH_SIZE];
    full[..payload.len()].copy_from_slice(&payload);
    let expected_sha = programmer::digest(&full);

    let bin = write_file(dir.path(), "safe.bin", &payload);
    let out = run(&["flash", "--dry-run", &bin]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&expected_sha), "stdout: {stdout}");

    let hex_doc = build_intel_hex(0x0800, 0x0000, &payload);
    let hex_path = write_file(dir.path(), "safe.hex", hex_doc.as_bytes());
    let out = run(&["flash", "--dry-run", &hex_path]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&expected_sha), "stdout: {stdout}");
}

#[test]
fn flash_dry_run_rejects_option_bytes_hex_swd_pin_reconfig_and_option_byte_writes() {
    let dir = tempfile::tempdir().unwrap();

    let ob_hex = build_intel_hex(0x1fff, 0xf800, &[0xaa, 0x55]);
    let ob_hex_path = write_file(dir.path(), "opt.hex", ob_hex.as_bytes());
    let out = run(&["flash", "--dry-run", &ob_hex_path]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Option Bytes"), "stderr: {stderr}");

    // Clears PB5 (SWCLK) via direct GPIOB_MODER overwrite.
    let bad_swclk = build_thumb_image(
        chip::FLASH_BASE,
        None,
        &[0x4801, 0x2100, 0x6001, 0xe7fe],
        &[chip::GPIOB_BASE],
    );
    let swclk_path = write_file(dir.path(), "bad_pb5.bin", &bad_swclk);
    let out = run(&["flash", "--dry-run", &swclk_path]);
    assert!(!out.status.success());

    // Clears PD5 (SWDIO, bits 11:10 = 0x0c00) via GPIOD_MODER RMW.
    let bad_swdio = build_thumb_image(
        chip::FLASH_BASE,
        None,
        &[0x4802, 0x6801, 0x4a02, 0x4391, 0x6001, 0xe7fe],
        &[chip::GPIOD_BASE, 0x0000_0c00],
    );
    let swdio_path = write_file(dir.path(), "bad_pd5.bin", &bad_swdio);
    let out = run(&["flash", "--dry-run", &swdio_path]);
    assert!(!out.status.success());

    // Computed Option Bytes write without literal address.
    let bad_ob = build_thumb_image(
        chip::FLASH_BASE,
        None,
        &[0x4802, 0x3010, 0x21cc, 0x8001, 0xe7fe, 0x46c0],
        &[chip::OPT_BYTES_BASE - 0x10],
    );
    let ob_bin_path = write_file(dir.path(), "bad_ob.bin", &bad_ob);
    let out = run(&["flash", "--dry-run", &ob_bin_path]);
    assert!(!out.status.success());
}

#[test]
fn audit_supports_standalone_bin_hex_and_app_policy() {
    let dir = tempfile::tempdir().unwrap();

    let standalone = build_thumb_image(chip::FLASH_BASE, None, &[0xe7fe], &[]);
    let standalone_bin = write_file(dir.path(), "standalone.bin", &standalone);
    let out = run(&["audit", &standalone_bin]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let standalone_hex = write_file(
        dir.path(),
        "standalone.hex",
        build_intel_hex(0x0800, 0x0000, &standalone).as_bytes(),
    );
    let out = run(&["audit", &standalone_hex]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Safe app touching GPIOA BSRR/BRR only.
    let safe_app = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x2048, 0x0600, 0x2102, 0x6181, 0x6281, 0xe7fe],
        &[],
    );
    let safe_app_path = write_file(dir.path(), "safe_app.bin", &safe_app);
    let out = run(&["audit", "--app", &safe_app_path]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // App attempting to reconfigure GPIOA_MODER must fail under --app.
    let bad_app = build_thumb_image(
        APP_BASE,
        Some(APP_MARKER),
        &[0x4801, 0x2114, 0x6001, 0xe7fe],
        &[chip::GPIOA_BASE],
    );
    let bad_app_path = write_file(dir.path(), "bad_app.bin", &bad_app);
    let out = run(&["audit", "--app", &bad_app_path]);
    assert!(!out.status.success());
}

#[test]
fn write_commands_still_require_probe_current_and_write() {
    for (command, extras) in [
        (&["flash"][..], &[][..]),
        (&["probe", "restore"][..], &["--sha256", "deadbeef"][..]),
    ] {
        let mut args = command.to_vec();
        args.push("image.bin");
        args.extend_from_slice(extras);

        assert!(
            !run(&args).status.success(),
            "{command:?} missing all flags"
        );

        args.extend(["--probe", "0483:3748:123"]);
        assert!(
            !run(&args).status.success(),
            "{command:?} missing --current and --write"
        );

        args.extend(["--current", "before.bin"]);
        assert!(!run(&args).status.success(), "{command:?} missing --write");
    }

    // --dry-run must conflict with write authorization flags.
    assert!(
        !run(&[
            "flash",
            "--dry-run",
            "--probe",
            "0483:3748:123",
            "image.bin"
        ])
        .status
        .success()
    );
    assert!(
        !run(&["flash", "--dry-run", "--write", "image.bin"])
            .status
            .success()
    );
}

#[test]
fn probe_list_and_inspect_json_flags_are_recognized() {
    let out = run(&["probe", "--help"]);
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for sub in ["list", "inspect", "backup", "verify", "restore"] {
        assert!(stdout.contains(sub), "missing {sub} in:\n{stdout}");
    }

    let out = run(&["probe", "inspect", "--help"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--json"));

    let out = run(&["update", "ble", "--help"]);
    assert!(out.status.success());
    let ble_help = String::from_utf8_lossy(&out.stdout);
    for flag in [
        "--device",
        "--device-profile",
        "--usb",
        "--port",
        "--no-reboot",
    ] {
        assert!(ble_help.contains(flag), "missing {flag} in:\n{ble_help}");
    }
}

#[test]
fn only_current_update_workflows_are_exposed() {
    assert!(run(&["update", "--help"]).status.success());
    for args in [
        &["stage0", "--help"][..],
        &["ota", "--help"],
        &["update", "migrate-ble", "--help"],
        &["update", "export", "7", "app.bin", "out.lcm"],
        &["audit", "--slot", "0", "--help"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
}

#[test]
fn build_help_uses_the_invoked_command() {
    for (via_cargo, name) in [(false, "lcm-flash"), (true, "cargo vesc lcm")] {
        let mut tool = lcm_flash();
        if via_cargo {
            tool.env("CARGO_VESC_LCM", "1");
        } else {
            tool.env_remove("CARGO_VESC_LCM");
        }
        let out = tool.args(["build", "--help"]).output().unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("Usage: {name} build ")));
    }
}
