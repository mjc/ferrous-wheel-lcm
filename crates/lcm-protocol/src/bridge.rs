//! BLE command IDs exposed by the LCM bridge package.

use vesc_protocol::wire_enum;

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

/// `CMD_UPDATE_BEGIN` reply: the bridge is ready to receive application pages.
pub const UPDATE_BEGIN_STARTED: u8 = 0;
/// `CMD_UPDATE_BEGIN` reply: an update or settings request is already active.
pub const UPDATE_BEGIN_REJECTED: u8 = 1;
/// `CMD_UPDATE_ARM` and `CMD_UPDATE_EMBEDDED` reply: the image is armed.
pub const UPDATE_ARM_STARTED: u8 = 0;
/// `CMD_UPDATE_EMBEDDED` reply: an update or settings request is already active.
///
/// `CMD_UPDATE_ARM` uses the same byte to report that no upload is in progress.
pub const UPDATE_ARM_ALREADY_ACTIVE: u8 = 1;
/// `CMD_UPDATE_PAGE` reply: the page data length was not [`crate::PAGE_SIZE`].
///
/// An accepted page echoes its index instead, which is always below
/// [`crate::update::APP_PAGES_U8`].
pub const PAGE_STATUS_INVALID_LENGTH: u8 = 0xfe;
/// `CMD_UPDATE_PAGE` reply: no upload is in progress or the page index is out of range.
pub const PAGE_STATUS_REJECTED: u8 = 0xff;

/// Time allowed for an armed update to recover the LCM, in milliseconds.
pub const UPDATE_WAIT_TIMEOUT_MS: u32 = 45_000;
/// Minimum delay between bootloader recovery triggers, in milliseconds.
pub const UPDATE_RETRY_DELAY_MS: u16 = 1_500;
/// Maximum bootloader recovery triggers sent in one waiting period.
pub const UPDATE_MAX_ATTEMPTS: u8 = 6;

const _: () = assert!(crate::update::APP_PAGES_U8 <= PAGE_STATUS_INVALID_LENGTH);

wire_enum! {
    /// State of the bridge's buffered UART OTA transfer.
    pub enum OtaState {
        /// No OTA image is loaded.
        Idle = 0,
        /// The bridge is receiving application pages over BLE.
        Loading = 1,
        /// The verified image is waiting for loader requests.
        Armed = 2,
        /// The bridge is serving pages to the loader.
        Sending = 3,
        /// The loader confirmed the installed application.
        Done = 4,
        /// The transfer failed.
        Error = 5,
    }
}

impl OtaState {
    /// Return the wire state byte.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.id()
    }

    /// Return whether the bridge is waiting for or serving loader requests.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Armed | Self::Sending)
    }
}

/// Decoded 12-byte `CMD_UPDATE_STATUS` reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateStatus {
    /// Current bridge OTA state.
    pub state: OtaState,
    /// Number of application pages sent to the loader.
    pub pages_sent: u8,
    /// Most recently requested page, or `0xff` if none has been requested.
    pub req_page: u8,
    /// Version from the most recent loader request; zero if unavailable.
    pub req_version: u32,
    /// Version from the verified loader confirmation; zero if unavailable.
    pub confirm_version: u32,
}

/// Invalid `CMD_UPDATE_STATUS` reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatusError {
    /// The reply length was not exactly 12 bytes.
    WrongLength(usize),
    /// The first byte was not `CMD_UPDATE_STATUS`.
    WrongCommand(u8),
    /// The state byte is not a recognized OTA state.
    UnknownState(u8),
}

impl UpdateStatus {
    /// Encode this status as a complete 12-byte reply.
    #[must_use]
    pub fn encode(&self) -> [u8; UPDATE_STATUS_REPLY_LEN] {
        let request = self.req_version.to_le_bytes();
        let confirm = self.confirm_version.to_le_bytes();
        [
            CMD_UPDATE_STATUS,
            self.state.id(),
            self.pages_sent,
            self.req_page,
            request[0],
            request[1],
            request[2],
            request[3],
            confirm[0],
            confirm[1],
            confirm[2],
            confirm[3],
        ]
    }

