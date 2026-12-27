//! Keep each Cortex-M0 image within its own linker region.
fn main() {
    println!("cargo:rerun-if-changed=budget.ld");
    println!("cargo:rerun-if-changed=pintv.ld");
    if std::env::var("TARGET").as_deref() == Ok("thumbv6m-none-eabi") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bin=lcm-size=-T{dir}/budget.ld");
        for (name, addr, size) in [
            ("pintv-loader", 0x08000000, 8160),
            ("pintv-a", 0x08002000, 3968),
            ("pintv-b", 0x08003000, 3968),
        ] {
            println!("cargo:rustc-link-arg-bin={name}=--defsym=image_base={addr}");
            println!("cargo:rustc-link-arg-bin={name}=--defsym=image_size={size}");
            println!("cargo:rustc-link-arg-bin={name}=-T{dir}/pintv.ld");
        }
    }
}
