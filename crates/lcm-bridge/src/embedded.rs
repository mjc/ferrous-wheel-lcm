//! Optional compile-time embedded universal `.lcm` image stored in package `.rodata` flash.

use lcm_protocol::update;

/// Compile-time bundled universal LCM application image.
#[derive(Clone, Copy)]
pub struct EmbeddedApp {
    /// Complete 14,336-byte Rev 3 `.lcm` application-slot image in `.rodata`.
    pub(crate) bytes: &'static [u8; update::APP_SLOT_SIZE],
    /// Whole-slot CRC-16/XMODEM matching `StagedImage::arm_fallback`.
    pub(crate) crc16: u16,
    /// Manifest application version (`v1`, etc.).
    pub(crate) version: update::ImageVersion,
}

#[cfg(lcm_embedded_app)]
const EMBEDDED_BYTES: &[u8; update::APP_SLOT_SIZE] = include_bytes!(env!("LCM_EMBEDDED_APP_PATH"));

#[cfg(lcm_embedded_app)]
const EMBEDDED_CRC16: u16 = lcm_protocol::crc(EMBEDDED_BYTES);

#[cfg(lcm_embedded_app)]
const EMBEDDED_VERSION: update::ImageVersion = update::ImageVersion::new(
    core::num::NonZeroU32::new(u32::from_le_bytes([
        EMBEDDED_BYTES[update::APP_BODY_SIZE + update::MANIFEST_VERSION_OFFSET],
        EMBEDDED_BYTES[update::APP_BODY_SIZE + update::MANIFEST_VERSION_OFFSET + 1],
        EMBEDDED_BYTES[update::APP_BODY_SIZE + update::MANIFEST_VERSION_OFFSET + 2],
        EMBEDDED_BYTES[update::APP_BODY_SIZE + update::MANIFEST_VERSION_OFFSET + 3],
    ]))
    .unwrap(),
);

/// Compile-time bundled `.lcm` image when built with `embed-app` or `LCM_EMBED_APP`.
#[cfg(lcm_embedded_app)]
pub const EMBEDDED_APP: Option<EmbeddedApp> = Some(EmbeddedApp {
    bytes: EMBEDDED_BYTES,
    crc16: EMBEDDED_CRC16,
    version: EMBEDDED_VERSION,
});

/// Absent when built without `embed-app` / `LCM_EMBED_APP`.
#[cfg(not(lcm_embedded_app))]
pub const EMBEDDED_APP: Option<EmbeddedApp> = None;
