//! BLE OTA updater via the `lcm-bridge` VESC package running on the ESC.

use anyhow::{Context, Result, bail, ensure};
use hk32f030m::PAGE_SIZE;
use lcm_protocol::update::ImageVersion;
use lcm_protocol::update::{self, APP_SLOT_SIZE};
use std::{
    convert::Infallible,
    thread,
    time::{Duration, Instant},
};
use vesc_protocol::{BeWriter, LeReader, LeWriter, wire_enum};
use vescpkg_client::{
    AppDataExchangeError, AppDataReply, DeviceTarget, VescSession, open_vesc_session,
};

const CMD_UPDATE_BEGIN: u8 = 0x30;
const CMD_UPDATE_PAGE: u8 = 0x31;
const CMD_UPDATE_ARM: u8 = 0x32;
const CMD_UPDATE_STATUS: u8 = 0x33;
const CMD_UPDATE_ENTER_OTA: u8 = 0x34;
const CMD_UPDATE_RESET: u8 = 0x35;

wire_enum! {
    /// Rev 3 bridge OTA state decoded from `CMD_UPDATE_STATUS`.
    pub enum BridgeOtaState {
        /// No app image is buffered.
        Idle = 0,
        /// Bridge is receiving app pages.
        Loading = 1,
        /// Image is verified and waiting for loader requests.
        Armed = 2,
        /// Loader requests are being served.
        Sending = 3,
        /// Loader confirmed the installed application.
        Done = 4,
        /// Loader rejected the image or request.
        Error = 5,
    }
}

/// Parsed 12-byte Rev 3 bridge status reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeStatus {
    /// Current bridge OTA state.
    pub state: BridgeOtaState,
    /// Number of UART application pages sent.
    pub pages_sent: u8,
    /// Most recent requested page index.
    pub req_page: u8,
    /// Version reported by the most recent request.
    pub req_version: u32,
    /// Version reported by the verified loader confirmation.
    pub confirm_version: u32,
}

impl BridgeStatus {
    /// Decode the complete `CMD_UPDATE_STATUS` reply.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 12 && bytes[0] == CMD_UPDATE_STATUS,
            "unexpected CMD_UPDATE_STATUS reply: {bytes:02x?}"
        );
        let mut reader = LeReader::new(&bytes[1..]);
        let state_byte = reader
            .read_u8()
            .map_err(|err| anyhow::anyhow!("truncated CMD_UPDATE_STATUS state: {err}"))?;
        let state = BridgeOtaState::from_wire_id(state_byte)
            .ok_or_else(|| anyhow::anyhow!("unknown bridge update state {state_byte}"))?;
        let pages_sent = reader
            .read_u8()
            .map_err(|err| anyhow::anyhow!("truncated CMD_UPDATE_STATUS pages_sent: {err}"))?;
        let req_page = reader
            .read_u8()
            .map_err(|err| anyhow::anyhow!("truncated CMD_UPDATE_STATUS req_page: {err}"))?;
        let req_version = reader
            .read_u32()
            .map_err(|err| anyhow::anyhow!("truncated CMD_UPDATE_STATUS req_version: {err}"))?;
        let confirm_version = reader
            .read_u32()
            .map_err(|err| anyhow::anyhow!("truncated CMD_UPDATE_STATUS confirm_version: {err}"))?;
        Ok(Self {
            state,
            pages_sent,
            req_page,
            req_version,
            confirm_version,
        })
    }
}

/// Construct the firmware update arm command with CRC-32 little-endian and CRC-16 big-endian.
#[must_use]
pub fn update_arm_command(image: &[u8; APP_SLOT_SIZE]) -> [u8; 7] {
    let mut command = [0; 7];
    let (head, tail) = command.split_at_mut(5);
    let mut le = LeWriter::new(head);
    let _ = le.write_u8(CMD_UPDATE_ARM);
    let _ = le.write_u32(update::crc32_ieee(image));
    let mut be = BeWriter::new(tail);
    let _ = be.write_u16(lcm_protocol::crc(image));
    command
}

