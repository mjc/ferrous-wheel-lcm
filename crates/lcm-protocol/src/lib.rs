//! Shared LCM wire CRC, recovery protocol and boot selection.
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

/// Continue VESC UART CRC-16/XMODEM over another slice.
pub(crate) const fn crc_from(crc: u16, bytes: &[u8]) -> u16 {
    vesc_protocol::crc16_update(crc, bytes)
}

/// VESC UART CRC-16/XMODEM.
#[must_use]
pub const fn crc(bytes: &[u8]) -> u16 {
    vesc_protocol::crc16(bytes)
}

pub use hk32f030m::PAGE_SIZE;
/// Firmware update wire format, image verification and installation.
pub mod update;
/// Bench-only UART frame instructing a `bench-ota` app to perform a soft reset
/// into the loader (`[0x02, 5, 36, 0xf5, b'P', b'V', 0xfe, crc_hi, crc_lo, 0x03]`).
pub const BENCH_REBOOT_FRAME: [u8; 10] = {
    let mut frame = [
        0,
        0,
        vesc_protocol::comm::COMM_CUSTOM_APP_DATA,
        0xf5,
        b'P',
        b'V',
        0xfe,
        0,
        0,
        0,
    ];
    assert!(vesc_protocol::seal_short_frame(&mut frame));
    frame
};
/// Non-zero image version (`1..=u32::MAX`).
///
/// Absent prior installed versions are represented as `Option<ImageVersion>` and
/// encoded as `0` on the wire in loader request frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct ImageVersion(core::num::NonZeroU32);

impl ImageVersion {
    /// Wrap a validated [`core::num::NonZeroU32`].
    #[must_use]
    pub const fn new(version: core::num::NonZeroU32) -> Self {
        Self(version)
    }

    /// Construct a version from a raw wire word, rejecting `0`.
    #[must_use]
    pub const fn try_new(raw: u32) -> Option<Self> {
        match core::num::NonZeroU32::new(raw) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Return the underlying non-zero `u32` version.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0.get()
    }

    /// Return the little-endian wire encoding of this version.
    #[must_use]
    pub const fn to_le_bytes(self) -> [u8; 4] {
        self.0.get().to_le_bytes()
    }

    /// Serialize an optional version (`None` encodes as `0`).
    #[must_use]
    pub const fn option_to_raw(version: Option<Self>) -> u32 {
        match version {
            Some(v) => v.get(),
            None => 0,
        }
    }
}
