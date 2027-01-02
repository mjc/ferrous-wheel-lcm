//! BLE OTA updater via the `lcm-bridge` VESC package running on the ESC.

use anyhow::{Context, Result, bail, ensure};
use hk32f030m::PAGE_SIZE;
use lcm_protocol::bridge::{
    CMD_UPDATE_ARM, CMD_UPDATE_BEGIN, CMD_UPDATE_ENTER_OTA, CMD_UPDATE_PAGE, CMD_UPDATE_RESET,
    CMD_UPDATE_STATUS, UPDATE_STATUS_REPLY_LEN,
};
use lcm_protocol::update::ImageVersion;
use lcm_protocol::update::{self, APP_SLOT_SIZE};
use std::{
    convert::Infallible,
    thread,
    time::{Duration, Instant},
};
use vesc_protocol::{LeWriter, wire_enum};
use vescpkg_client::{
    AppDataExchangeError, AppDataReply, DeviceTarget, VescSession, open_vesc_session,
};

const PAGE_MAX_ATTEMPTS: u8 = 3;
const PAGE_RETRY_BACKOFF: Duration = Duration::from_millis(100);
const EXCHANGE_MAX_ATTEMPTS: u8 = 3;
const EXCHANGE_RETRY_BACKOFF: Duration = Duration::from_millis(100);
const BOOTLOADER_UPDATE_TIMEOUT: Duration = Duration::from_secs(45);
const ENTER_OTA_RETRY_INTERVAL: Duration = Duration::from_millis(1_500);
const OTA_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(150);
const _: () = assert!(APP_SLOT_SIZE.is_multiple_of(PAGE_SIZE));
const _: () = assert!(APP_SLOT_SIZE / PAGE_SIZE == 112);
const _: () = assert!(update::APP_PAGES_U8 == 112);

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
            bytes.len() == UPDATE_STATUS_REPLY_LEN && bytes[0] == CMD_UPDATE_STATUS,
            "unexpected CMD_UPDATE_STATUS reply: {bytes:02x?}"
        );
        let [
            _opcode,
            state_byte,
            pages_sent,
            req_page,
            req_v0,
            req_v1,
            req_v2,
            req_v3,
            confirm_v0,
            confirm_v1,
            confirm_v2,
            confirm_v3,
        ]: [u8; UPDATE_STATUS_REPLY_LEN] = bytes
            .try_into()
            .context("validated status reply has unexpected length")?;
        let state = BridgeOtaState::from_wire_id(state_byte)
            .ok_or_else(|| anyhow::anyhow!("unknown bridge update state {state_byte}"))?;
        let req_version = u32::from_le_bytes([req_v0, req_v1, req_v2, req_v3]);
        let confirm_version = u32::from_le_bytes([confirm_v0, confirm_v1, confirm_v2, confirm_v3]);
        Ok(Self {
            state,
            pages_sent,
            req_page,
            req_version,
            confirm_version,
        })
    }
}

