//! BLE command IDs exposed by the LCM bridge package.

/// Read bridge status and the latest valid VESC frame seen from the LCM.
pub const CMD_STATUS: u8 = 0x01;
/// Compact startup/liveness status, embedded firmware version, and optional settings read.
pub const CMD_HELLO: u8 = 0x02;
/// Begin loading a Rev 3 single-slot image.
pub const CMD_UPDATE_BEGIN: u8 = 0x30;
/// Upload one application page.
pub const CMD_UPDATE_PAGE: u8 = 0x31;
/// Verify CRC-16 and arm page serving.
pub const CMD_UPDATE_ARM: u8 = 0x32;
/// Query staging and recovery progress.
pub const CMD_UPDATE_STATUS: u8 = 0x33;
/// Enter bootloader recovery.
pub const CMD_UPDATE_ENTER_OTA: u8 = 0x34;
/// Reset staging state.
pub const CMD_UPDATE_RESET: u8 = 0x35;
/// Query or arm the compile-time bundled `.lcm` image.
pub const CMD_UPDATE_EMBEDDED: u8 = 0x36;
/// Length in bytes of the `CMD_UPDATE_STATUS` response.
pub const UPDATE_STATUS_REPLY_LEN: usize = 12;
/// Queue a remote settings read from the LCM app.
pub const CMD_SETTINGS_GET: u8 = 0x40;
/// Queue a remote settings write to the LCM app.
pub const CMD_SETTINGS_SET: u8 = 0x41;
/// Poll remote settings request state and its latest snapshot.
pub const CMD_SETTINGS_POLL: u8 = 0x42;
/// Cancel an in-flight remote settings request.
pub const CMD_SETTINGS_CANCEL: u8 = 0x43;
/// Session-scoped update/settings intents and compact UI state snapshot.
pub const CMD_UI_SESSION: u8 = 0x44;
