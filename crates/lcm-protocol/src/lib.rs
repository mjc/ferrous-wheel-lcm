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
/// Remote settings read/write wire protocol.
pub mod settings;
/// Firmware update wire format, image verification and installation.
pub mod update;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_crc16_xmodem(bytes: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for &byte in bytes {
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                if crc & 0x8000 != 0 {
                    crc = (crc << 1) ^ 0x1021;
                } else {
                    crc <<= 1;
                }
            }
        }
        crc
    }

    #[test]
    fn crc16_xmodem_matches_standard_check_vector() {
        assert_eq!(crc(b""), 0x0000);
        assert_eq!(crc(b"123456789"), 0x31c3);
        assert_eq!(crc(b"123456789"), ref_crc16_xmodem(b"123456789"));
    }

    #[cfg(not(target_arch = "arm"))]
    proptest::proptest! {
        #[test]
        fn crc_matches_bitwise_xmodem_model(data in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..512)) {
            proptest::prop_assert_eq!(crc(&data), ref_crc16_xmodem(&data));
        }

        #[test]
        fn crc_from_is_associative_across_splits(
            prefix in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..256),
            suffix in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..256),
        ) {
            let mut combined = prefix.clone();
            combined.extend_from_slice(&suffix);
            proptest::prop_assert_eq!(crc_from(crc(&prefix), &suffix), crc(&combined));
            proptest::prop_assert_eq!(crc_from(0, &combined), crc(&combined));
        }

        #[test]
        fn image_version_enforces_nonzero_and_preserves_wire_encoding(raw in proptest::prelude::any::<u32>()) {
            let parsed = ImageVersion::try_new(raw);
            if raw == 0 {
                proptest::prop_assert_eq!(parsed, None);
                proptest::prop_assert_eq!(ImageVersion::option_to_raw(None), 0);
            } else {
                let v = parsed.expect("non-zero u32 must be accepted");
                proptest::prop_assert_eq!(v.get(), raw);
                proptest::prop_assert_eq!(v.to_le_bytes(), raw.to_le_bytes());
                proptest::prop_assert_eq!(ImageVersion::option_to_raw(Some(v)), raw);
                proptest::prop_assert_eq!(ImageVersion::new(core::num::NonZeroU32::new(raw).unwrap()), v);
            }
        }
    }
}
