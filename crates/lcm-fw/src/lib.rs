//! Community HK32F030MF4P6 Light Control Module (LCM) firmware.
//!
//! All hardware-agnostic library code ([`Module`], [`app`], [`power`], and
//! [`signal`]) is `#![forbid(unsafe_code)]`; bare-metal MMIO and Cortex-M0
//! primitives are encapsulated inside [`hk32f030m`], and `app_board` limits
//! `unsafe` strictly to claiming bootloader-initialized ZST peripheral handles.

#![no_std]
#![deny(unsafe_code)]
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

pub mod app;
/// app physical board adapter reusing [`board`] peripherals and pin guards.
#[cfg(all(target_os = "none", any(feature = "pintv", feature = "adv2")))]
pub mod app_board;
/// Bare-metal PintV / ADV2 LCM board support package (HK32F030MF4P6).
#[cfg(all(target_os = "none", any(feature = "pintv", feature = "adv2")))]
pub mod board;
pub mod buzzer;
pub mod input;
pub mod menu;
/// Single-owner UART and lighting state machine.
pub mod module;
/// Conservative power-off policy for the LCM application.
pub mod power;
/// Zero-sized electrical polarity wrappers (`ActiveLow` / `ActiveHigh`).
pub mod signal;

pub use module::Module;

#[cfg(test)]
mod tests;
