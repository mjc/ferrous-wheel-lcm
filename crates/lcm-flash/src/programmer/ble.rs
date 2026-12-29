//! BLE OTA updater via the `lcm-bridge` VESC package running on the ESC.

use anyhow::{Context, Result, bail, ensure};
use lcm_protocol::recovery::{BENCH_REBOOT_FRAME, ImageVersion, PAGE_SIZE, SlotId, Slots};
use lcm_protocol::stage0::{self, APP_SLOT_SIZE};
use std::{
    thread,
    time::{Duration, Instant},
};
use vesc_protocol::{BeWriter, LeReader, LeWriter, wire_enum};
use vescpkg_client::{DeviceTarget, VescSession, open_vesc_session};

const CMD_SEND_RAW: u8 = 0x02;
const CMD_OTA_BEGIN: u8 = 0x10;
const CMD_OTA_PAGE: u8 = 0x11;
const CMD_OTA_ARM: u8 = 0x12;
const CMD_OTA_STATUS: u8 = 0x13;

const OTA_STATE_ARMED: u8 = 2;
const OTA_STATE_SENDING: u8 = 3;
const OTA_STATE_DONE: u8 = 4;
const OTA_STATE_ERROR: u8 = 5;
const CMD_STAGE0_BEGIN: u8 = 0x30;
const CMD_STAGE0_PAGE: u8 = 0x31;
const CMD_STAGE0_ARM: u8 = 0x32;
const CMD_STAGE0_STATUS: u8 = 0x33;
const CMD_STAGE0_ENTER_OTA: u8 = 0x34;
const CMD_STAGE0_RESET: u8 = 0x35;