/// Construct the firmware update arm command with CRC-16 big-endian.
#[must_use]
pub fn update_arm_command(image: &[u8; APP_SLOT_SIZE]) -> [u8; 3] {
    let [hi, lo] = lcm_protocol::crc(image).to_be_bytes();
    [CMD_UPDATE_ARM, hi, lo]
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
    if let Err(mismatch) = exchange_ack(&mut session, &[CMD_UPDATE_RESET], [CMD_UPDATE_RESET, 0])
        .context("CMD_UPDATE_RESET")?
    {
        bail!(
            "bridge rejected CMD_UPDATE_RESET: {:02x?}",
            mismatch.as_slice()
        );
    }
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
    send_ack_with_retry("CMD_UPDATE_BEGIN", || {
        exchange_ack(&mut session, &[CMD_UPDATE_BEGIN], [CMD_UPDATE_BEGIN, 0])
    })?;
    let (pages, _) = image.as_chunks::<PAGE_SIZE>();
    for (page_idx, bytes) in (0..update::APP_PAGES_U8).zip(pages) {
        let page = usize::from(page_idx);
        let page_idx = update::PageIndex::try_new(page_idx)
            .context("compiled app page range exceeds bootloader index")?;
        let command = update_page_command(page_idx, bytes);
        send_page_with_retry(page, || exchange_page_ack(&mut session, &command, page_idx))?;
    }
    let arm = update_arm_command(image);
    send_ack_with_retry("CMD_UPDATE_ARM", || {
        exchange_ack(&mut session, &arm, [CMD_UPDATE_ARM, 0])
    })?;
    let mut reboot_attempts = 0u8;
    let mut last_enter_ota: Option<Instant> = None;
    let deadline = Instant::now() + BOOTLOADER_UPDATE_TIMEOUT;
    while Instant::now() < deadline {
        let status = send_status_with_retry(|| exchange_status_reply(&mut session))?;
        let enter_ready =
            last_enter_ota.is_none_or(|sent| sent.elapsed() >= ENTER_OTA_RETRY_INTERVAL);
        if trigger_reboot
            && status.state == BridgeOtaState::Armed
            && status.pages_sent == 0
            && reboot_attempts < 6
            && enter_ready
        {
            match exchange_ack(
                &mut session,
                &[CMD_UPDATE_ENTER_OTA],
                [CMD_UPDATE_ENTER_OTA, 0],
            ) {
                Ok(Ok(())) => {
                    eprintln!(
                        "Queued bootloader recovery trigger ({}/6)...",
                        reboot_attempts + 1
                    );
                }
                Ok(Err(mismatch)) => {
                    eprintln!(
                        "Bridge rejected CMD_UPDATE_ENTER_OTA: {:02x?}",
                        mismatch.as_slice()
                    );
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
                thread::sleep(OTA_STATUS_POLL_INTERVAL);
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

fn exchange_with<T>(
    session: &mut VescSession,
    payload: &[u8],
    classify: impl FnMut(&[u8]) -> AppDataReply<T, Infallible>,
) -> Result<T> {
    match session.app_data_exchange_with(payload, Duration::from_secs(3), classify) {
        Ok(reply) => Ok(reply),
        Err(AppDataExchangeError::Client(err)) => {
            Err(anyhow::anyhow!("BLE app-data exchange failed: {err}"))
        }
        Err(AppDataExchangeError::Rejected(never)) => match never {},
    }
}

const MAX_SHORT_APP_DATA_REPLY_LEN: usize = 255;

#[derive(Debug, PartialEq, Eq)]
struct AckMismatch {
    len: usize,
    bytes: [u8; MAX_SHORT_APP_DATA_REPLY_LEN],
}

impl AckMismatch {
    fn from_reply(reply: &[u8]) -> Self {
        let len = reply.len().min(MAX_SHORT_APP_DATA_REPLY_LEN);
        let mut bytes = [0; MAX_SHORT_APP_DATA_REPLY_LEN];
        bytes[..len].copy_from_slice(&reply[..len]);
        Self { len, bytes }
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn exchange_ack<const N: usize>(
    session: &mut VescSession,
    payload: &[u8; N],
    expected: [u8; 2],
) -> Result<std::result::Result<(), AckMismatch>> {
    const {
        assert!(N > 0, "BLE app-data request payload must not be empty");
    }
    let expected_opcode = payload[0];
    exchange_with(session, payload, |reply| {
        classify_ack_reply(expected_opcode, expected, reply)
    })
}

fn exchange_page_ack(
    session: &mut VescSession,
    payload: &[u8],
    expected_page: update::PageIndex,
) -> Result<std::result::Result<(), AckMismatch>> {
    exchange_with(session, payload, |reply| {
        classify_page_ack_reply(expected_page, reply)
    })
}

fn retry_exchange<T>(label: &str, mut send: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempt = 1;
    loop {
        match send() {
            Ok(reply) => return Ok(reply),
            Err(err) if attempt == EXCHANGE_MAX_ATTEMPTS => {
                return Err(err).with_context(|| label.to_owned());
            }
            Err(err) => {
                eprintln!(
                    "Retrying {label} (attempt {}/{EXCHANGE_MAX_ATTEMPTS}): {err}",
                    attempt + 1
                );
                thread::sleep(EXCHANGE_RETRY_BACKOFF);
                attempt += 1;
            }
        }
    }
}

fn send_ack_with_retry(
    command: &str,
    send: impl FnMut() -> Result<std::result::Result<(), AckMismatch>>,
) -> Result<()> {
    match retry_exchange(command, send)? {
        Ok(()) => Ok(()),
        Err(mismatch) => bail!("bridge rejected {command}: {:02x?}", mismatch.as_slice()),
    }
}

fn send_status_with_retry(
    send: impl FnMut() -> Result<Result<BridgeStatus>>,
) -> Result<BridgeStatus> {
    retry_exchange("CMD_UPDATE_STATUS", send)?.context("CMD_UPDATE_STATUS")
}

fn send_page_with_retry(
    page: usize,
    mut send: impl FnMut() -> Result<std::result::Result<(), AckMismatch>>,
) -> Result<()> {
    let mut attempt = 1;
    loop {
        match send() {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(mismatch)) => {
                bail!(
                    "bridge rejected app page {page}: {:02x?}",
                    mismatch.as_slice()
                );
            }
            Err(err) if attempt == PAGE_MAX_ATTEMPTS => {
                return Err(err).with_context(|| format!("CMD_UPDATE_PAGE {page}"));
            }
            Err(err) => {
                eprintln!(
                    "Retrying app page {page} (attempt {}/{PAGE_MAX_ATTEMPTS}): {err}",
                    attempt + 1
                );
                thread::sleep(PAGE_RETRY_BACKOFF);
                attempt += 1;
            }
        }
    }
}

fn classify_ack_reply(
    expected_opcode: u8,
    expected: [u8; 2],
    reply: &[u8],
) -> AppDataReply<std::result::Result<(), AckMismatch>, Infallible> {
    match reply.first().copied() {
        Some(opcode) if opcode != expected_opcode => AppDataReply::Ignore,
        None => AppDataReply::Ignore,
        Some(_) if reply == expected => AppDataReply::Match(Ok(())),
        Some(_) => AppDataReply::Match(Err(AckMismatch::from_reply(reply))),
    }
}

fn classify_page_ack_reply(
    expected_page: update::PageIndex,
    reply: &[u8],
) -> AppDataReply<std::result::Result<(), AckMismatch>, Infallible> {
    match reply {
        [CMD_UPDATE_PAGE, 0xfe..=0xff] => AppDataReply::Match(Err(AckMismatch::from_reply(reply))),
        [CMD_UPDATE_PAGE, page] if *page < update::APP_PAGES_U8 => {
            if *page < expected_page.as_u8() {
                AppDataReply::Ignore
            } else if *page == expected_page.as_u8() {
                AppDataReply::Match(Ok(()))
            } else {
                AppDataReply::Match(Err(AckMismatch::from_reply(reply)))
            }
        }
        [CMD_UPDATE_PAGE, _] | [CMD_UPDATE_PAGE, ..] => {
            AppDataReply::Match(Err(AckMismatch::from_reply(reply)))
        }
        _ => AppDataReply::Ignore,
    }
}

fn exchange_status_reply(session: &mut VescSession) -> Result<Result<BridgeStatus>> {
    exchange_with(session, &[CMD_UPDATE_STATUS], |reply| {
        if reply.first().copied() != Some(CMD_UPDATE_STATUS) {
            AppDataReply::Ignore
        } else {
            AppDataReply::Match(BridgeStatus::parse(reply))
        }
    })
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
    fn arm_command_encodes_crc16_big_endian() {
        let image = [0x5a; APP_SLOT_SIZE];
        let command = update_arm_command(&image);
        assert_eq!(command[0], CMD_UPDATE_ARM);
        assert_eq!(&command[1..3], &lcm_protocol::crc(&image).to_be_bytes());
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
    fn page_retry_succeeds_on_first_attempt() {
        let mut attempts = 0;
        send_page_with_retry(7, || {
            attempts += 1;
            Ok(Ok(()))
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }

    #[test]
    fn page_retry_recovers_after_two_timeouts() {
        let mut attempts = 0;
        send_page_with_retry(81, || {
            attempts += 1;
            if attempts < 3 {
                Err(anyhow::anyhow!("ReplyTimeout"))
            } else {
                Ok(Ok(()))
            }
        })
        .unwrap();
        assert_eq!(attempts, 3);
    }

    #[test]
    fn page_retry_stops_immediately_on_rejection_ack() {
        let mut attempts = 0;
        let result = send_page_with_retry(109, || {
            attempts += 1;
            Ok(Err(AckMismatch::from_reply(&[CMD_UPDATE_PAGE, 0xff])))
        });
        assert_eq!(attempts, 1);
        assert_eq!(
            result.unwrap_err().to_string(),
            "bridge rejected app page 109: [31, ff]"
        );
    }

    #[test]
    fn page_ack_ignores_late_previous_page_and_accepts_current_page() {
        let current = update::PageIndex::try_new(11).unwrap();
        assert_eq!(
            classify_page_ack_reply(current, &[CMD_UPDATE_PAGE, 10]),
            AppDataReply::Ignore
        );
        assert_eq!(
            classify_page_ack_reply(current, &[CMD_UPDATE_PAGE, 11]),
            AppDataReply::Match(Ok(()))
        );
    }

    #[test]
    fn page_exchange_ignores_late_previous_page_then_accepts_current_page() {
        let previous = short_reply(&[
            vesc_protocol::comm::COMM_CUSTOM_APP_DATA,
            CMD_UPDATE_PAGE,
            10,
        ]);
        let current_reply = short_reply(&[
            vesc_protocol::comm::COMM_CUSTOM_APP_DATA,
            CMD_UPDATE_PAGE,
            11,
        ]);
        let mut replies = Vec::from(previous);
        replies.extend_from_slice(&current_reply);
        let mut session = VescSession::from_stream(
            Box::new(RepeatingReplies::new(replies, Duration::from_millis(10))),
            Box::new(Vec::<u8>::new()),
        );

        assert_eq!(
            exchange_page_ack(
                &mut session,
                &[CMD_UPDATE_PAGE, 11],
                update::PageIndex::try_new(11).unwrap(),
            )
            .unwrap(),
            Ok(())
        );
        session.disconnect().unwrap();
    }

    #[test]
    fn page_ack_rejections_fail_immediately() {
        let current = update::PageIndex::try_new(11).unwrap();
        for status in [0xfe, 0xff] {
            assert_eq!(
                classify_page_ack_reply(current, &[CMD_UPDATE_PAGE, status]),
                AppDataReply::Match(Err(AckMismatch::from_reply(&[CMD_UPDATE_PAGE, status,])))
            );
        }
    }

    #[test]
    fn page_ack_for_unsent_later_page_fails_immediately() {
        let current = update::PageIndex::try_new(11).unwrap();
        assert_eq!(
            classify_page_ack_reply(current, &[CMD_UPDATE_PAGE, 12]),
            AppDataReply::Match(Err(AckMismatch::from_reply(&[CMD_UPDATE_PAGE, 12])))
        );
    }

    #[test]
    fn malformed_page_ack_fails_immediately() {
        let current = update::PageIndex::try_new(11).unwrap();
        for reply in [&[CMD_UPDATE_PAGE][..], &[CMD_UPDATE_PAGE, 11, 0][..]] {
            assert_eq!(
                classify_page_ack_reply(current, reply),
                AppDataReply::Match(Err(AckMismatch::from_reply(reply)))
            );
        }
    }

    #[test]
    fn endless_late_page_acks_remain_ignored_until_fixed_deadline() {
        let mut session = VescSession::from_stream(
            Box::new(RepeatingReplies::new(
                Vec::from(short_reply(&[
                    vesc_protocol::comm::COMM_CUSTOM_APP_DATA,
                    CMD_UPDATE_PAGE,
                    10,
                ])),
                Duration::from_millis(10),
            )),
            Box::new(Vec::<u8>::new()),
        );
        let started = Instant::now();
        let result = exchange_page_ack(
            &mut session,
            &[CMD_UPDATE_PAGE, 11],
            update::PageIndex::try_new(11).unwrap(),
        );
        let elapsed = started.elapsed();
        assert!(result.unwrap_err().to_string().contains("ReplyTimeout"));
        assert!(elapsed >= Duration::from_secs(3));
        assert!(elapsed < Duration::from_secs(4));
        session.disconnect().unwrap();
    }

    fn short_reply(payload: &[u8; 3]) -> [u8; 8] {
        let mut frame = [0; 8];
        frame[2..5].copy_from_slice(payload);
        assert!(vesc_protocol::seal_short_frame(&mut frame));
        frame
    }

    struct RepeatingReplies {
        bytes: Vec<u8>,
        offset: usize,
        read_delay: Duration,
    }

    impl RepeatingReplies {
        fn new(bytes: Vec<u8>, read_delay: Duration) -> Self {
            Self {
                bytes,
                offset: 0,
                read_delay,
            }
        }
    }

    impl std::io::Read for RepeatingReplies {
        fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
            thread::sleep(self.read_delay);
            let count = output.len().min(self.bytes.len() - self.offset);
            output[..count].copy_from_slice(&self.bytes[self.offset..self.offset + count]);
            self.offset += count;
            if self.offset == self.bytes.len() {
                self.offset = 0;
            }
            Ok(count)
        }
    }

    #[test]
    fn begin_and_arm_retry_recover_after_timeouts() {
        for (command, bad_reply) in [
            ("CMD_UPDATE_BEGIN", [CMD_UPDATE_BEGIN, 1]),
            ("CMD_UPDATE_ARM", [CMD_UPDATE_ARM, 3]),
        ] {
            let mut attempts = 0;
            send_ack_with_retry(command, || {
                attempts += 1;
                if attempts < 3 {
                    Err(anyhow::anyhow!("ReplyTimeout {attempts}"))
                } else {
                    Ok(Ok(()))
                }
            })
            .unwrap();
            assert_eq!(attempts, EXCHANGE_MAX_ATTEMPTS, "{command}");

            let mut exhausted = 0;
            let err = send_ack_with_retry(command, || {
                exhausted += 1;
                Err(anyhow::anyhow!("ReplyTimeout {exhausted}"))
            })
            .unwrap_err();
            assert_eq!(exhausted, EXCHANGE_MAX_ATTEMPTS, "{command}");
            let msg = format!("{err:#}");
            assert!(msg.contains(command), "{msg}");
            assert!(msg.contains("ReplyTimeout 3"), "{msg}");

            let mut nack_attempts = 0;
            let err = send_ack_with_retry(command, || {
                nack_attempts += 1;
                Ok(Err(AckMismatch::from_reply(&bad_reply)))
            })
            .unwrap_err();
            assert_eq!(nack_attempts, 1, "{command} must not retry NACK");
            assert!(
                err.to_string()
                    .contains(&format!("bridge rejected {command}")),
                "{err}"
            );
        }
    }

    #[test]
    fn status_retry_recovers_exhausts_and_does_not_retry_malformed_reply() {
        let expected = BridgeStatus {
            state: BridgeOtaState::Armed,
            pages_sent: 4,
            req_page: 2,
            req_version: 7,
            confirm_version: 0,
        };
        let mut attempts = 0;
        let got = send_status_with_retry(|| {
            attempts += 1;
            if attempts < 3 {
                Err(anyhow::anyhow!("ReplyTimeout {attempts}"))
            } else {
                Ok(Ok(expected))
            }
        })
        .unwrap();
        assert_eq!(got, expected);
        assert_eq!(attempts, EXCHANGE_MAX_ATTEMPTS);

        let mut exhausted = 0;
        let err = send_status_with_retry(|| {
            exhausted += 1;
            Err(anyhow::anyhow!("ReplyTimeout {exhausted}"))
        })
        .unwrap_err();
        assert_eq!(exhausted, EXCHANGE_MAX_ATTEMPTS);
        let msg = format!("{err:#}");
        assert!(msg.contains("CMD_UPDATE_STATUS"), "{msg}");
        assert!(msg.contains("ReplyTimeout 3"), "{msg}");

        let mut parse_attempts = 0;
        let err = send_status_with_retry(|| {
            parse_attempts += 1;
            Ok(BridgeStatus::parse(&[CMD_UPDATE_STATUS, 99]))
        })
        .unwrap_err();
        assert_eq!(parse_attempts, 1, "must not retry malformed status reply");
        assert!(format!("{err:#}").contains("CMD_UPDATE_STATUS"));
    }

    #[test]
    fn status_exchange_returns_parse_error_without_transport_error() {
        let malformed = short_reply(&[
            vesc_protocol::comm::COMM_CUSTOM_APP_DATA,
            CMD_UPDATE_STATUS,
            99,
        ]);
        let mut session = VescSession::from_stream(
            Box::new(RepeatingReplies::new(
                Vec::from(malformed),
                Duration::from_millis(10),
            )),
            Box::new(Vec::<u8>::new()),
        );
        let outer = exchange_status_reply(&mut session).expect("transport succeeded");
        assert!(outer.is_err(), "malformed status should fail parsing");
        session.disconnect().unwrap();
    }

    #[test]
    fn page_retry_returns_last_error_after_three_timeouts() {
        let mut attempts = 0;
        let result = send_page_with_retry(24, || {
            attempts += 1;
            Err(anyhow::anyhow!("ReplyTimeout {attempts}"))
        });
        assert_eq!(attempts, PAGE_MAX_ATTEMPTS);
        let error = result.unwrap_err();
        let context = format!("{error:#}");
        assert!(context.contains("CMD_UPDATE_PAGE 24"));
        assert!(context.contains("ReplyTimeout 3"));
    }

    #[test]
    fn ack_classifier_ignores_unmatched_frames_and_keeps_rejected_bytes() {
        assert_eq!(
            classify_ack_reply(CMD_UPDATE_STATUS, [CMD_UPDATE_STATUS, 0], &[]),
            AppDataReply::Ignore
        );
        // Unrelated app-data traffic (e.g., Refloat notifications) with a different opcode byte.
        assert_eq!(
            classify_ack_reply(
                CMD_UPDATE_STATUS,
                [CMD_UPDATE_STATUS, 0],
                &[0x65, 0x01, 0x02]
            ),
            AppDataReply::Ignore
        );
        assert!(matches!(
            classify_ack_reply(
                CMD_UPDATE_STATUS,
                [CMD_UPDATE_STATUS, 0],
                &[CMD_UPDATE_STATUS, 0]
            ),
            AppDataReply::Match(Ok(()))
        ));
        let mismatch = classify_ack_reply(
            CMD_UPDATE_STATUS,
            [CMD_UPDATE_STATUS, 0],
            &[CMD_UPDATE_STATUS, 2, 17, 9],
        );
        let AppDataReply::Match(Err(mismatch)) = mismatch else {
            panic!("matching opcode should retain rejected ACK bytes");
        };
        assert_eq!(mismatch.as_slice(), &[CMD_UPDATE_STATUS, 2, 17, 9]);
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
