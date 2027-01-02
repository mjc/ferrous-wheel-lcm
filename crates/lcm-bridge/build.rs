//! Builds the LCM BLE-to-UART bridge VESC package metadata and optionally
//! embeds a compiled universal `.lcm` image into `.rodata` flash.

#![deny(warnings, clippy::pedantic)]

use lcm_protocol::update::{APP_MARKER, APP_SLOT_SIZE, V0_0_2_IMAGE_TAG, verify_app};
use std::env;
use std::fs;
use std::path::PathBuf;

fn resolve_embedded_app_path() -> Option<PathBuf> {
    if let Some(raw) = env::var_os("LCM_EMBED_APP")
        && !raw.is_empty()
    {
        return Some(PathBuf::from(raw));
    }
    if env::var_os("CARGO_FEATURE_EMBED_APP").is_some() {
        let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR")?);
        let root = manifest_dir.parent()?.parent()?;
        let target_dir = env::var_os("CARGO_TARGET_DIR").map_or_else(
            || root.join("target"),
            |dir| {
                let path = PathBuf::from(dir);
                if path.is_absolute() {
                    path
                } else {
                    root.join(path)
                }
            },
        );
        return Some(
            target_dir
                .join("thumbv6m-none-eabi/release")
                .join(format!("lcm-app-{V0_0_2_IMAGE_TAG}.lcm")),
        );
    }
    None
}

fn validate_lcm_file(path: &PathBuf) {
    #[expect(
        clippy::panic,
        reason = "build script fails fast when the embedded LCM image cannot be read"
    )]
    let bytes = fs::read(path).unwrap_or_else(|err| {
        panic!(
            "failed to read embedded LCM image at {}: {err} (run `cargo vesc lcm build` first)",
            path.display()
        )
    });
    assert_eq!(
        bytes.len(),
        APP_SLOT_SIZE,
        "embedded LCM image {} must be exactly {APP_SLOT_SIZE} bytes (got {})",
        path.display(),
        bytes.len()
    );
    // `verify_app` also accepts Slot B updater images, which must not be embedded as apps.
    assert!(
        bytes.starts_with(APP_MARKER),
        "embedded LCM image {} is missing body marker",
        path.display()
    );
    assert!(
        <&[u8; APP_SLOT_SIZE]>::try_from(bytes.as_slice())
            .ok()
            .and_then(verify_app)
            .is_some(),
        "embedded LCM image {} failed manifest or CRC verification",
        path.display()
    );
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(lcm_embedded_app)");
    println!("cargo::rerun-if-env-changed=LCM_EMBED_APP");
    if let Some(path) = resolve_embedded_app_path() {
        validate_lcm_file(&path);
        println!("cargo::rerun-if-changed={}", path.display());
        println!("cargo::rustc-cfg=lcm_embedded_app");
        println!("cargo::rustc-env=LCM_EMBEDDED_APP_PATH={}", path.display());
    }
    vescpkg_build_support::build_current_package();
}