wire_enum! {
    /// Rev 3 bridge OTA state decoded from `CMD_STAGE0_STATUS`.
    pub enum BridgeOtaState {
        /// No Stage 0 image is buffered.
        Idle = 0,
        /// Bridge is receiving Stage 0 pages.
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
pub struct Stage0BridgeStatus {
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

impl Stage0BridgeStatus {
    /// Decode the complete `CMD_STAGE0_STATUS` reply.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() == 12 && bytes[0] == CMD_STAGE0_STATUS,
            "unexpected CMD_STAGE0_STATUS reply: {bytes:02x?}"
        );
        let mut reader = LeReader::new(&bytes[1..]);
        let state_byte = reader
            .read_u8()
            .map_err(|err| anyhow::anyhow!("truncated CMD_STAGE0_STATUS state: {err}"))?;
        let state = BridgeOtaState::from_wire_id(state_byte)
            .ok_or_else(|| anyhow::anyhow!("unknown Stage 0 bridge OTA state {state_byte}"))?;
        let pages_sent = reader
            .read_u8()
            .map_err(|err| anyhow::anyhow!("truncated CMD_STAGE0_STATUS pages_sent: {err}"))?;
        let req_page = reader
            .read_u8()
            .map_err(|err| anyhow::anyhow!("truncated CMD_STAGE0_STATUS req_page: {err}"))?;
        let req_version = reader
            .read_u32()
            .map_err(|err| anyhow::anyhow!("truncated CMD_STAGE0_STATUS req_version: {err}"))?;
        let confirm_version = reader
            .read_u32()
            .map_err(|err| anyhow::anyhow!("truncated CMD_STAGE0_STATUS confirm_version: {err}"))?;
        Ok(Self {
            state,
            pages_sent,
            req_page,
            req_version,
            confirm_version,
        })
    }
}

/// Construct the Rev 3 Stage 0 arm command with CRC-32 little-endian and CRC-16 big-endian.
#[must_use]
pub fn stage0_arm_command(image: &[u8; APP_SLOT_SIZE]) -> [u8; 7] {
    let mut command = [0; 7];
    let (head, tail) = command.split_at_mut(5);
    let mut le = LeWriter::new(head);
    let _ = le.write_u8(CMD_STAGE0_ARM);
    let _ = le.write_u32(stage0::crc32_ieee(image));
    let mut be = BeWriter::new(tail);
    let _ = be.write_u16(lcm_protocol::crc(image));
    command
}

/// Construct a Rev 3 bridge page command for one validated application page.
#[must_use]
pub fn stage0_page_command(
    page: stage0::Stage0PageIndex,
    bytes: &[u8; PAGE_SIZE],
) -> [u8; 2 + PAGE_SIZE] {
    let mut command = [0; 2 + PAGE_SIZE];
    let mut writer = LeWriter::new(&mut command);
    let _ = writer.write_u8(CMD_STAGE0_PAGE);
    let _ = writer.write_u8(page.as_u8());
    let _ = writer.write_bytes(bytes);
    command
}

/// Clear any staged or armed Rev 3 Stage 0 session on `lcm-bridge`.
pub fn reset_stage0(target: &DeviceTarget) -> Result<()> {
    eprintln!("Connecting to VESC device {target:?}...");
    let mut session = open_vesc_session(target)
        .map_err(|err| anyhow::anyhow!("connect VESC device {target:?}: {err}"))?;
    let ack = exchange(&mut session, &[CMD_STAGE0_RESET]).context("CMD_STAGE0_RESET")?;
    ensure!(
        ack == [CMD_STAGE0_RESET, 0],
        "bridge rejected CMD_STAGE0_RESET: {ack:02x?}"
    );
    Ok(())
}

/// Upload and install one Rev 3 Stage 0 application image through the bridge.
pub fn update_stage0(
    target: &DeviceTarget,
    version: ImageVersion,
    image: &[u8; APP_SLOT_SIZE],
    trigger_reboot: bool,
) -> Result<()> {
    ensure!(
        stage0::verify_app(image) == Some(version),
        "Stage 0 application does not match version {}",
        version.get()
    );
    eprintln!("Connecting to VESC device {target:?}...");
    let mut session = open_vesc_session(target)
        .map_err(|err| anyhow::anyhow!("connect VESC device {target:?}: {err}"))?;
    let ack = exchange(&mut session, &[CMD_STAGE0_BEGIN]).context("CMD_STAGE0_BEGIN")?;
    ensure!(
        ack == [CMD_STAGE0_BEGIN, 0],
        "bridge rejected CMD_STAGE0_BEGIN: {ack:02x?}"
    );
    let (pages, remainder) = image.as_chunks::<PAGE_SIZE>();
    ensure!(
        remainder.is_empty() && pages.len() == usize::from(stage0::APP_PAGES_U8),
        "unexpected Stage 0 app page count"
    );
    for (page, bytes) in pages.iter().enumerate() {
        let page_idx = u8::try_from(page)
            .ok()
            .and_then(stage0::Stage0PageIndex::try_new)
            .context("Stage 0 page index out of range")?;
        let command = stage0_page_command(page_idx, bytes);
        let ack =
            exchange(&mut session, &command).with_context(|| format!("CMD_STAGE0_PAGE {page}"))?;
        ensure!(
            ack == [CMD_STAGE0_PAGE, command[1]],
            "bridge rejected Stage 0 page {page}: {ack:02x?}"
        );
    }
    let arm = stage0_arm_command(image);
    let ack = exchange(&mut session, &arm).context("CMD_STAGE0_ARM")?;
    ensure!(
        ack == [CMD_STAGE0_ARM, 0],
        "bridge rejected CMD_STAGE0_ARM: {ack:02x?}"
    );
    let mut reboot_attempts = 0u8;
    let mut last_enter_ota: Option<Instant> = None;
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        let status = Stage0BridgeStatus::parse(
            &exchange(&mut session, &[CMD_STAGE0_STATUS]).context("CMD_STAGE0_STATUS")?,
        )?;
        let enter_ready =
            last_enter_ota.is_none_or(|sent| sent.elapsed() >= Duration::from_millis(1_500));
        if trigger_reboot
            && status.state == BridgeOtaState::Armed
            && status.pages_sent == 0
            && reboot_attempts < 6
            && enter_ready
        {
            match exchange(&mut session, &[CMD_STAGE0_ENTER_OTA]) {
                Ok(ack) if ack == [CMD_STAGE0_ENTER_OTA, 0] => {
                    eprintln!(
                        "Queued Stage 0 recovery trigger ({}/6)...",
                        reboot_attempts + 1
                    );
                }
                Ok(ack) => {
                    eprintln!("Bridge rejected CMD_STAGE0_ENTER_OTA: {ack:02x?}");
                }
                Err(err) => {
                    eprintln!("CMD_STAGE0_ENTER_OTA exchange failed: {err}");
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
                "bridge reports Stage 0 OTA error (request page {}, version {})",
                status.req_page,
                status.req_version
            ),
            BridgeOtaState::Armed | BridgeOtaState::Sending => {
                thread::sleep(Duration::from_millis(150));
            }
            BridgeOtaState::Idle | BridgeOtaState::Loading => bail!(
                "bridge reset to {:?} before Stage 0 CONFIRM (pages_sent={})",
                status.state,
                status.pages_sent
            ),
        }
    }
    bail!("timed out waiting for Stage 0 CONFIRM over BLE")
}

fn exchange(session: &mut VescSession, payload: &[u8]) -> Result<Vec<u8>> {
    session
        .app_data_exchange_with_timeout(payload, Duration::from_secs(3))
        .map_err(|err| anyhow::anyhow!("BLE app-data exchange failed: {err}"))
}

/// Upload one 4 KiB packaged slot to `lcm-bridge` via `target`, arm local UART
/// OTA, optionally trigger a bench reboot, and wait for the loader's `CONFIRM`
/// frame.
///
/// # Errors
///
/// Returns an error if connecting fails, the bridge rejects a command or
/// reports an error, or confirmation times out.
///
/// # Panics
///
/// Does not panic on well-formed bridge replies; status slice lengths are
/// checked before conversion.
pub fn update(
    target: &DeviceTarget,
    slot: SlotId,
    version: ImageVersion,
    images: &Slots,
    trigger_reboot: bool,
) -> Result<()> {
    let slot_bytes = &images[slot.index()];
    eprintln!("Connecting to VESC device {target:?}...");
    let mut session = open_vesc_session(target)
        .map_err(|err| anyhow::anyhow!("connect VESC device {target:?}: {err}"))?;

    // 1. Begin OTA session on VESC bridge
    let mut begin = [0u8; 6];
    begin[0] = CMD_OTA_BEGIN;
    begin[1] = slot.as_u8();
    begin[2..6].copy_from_slice(&version.to_le_bytes());
    let ack = exchange(&mut session, &begin).context("CMD_OTA_BEGIN")?;
    ensure!(
        ack == [CMD_OTA_BEGIN, 0],
        "bridge rejected CMD_OTA_BEGIN: {ack:02x?}"
    );

    // 2. Upload all 32 × 128-byte pages into VESC RAM over BLE
    let (pages, remainder) = slot_bytes.as_chunks::<PAGE_SIZE>();
    ensure!(
        remainder.is_empty(),
        "slot length must be a multiple of {PAGE_SIZE}"
    );
    let total_pages = pages.len();
    for (page, page_bytes) in pages.iter().enumerate() {
        let mut pkt = [0u8; 2 + PAGE_SIZE];
        pkt[0] = CMD_OTA_PAGE;
        pkt[1] = u8::try_from(page)?;
        pkt[2..].copy_from_slice(page_bytes);
        let ack = exchange(&mut session, &pkt).with_context(|| format!("CMD_OTA_PAGE {page}"))?;
        ensure!(
            ack == [CMD_OTA_PAGE, pkt[1]],
            "bridge rejected page {page}: {ack:02x?}"
        );
        if (page + 1).is_multiple_of(8) || page + 1 == total_pages {
            eprintln!("Uploaded {}/{total_pages} pages to VESC RAM...", page + 1);
        }
    }

    // 3. Arm local UART OTA with full-slot CRC-16 check
    let crc = lcm_protocol::crc(slot_bytes).to_be_bytes();
    let ack = exchange(&mut session, &[CMD_OTA_ARM, crc[0], crc[1]]).context("CMD_OTA_ARM")?;
    ensure!(
        ack == [CMD_OTA_ARM, 0],
        "bridge rejected CMD_OTA_ARM: {ack:02x?}"
    );
    eprintln!(
        "Armed VESC bridge for slot {} version {} (CRC-16 {}).",
        slot.as_u8(),
        version.get(),
        hex::encode(crc)
    );

    // 4. Trigger bench-ota app reboot into loader (only until loader starts polling!)
    if trigger_reboot {
        send_reboot_trigger(&mut session);
        eprintln!("Sent bench-ota reboot trigger to LCM over UART.");
        thread::sleep(Duration::from_millis(350));
    }

    // 5. Poll OTA status until CONFIRM arrives
    wait_for_confirm(&mut session, slot, version, trigger_reboot)
}

fn send_reboot_trigger(session: &mut VescSession) {
    let mut raw = [0u8; 1 + BENCH_REBOOT_FRAME.len()];
    raw[0] = CMD_SEND_RAW;
    raw[1..].copy_from_slice(&BENCH_REBOOT_FRAME);
    let _ = exchange(session, &raw);
}

fn wait_for_confirm(
    session: &mut VescSession,
    slot: SlotId,
    version: ImageVersion,
    trigger_reboot: bool,
) -> Result<()> {
    let start = Instant::now();
    let deadline = Duration::from_secs(20);
    let mut last_printed = (0xffu8, 0xffu8, 0xffu8);
    let mut reboot_attempts = 1u8;
    while start.elapsed() < deadline {
        let status = exchange(session, &[CMD_OTA_STATUS]).context("CMD_OTA_STATUS")?;
        ensure!(
            status.len() == 14 && status[0] == CMD_OTA_STATUS,
            "unexpected CMD_OTA_STATUS reply: {status:02x?}"
        );
        let state = status[1];
        let confirm_slot = status[2];
        let pages_sent = status[3];
        let req_slot = status[4];
        let req_page = status[5];
        let mut reader = LeReader::new(&status[6..]);
        let req_ver = reader
            .read_u32()
            .ok()
            .context("truncated CMD_OTA_STATUS req_ver")?;
        let confirm_ver = reader
            .read_u32()
            .ok()
            .context("truncated CMD_OTA_STATUS confirm_ver")?;
        if (state, pages_sent, req_page) != last_printed {
            eprintln!(
                "OTA state={state} pages_sent={pages_sent} last_req=(slot={req_slot}, page={req_page}, ver={req_ver}) confirm_ver={confirm_ver}"
            );
            last_printed = (state, pages_sent, req_page);
        }
        // If still armed with 0 pages sent, retry the reboot frame (in case the first missed the 25 ms RX window).
        if trigger_reboot && state == OTA_STATE_ARMED && pages_sent == 0 && reboot_attempts < 6 {
            send_reboot_trigger(session);
            reboot_attempts += 1;
            eprintln!("Retried bench-ota reboot trigger ({reboot_attempts}/6)...");
        }
        match state {
            OTA_STATE_DONE => {
                ensure!(
                    confirm_slot == slot.as_u8() && confirm_ver == version.get(),
                    "loader confirmed slot {confirm_slot} version {confirm_ver}, expected slot {} version {}",
                    slot.as_u8(),
                    version.get()
                );
                println!(
                    "BLE OTA complete! Loader committed slot {} version {} ({pages_sent} pages sent) and sent verified CONFIRM.",
                    slot.as_u8(),
                    version.get()
                );
                return Ok(());
            }
            OTA_STATE_ERROR => {
                bail!(
                    "bridge reported OTA error (expected slot {} v{}; loader requested slot {req_slot} page {req_page} current_ver={req_ver})",
                    slot.as_u8(),
                    version.get()
                );
            }
            OTA_STATE_ARMED | OTA_STATE_SENDING => {
                thread::sleep(Duration::from_millis(150));
            }
            other => bail!("unexpected bridge OTA state {other}"),
        }
    }
    bail!("timed out waiting for LCM loader CONFIRM over BLE")
}

#[cfg(test)]
mod stage0_tests {
    use super::*;

    #[test]
    fn status_parses_all_fields_and_rejects_bad_wire_values() {
        let mut reply = [CMD_STAGE0_STATUS, 2, 17, 9, 0, 0, 0, 0, 0, 0, 0, 0];
        reply[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        reply[8..12].copy_from_slice(&0x8765_4321u32.to_le_bytes());
        assert_eq!(
            Stage0BridgeStatus::parse(&reply).unwrap(),
            Stage0BridgeStatus {
                state: BridgeOtaState::Armed,
                pages_sent: 17,
                req_page: 9,
                req_version: 0x1234_5678,
                confirm_version: 0x8765_4321,
            }
        );
        assert!(Stage0BridgeStatus::parse(&reply[..11]).is_err());
        reply[1] = 6;
        assert!(Stage0BridgeStatus::parse(&reply).is_err());
    }

    #[test]
    fn arm_command_encodes_crc32_little_endian_and_crc16_big_endian() {
        let image = [0x5a; APP_SLOT_SIZE];
        let command = stage0_arm_command(&image);
        assert_eq!(command[0], CMD_STAGE0_ARM);
        assert_eq!(
            &command[1..5],
            &crate::firmware::stage0::crc32_ieee(&image).to_le_bytes()
        );
        assert_eq!(&command[5..7], &lcm_protocol::crc(&image).to_be_bytes());
    }

    #[test]
    fn page_command_encodes_page_and_exact_payload() {
        let data = [0xa7; PAGE_SIZE];
        let last = stage0::Stage0PageIndex::MANIFEST;
        let command = stage0_page_command(last, &data);
        assert_eq!(command[0], CMD_STAGE0_PAGE);
        assert_eq!(command[1], last.as_u8());
        assert_eq!(&command[2..], &data);
    }
}
