//! Optional compile-time embedded universal `.lcm` image stored in package `.rodata` flash.

use lcm_protocol::update;

/// Compile-time bundled universal LCM application image.
#[derive(Clone, Copy)]
pub(crate) struct EmbeddedApp {
    /// Complete 13,824-byte Rev 3 `.lcm` slot image in `.rodata`.
    pub(crate) bytes: &'static [u8; update::APP_SLOT_SIZE],
    /// Whole-slot CRC-16/XMODEM matching `StagedImage::arm_fallback`.
    pub(crate) crc16: u16,
    /// Manifest application version (`v1`, etc.).
    pub(crate) version: u32,
}

#[cfg(lcm_embedded_app)]
const EMBEDDED_BYTES: &[u8; update::APP_SLOT_SIZE] = include_bytes!(env!("LCM_EMBEDDED_APP_PATH"));

#[cfg(lcm_embedded_app)]
const EMBEDDED_CRC16: u16 = lcm_protocol::crc(EMBEDDED_BYTES);

#[cfg(lcm_embedded_app)]
const EMBEDDED_VERSION: u32 = match EMBEDDED_BYTES.split_at(update::APP_BODY_SIZE + 12).1 {
    [v0, v1, v2, v3, ..] => u32::from_le_bytes([*v0, *v1, *v2, *v3]),
    _ => 0,
};

#[cfg(lcm_embedded_app)]
const _: () = assert!(EMBEDDED_VERSION != 0);

/// Compile-time bundled `.lcm` image when built with `embed-app` or `LCM_EMBED_APP`.
#[cfg(lcm_embedded_app)]
pub(crate) const EMBEDDED_APP: Option<EmbeddedApp> = Some(EmbeddedApp {
    bytes: EMBEDDED_BYTES,
    crc16: EMBEDDED_CRC16,
    version: EMBEDDED_VERSION,
});

/// Absent when built without `embed-app` / `LCM_EMBED_APP`.
#[cfg(not(lcm_embedded_app))]
pub(crate) const EMBEDDED_APP: Option<EmbeddedApp> = None;
