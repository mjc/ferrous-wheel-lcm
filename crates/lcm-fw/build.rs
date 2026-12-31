//! Keep each Cortex-M0 image within its own linker region.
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
            ("lcm-shim", 0x0800_0000u32, 256u32, "lcm-shim.ld"),
            ("lcm-bootloader", 0x0800_0100u32, 1792u32, "lcm-bl.ld"),
            ("lcm-app", 0x0800_0800u32, 14208u32, "lcm-app.ld"),
            (
                "lcm-bl-updater",
                0x0800_0800u32,
                14208u32,
                "lcm-bl-updater.ld",
            ),
            ("lcm-shim-migrator", 0x0800_0a00u32, 13696u32, "lcm.ld"),
        ] {
            println!("cargo:rustc-link-arg-bin={name}=--nmagic");
            println!("cargo:rustc-link-arg-bin={name}=--defsym=image_base={addr}");
            println!("cargo:rustc-link-arg-bin={name}=--defsym=image_size={size}");
            println!("cargo:rustc-link-arg-bin={name}=-T{dir}/{script}");
        }
    }
}
