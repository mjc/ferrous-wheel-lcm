//! Combined Stage 1 and full community LCM application binary (`0x0800_0A00`).
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(target_os = "none")]
hk32f030m::boot_image!(
    marker = lcm_protocol::stage0::STAGE1_APP_MARKER,
    entry = lcm_fw::stage1_board::run_stage1_app,
);