    /// Encode into the beginning of `out`, leaving any remaining bytes untouched.
    /// Returns `None` without writing if the buffer is too short.
    pub fn encode_into(&self, out: &mut [u8]) -> Option<usize> {
        let (dst, _) = out.split_first_chunk_mut::<UPDATE_STATUS_REPLY_LEN>()?;
        *dst = self.encode();
        Some(UPDATE_STATUS_REPLY_LEN)
    }

    /// Decode a complete status reply, requiring exactly 12 bytes.
    ///
    /// # Errors
    ///
    /// Returns an error for an incorrect length or command, or an unknown state.
    pub fn decode(payload: &[u8]) -> Result<Self, UpdateStatusError> {
        let [
            command,
            state,
            pages_sent,
            req_page,
            r0,
            r1,
            r2,
            r3,
            c0,
            c1,
            c2,
            c3,
        ] = <[u8; UPDATE_STATUS_REPLY_LEN]>::try_from(payload)
            .map_err(|_| UpdateStatusError::WrongLength(payload.len()))?;
        if command != CMD_UPDATE_STATUS {
            return Err(UpdateStatusError::WrongCommand(command));
        }
        let state = OtaState::from_wire_id(state).ok_or(UpdateStatusError::UnknownState(state))?;
        Ok(Self {
            state,
            pages_sent,
            req_page,
            req_version: u32::from_le_bytes([r0, r1, r2, r3]),
            confirm_version: u32::from_le_bytes([c0, c1, c2, c3]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_matches_golden_bytes() {
        let status = UpdateStatus {
            state: OtaState::Armed,
            pages_sent: 17,
            req_page: 9,
            req_version: 0x1234_5678,
            confirm_version: 0x8765_4321,
        };
        let bytes = [
            0x33, 2, 17, 9, 0x78, 0x56, 0x34, 0x12, 0x21, 0x43, 0x65, 0x87,
        ];
        assert_eq!(status.encode(), bytes);
        assert_eq!(UpdateStatus::decode(&bytes), Ok(status));
        let mut out = [0xaa; 13];
        assert_eq!(status.encode_into(&mut out), Some(12));
        assert_eq!(&out[..12], &bytes);
        assert_eq!(out[12], 0xaa);
        let mut short = [0xaa; 11];
        assert_eq!(status.encode_into(&mut short), None);
        assert_eq!(short, [0xaa; 11]);
    }

    #[test]
    fn sentinel_and_zero_versions_are_preserved() {
        let bytes = [0x33, 0, 0, 0xff, 0, 0, 0, 0, 0, 0, 0, 0];
        let status = UpdateStatus {
            state: OtaState::Idle,
            pages_sent: 0,
            req_page: 0xff,
            req_version: 0,
            confirm_version: 0,
        };
        assert_eq!(UpdateStatus::decode(&bytes), Ok(status));
        assert_eq!(status.encode(), bytes);
    }

    #[test]
    fn rejects_invalid_replies_in_wire_validation_order() {
        assert_eq!(
            UpdateStatus::decode(&[]),
            Err(UpdateStatusError::WrongLength(0))
        );
        assert_eq!(
            UpdateStatus::decode(&[0; 13]),
            Err(UpdateStatusError::WrongLength(13))
        );
        assert_eq!(
            UpdateStatus::decode(&[0; 12]),
            Err(UpdateStatusError::WrongCommand(0))
        );
        let mut bytes = [0; 12];
        bytes[0] = CMD_UPDATE_STATUS;
        bytes[1] = 6;
        assert_eq!(
            UpdateStatus::decode(&bytes),
            Err(UpdateStatusError::UnknownState(6))
        );
    }

    #[test]
    fn all_states_round_trip() {
        for state in [
            OtaState::Idle,
            OtaState::Loading,
            OtaState::Armed,
            OtaState::Sending,
            OtaState::Done,
            OtaState::Error,
        ] {
            let status = UpdateStatus {
                state,
                pages_sent: 112,
                req_page: 0xff,
                req_version: u32::MAX,
                confirm_version: 0,
            };
            assert_eq!(UpdateStatus::decode(&status.encode()), Ok(status));
        }
    }
}
