//! Allocation-free community light module protocol and display policy.
#![no_std]
#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::as_conversions,
        clippy::cast_lossless,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )
)]

/// Maximum Refloat poll response with all 64 optional bytes.
pub const MAX_FRAME: usize = refloat_protocol::MAX_LCM_POLL_FRAME;
pub use refloat_protocol::LCM_POLL_HEADER;

/// Compact integer-only status-bar animations and special display patterns.
pub mod anim;
/// Battery alert policy and board-agnostic VESC state-of-charge tracking.
pub mod battery;
mod display;
pub use display::{Display, Headlight, HeadlightDir, HeadlightDrive};
/// Smooth headlight PWM fader, direction crossfade, and remote brightness tracking.
pub mod fader;
/// Fixed-point VESC `COMM_GET_IMU_DATA` decoder and lift/roll orientation tracking.
pub mod imu;
/// CRC-16-protected persistent user preferences and animation slot assignments.
pub mod prefs;
#[cfg(all(test, not(target_arch = "arm")))]
mod strategies;
mod wire;
pub use wire::{
    CentiampCurrent, Decivolts, DisplaySample, FootpadState, LCM_COMMAND_EXTERNAL_SHUTDOWN_STATUS,
    LCM_COMMAND_ID, LcmBrightness, Link, Motion, PARKED_MAX_INPUT_CENTIAMPS, Percent,
    RGB_LCM_POLL_FRAME, ReceiveStatus, RefloatFlags, RefloatState, SelectiveBatteryPoll, Source,
    Telemetry, UNIVERSAL_LCM_POLL_FRAME, UniversalRequest, VALUES_SETUP_SELECTIVE_MASK,
    VALUES_SETUP_SELECTIVE_REQUEST_FRAME, crc, decode_rgb_relay, decode_values_selective_battery,
    decode_values_selective_battery_poll, is_external_shutdown_payload,
};
