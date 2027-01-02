//! Keep each Cortex-M0 image within its own linker region.
use lcm_protocol::update::{
    APP_BASE, APP_BODY_SIZE_U32, BL_BASE, BL_SIZE_U32, LEGACY_APP_BASE, LEGACY_APP_BODY_SIZE_U32,
    SHIM_BASE, SHIM_SIZE_U32,
};

fn main() {
    println!("cargo:rerun-if-changed=lcm.ld");
    println!("cargo:rerun-if-changed=lcm-shim.ld");
    println!("cargo:rerun-if-changed=lcm-bl.ld");
    println!("cargo:rerun-if-changed=lcm-bl-updater.ld");
    println!("cargo:rerun-if-changed=lcm-app.ld");
    println!("cargo:rerun-if-env-changed=LCM_SHIM_IMAGE_PATH");
    println!("cargo:rerun-if-env-changed=LCM_BL_IMAGE_PATH");
    if std::env::var("TARGET").as_deref() == Ok("thumbv6m-none-eabi") {
        #[expect(
            clippy::unwrap_used,
            reason = "Cargo always supplies CARGO_MANIFEST_DIR to build scripts"
        )]
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        for (name, addr, size, script) in [
            ("lcm-shim", SHIM_BASE, SHIM_SIZE_U32, "lcm-shim.ld"),
            ("lcm-bootloader", BL_BASE, BL_SIZE_U32, "lcm-bl.ld"),
            ("lcm-app", APP_BASE, APP_BODY_SIZE_U32, "lcm-app.ld"),
            (
                "lcm-bl-updater",
                APP_BASE,
                APP_BODY_SIZE_U32,
                "lcm-bl-updater.ld",
            ),
            // The optional migrator targets the pre-shim layout so it can install the new shim.
            (
                "lcm-shim-migrator",
                LEGACY_APP_BASE,
                LEGACY_APP_BODY_SIZE_U32,
                "lcm.ld",
            ),
        ] {
            println!("cargo:rustc-link-arg-bin={name}=--nmagic");
            println!("cargo:rustc-link-arg-bin={name}=--defsym=image_base={addr}");
            println!("cargo:rustc-link-arg-bin={name}=--defsym=image_size={size}");
            println!("cargo:rustc-link-arg-bin={name}=-T{dir}/{script}");
        }
    }
}
