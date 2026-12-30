//! Vector-less LCM application (`0x0800_0A00`, `PVAPP004`).
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
hk32f030m::boot_app_image!(
    marker = lcm_protocol::update::APP_MARKER,
    entry = lcm_fw::app_board::run_app,
);