/// Construct a Rev 3 bridge page command for one validated application page.
#[must_use]
pub fn update_page_command(
    page: update::PageIndex,
    bytes: &[u8; PAGE_SIZE],
) -> [u8; 2 + PAGE_SIZE] {
    let mut command = [0; 2 + PAGE_SIZE];
    let mut writer = LeWriter::new(&mut command);
    let _ = writer.write_u8(CMD_UPDATE_PAGE);
    let _ = writer.write_u8(page.as_u8());
    let _ = writer.write_bytes(bytes);
    command
}

/// Clear any staged or armed firmware update session on `lcm-bridge`.
pub fn reset(target: &DeviceTarget) -> Result<()> {
    eprintln!("Connecting to VESC device {target:?}...");
    let mut session = open_vesc_session(target)
        .map_err(|err| anyhow::anyhow!("connect VESC device {target:?}: {err}"))?;
    let ack = exchange(&mut session, &[CMD_UPDATE_RESET]).context("CMD_UPDATE_RESET")?;
    ensure!(
        ack == [CMD_UPDATE_RESET, 0],
        "bridge rejected CMD_UPDATE_RESET: {ack:02x?}"
    );
    Ok(())
}

/// Upload and install one Rev 3 application image through the bridge.
pub fn update(
    target: &DeviceTarget,
    version: ImageVersion,
    image: &[u8; APP_SLOT_SIZE],
    trigger_reboot: bool,
) -> Result<()> {
    ensure!(
        update::verify_app(image) == Some(version),
        "application does not match version {}",
        version.get()
    );
    eprintln!("Connecting to VESC device {target:?}...");
    let mut session = open_vesc_session(target)
        .map_err(|err| anyhow::anyhow!("connect VESC device {target:?}: {err}"))?;
    let ack = exchange(&mut session, &[CMD_UPDATE_BEGIN]).context("CMD_UPDATE_BEGIN")?;
    ensure!(
        ack == [CMD_UPDATE_BEGIN, 0],
        "bridge rejected CMD_UPDATE_BEGIN: {ack:02x?}"
    );
    let (pages, remainder) = image.as_chunks::<PAGE_SIZE>();
    ensure!(
        remainder.is_empty() && pages.len() == usize::from(update::APP_PAGES_U8),
        "unexpected app page count"
    );
    for (page, bytes) in pages.iter().enumerate() {
        let page_idx = u8::try_from(page)
            .ok()
            .and_then(update::PageIndex::try_new)
            .context("bootloader page index out of range")?;
        let command = update_page_command(page_idx, bytes);
        let ack =
            exchange(&mut session, &command).with_context(|| format!("CMD_UPDATE_PAGE {page}"))?;
        ensure!(
            ack == [CMD_UPDATE_PAGE, command[1]],
            "bridge rejected app page {page}: {ack:02x?}"
        );
    }
    let arm = update_arm_command(image);
    let ack = exchange(&mut session, &arm).context("CMD_UPDATE_ARM")?;
    ensure!(
        ack == [CMD_UPDATE_ARM, 0],
        "bridge rejected CMD_UPDATE_ARM: {ack:02x?}"
    );
    let mut reboot_attempts = 0u8;
    let mut last_enter_ota: Option<Instant> = None;
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        let status = BridgeStatus::parse(
            &exchange(&mut session, &[CMD_UPDATE_STATUS]).context("CMD_UPDATE_STATUS")?,
        )?;
        let enter_ready =
            last_enter_ota.is_none_or(|sent| sent.elapsed() >= Duration::from_millis(1_500));
        if trigger_reboot
            && status.state == BridgeOtaState::Armed
            && status.pages_sent == 0
            && reboot_attempts < 6
            && enter_ready
        {
            match exchange(&mut session, &[CMD_UPDATE_ENTER_OTA]) {
                Ok(ack) if ack == [CMD_UPDATE_ENTER_OTA, 0] => {
                    eprintln!(
                        "Queued bootloader recovery trigger ({}/6)...",
                        reboot_attempts + 1
                    );
                }
                Ok(ack) => {
                    eprintln!("Bridge rejected CMD_UPDATE_ENTER_OTA: {ack:02x?}");
                }
                Err(err) => {
                    eprintln!("CMD_UPDATE_ENTER_OTA exchange failed: {err}");
                }
            }
            last_enter_ota = Some(Instant::now());
            reboot_attempts += 1;
        }
        match status.state {
            BridgeOtaState::Done => {
                ensure!(
                    status.confirm_version == version.get(),
                    "bridge confirmed version {}, expected {}",
                    status.confirm_version,
                    version.get()
                );
                return Ok(());
            }
            BridgeOtaState::Error => bail!(
                "bridge reports bootloader OTA error (request page {}, version {})",
                status.req_page,
                status.req_version
            ),
            BridgeOtaState::Armed | BridgeOtaState::Sending => {
                thread::sleep(Duration::from_millis(150));
            }
            BridgeOtaState::Idle | BridgeOtaState::Loading => bail!(
                "bridge reset to {:?} before bootloader CONFIRM (pages_sent={})",
                status.state,
                status.pages_sent
            ),
        }
    }
    bail!("timed out waiting for bootloader CONFIRM over BLE")
}

