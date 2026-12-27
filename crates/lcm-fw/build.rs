//! Keep this linker script private to the Cortex-M0 size probe.
fn main() {
    println!("cargo:rerun-if-changed=budget.ld");
    if std::env::var("TARGET").as_deref() == Ok("thumbv6m-none-eabi") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bin=lcm-size=-T{dir}/budget.ld");
    }
}
