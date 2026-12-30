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
#[cfg(all(
    target_os = "none",
    any(
        feature = "pintv",
        feature = "xrv",
        feature = "gtv",
        feature = "adv-p42a",
        feature = "adv-dg40",
        feature = "adv2",
        feature = "atom"
    )
))]
pub mod app_board;
/// Bare-metal HK32F030MF4P6 LCM board support package.
#[cfg(all(
    target_os = "none",
    any(
        feature = "pintv",
        feature = "xrv",
        feature = "gtv",
        feature = "adv-p42a",
        feature = "adv-dg40",
        feature = "adv2",
        feature = "atom"
    )
))]
pub mod board;
pub mod buzzer;
/// Zero-overhead const-generic tick divider.
pub mod divider;
pub mod input;
pub mod menu;
/// Single-owner UART and lighting state machine.
pub mod module;
/// Conservative power-off policy for the LCM application.
pub mod power;
/// Zero-sized electrical polarity wrappers (`ActiveLow` / `ActiveHigh`).
pub mod signal;
/// Nonblocking cooperative UART frame session.
pub mod uart;

pub use module::Module;

#[cfg(test)]
mod tests;