fn classify_app_data_reply(expected_opcode: u8, reply: &[u8]) -> AppDataReply<Vec<u8>, Infallible> {
    if reply.first().copied() == Some(expected_opcode) {
        AppDataReply::Match(reply.to_vec())
    } else {
        AppDataReply::Ignore
    }
}

fn exchange(session: &mut VescSession, payload: &[u8]) -> Result<Vec<u8>> {
    let expected_opcode = payload
        .first()
        .copied()
        .context("BLE app-data request payload must not be empty")?;
    match session.app_data_exchange_with(payload, Duration::from_secs(3), |reply| {
        classify_app_data_reply(expected_opcode, reply)
    }) {
        Ok(bytes) => Ok(bytes),
        Err(AppDataExchangeError::Client(err)) => {
            Err(anyhow::anyhow!("BLE app-data exchange failed: {err}"))
        }
        Err(AppDataExchangeError::Rejected(never)) => match never {},
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;

    #[test]
    fn status_parses_all_fields_and_rejects_bad_wire_values() {
        let mut reply = [CMD_UPDATE_STATUS, 2, 17, 9, 0, 0, 0, 0, 0, 0, 0, 0];
        reply[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        reply[8..12].copy_from_slice(&0x8765_4321u32.to_le_bytes());
        assert_eq!(
            BridgeStatus::parse(&reply).unwrap(),
            BridgeStatus {
                state: BridgeOtaState::Armed,
                pages_sent: 17,
                req_page: 9,
                req_version: 0x1234_5678,
                confirm_version: 0x8765_4321,
            }
        );
        assert!(BridgeStatus::parse(&reply[..11]).is_err());
        reply[1] = 6;
        assert!(BridgeStatus::parse(&reply).is_err());
    }

    #[test]
    fn arm_command_encodes_crc32_little_endian_and_crc16_big_endian() {
        let image = [0x5a; APP_SLOT_SIZE];
        let command = update_arm_command(&image);
        assert_eq!(command[0], CMD_UPDATE_ARM);
        assert_eq!(
            &command[1..5],
            &crate::firmware::update::crc32_ieee(&image).to_le_bytes()
        );
        assert_eq!(&command[5..7], &lcm_protocol::crc(&image).to_be_bytes());
    }

    #[test]
    fn page_command_encodes_page_and_exact_payload() {
        let data = [0xa7; PAGE_SIZE];
        let last = update::PageIndex::MANIFEST;
        let command = update_page_command(last, &data);
        assert_eq!(command[0], CMD_UPDATE_PAGE);
        assert_eq!(command[1], last.as_u8());
        assert_eq!(&command[2..], &data);
    }

    #[test]
    fn app_data_reply_classifier_ignores_unmatched_opcodes_and_empty_frames() {
        assert_eq!(
            classify_app_data_reply(CMD_UPDATE_STATUS, &[]),
            AppDataReply::Ignore
        );
        // Unrelated app-data traffic (e.g., Refloat notifications) with a different opcode byte.
        assert_eq!(
            classify_app_data_reply(CMD_UPDATE_STATUS, &[0x65, 0x01, 0x02]),
            AppDataReply::Ignore
        );
        let reply = [CMD_UPDATE_STATUS, 2, 17, 9];
        assert_eq!(
            classify_app_data_reply(CMD_UPDATE_STATUS, &reply),
            AppDataReply::Match(reply.to_vec())
        );
    }
}
