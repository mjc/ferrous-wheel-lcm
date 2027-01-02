//! BLE OTA updater via the `lcm-bridge` VESC package running on the ESC.

use anyhow::{Context, Result, ensure};
use hk32f030m::PAGE_SIZE;
/// Rev 3 bridge OTA state decoded from `CMD_UPDATE_STATUS`.
pub use lcm_protocol::bridge::OtaState as BridgeOtaState;
use lcm_protocol::bridge::{
    CMD_UPDATE_ARM, CMD_UPDATE_BEGIN, CMD_UPDATE_ENTER_OTA, CMD_UPDATE_PAGE, CMD_UPDATE_RESET,
    CMD_UPDATE_STATUS, UpdateStatus, UpdateStatusError,
};
use lcm_protocol::update::ImageVersion;
use lcm_protocol::update::{self, APP_SLOT_SIZE};
use std::{
    convert::Infallible,
    fmt,
    ops::Deref,
    thread,
    time::{Duration, Instant},
};
use vesc_protocol::LeWriter;
use vescpkg_client::{
    AppDataExchangeError, AppDataReply, DeviceTarget, VescSession, open_vesc_session,
};

const EXCHANGE_MAX_ATTEMPTS: u8 = 3;
const EXCHANGE_RETRY_BACKOFF: Duration = Duration::from_millis(100);
const BOOTLOADER_UPDATE_TIMEOUT: Duration = Duration::from_secs(45);
const ENTER_OTA_RETRY_INTERVAL: Duration = Duration::from_millis(1_500);
const ENTER_OTA_MAX_TRIGGERS: u8 = 6;
const OTA_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(150);
const _: () = assert!(APP_SLOT_SIZE.is_multiple_of(PAGE_SIZE));
const _: () = assert!(APP_SLOT_SIZE / PAGE_SIZE == 112);
const _: () = assert!(update::APP_PAGES_U8 == 112);

/// Parsed 12-byte Rev 3 bridge status reply.
///
/// The fields of the shared [`UpdateStatus`] wire type are readable through [`Deref`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeStatus(pub UpdateStatus);

impl Deref for BridgeStatus {
    type Target = UpdateStatus;

    fn deref(&self) -> &UpdateStatus {
        &self.0
    }
}

impl BridgeStatus {
    /// Decode the complete `CMD_UPDATE_STATUS` reply.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        UpdateStatus::decode(bytes)
            .map(Self)
            .map_err(|err| match err {
                UpdateStatusError::WrongLength(_) | UpdateStatusError::WrongCommand(_) => {
                    anyhow::anyhow!("unexpected CMD_UPDATE_STATUS reply: {bytes:02x?}")
                }
                UpdateStatusError::UnknownState(state) => {
                    anyhow::anyhow!("unknown bridge update state {state}")
                }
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
    exchange_ack(&mut session, &[CMD_UPDATE_RESET], [CMD_UPDATE_RESET, 0])
        .map_err(|err| err.into_report(Request::Command("CMD_UPDATE_RESET")))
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
    exchange_with_retry(Request::Command("CMD_UPDATE_BEGIN"), || {
        exchange_ack(&mut session, &[CMD_UPDATE_BEGIN], [CMD_UPDATE_BEGIN, 0])
    })?;
    let (pages, _) = image.as_chunks::<PAGE_SIZE>();
    for (page_idx, bytes) in (0..update::APP_PAGES_U8).zip(pages) {
        let page_idx = update::PageIndex::try_new(page_idx)
            .context("compiled app page range exceeds bootloader index")?;
        let command = update_page_command(page_idx, bytes);
        exchange_with_retry(Request::Page(page_idx.as_u8()), || {
            exchange_page_ack(&mut session, &command, page_idx)
        })?;
    }
    let arm = update_arm_command(image);
    exchange_with_retry(Request::Command("CMD_UPDATE_ARM"), || {
        exchange_ack(&mut session, &arm, [CMD_UPDATE_ARM, 0])
    })?;
    await_confirm(&mut session, version, trigger_reboot)
}

/// Poll the bridge until the loader confirms `version`, triggering recovery as needed.
fn await_confirm(
    session: &mut VescSession,
    version: ImageVersion,
    trigger_reboot: bool,
) -> Result<()> {
    let mut monitor = UpdateMonitor::new(version, trigger_reboot);
    let started = Instant::now();
    while !UpdateMonitor::expired(started.elapsed()) {
        let status = exchange_with_retry(Request::Command("CMD_UPDATE_STATUS"), || {
            exchange_status_reply(session)
        })?;
        match monitor.observe(status, started.elapsed()) {
            MonitorAction::Complete => return Ok(()),
            MonitorAction::Failed(failure) => return Err(failure.into()),
            MonitorAction::TriggerRecovery { attempt } => {
                trigger_recovery(session, attempt);
                monitor.recovery_finished(started.elapsed());
            }
            MonitorAction::Continue => {}
        }
        thread::sleep(OTA_STATUS_POLL_INTERVAL);
    }
    Err(MonitorFailure::TimedOut.into())
}

/// Ask the bridge to enter bootloader recovery once. Failures are reported but not
/// fatal because the monitor schedules further triggers.
fn trigger_recovery(session: &mut VescSession, attempt: u8) {
    match exchange_ack(session, &[CMD_UPDATE_ENTER_OTA], [CMD_UPDATE_ENTER_OTA, 0]) {
        Ok(()) => {
            eprintln!("Queued bootloader recovery trigger ({attempt}/{ENTER_OTA_MAX_TRIGGERS})...")
        }
        Err(ExchangeError::Rejected(mismatch)) => eprintln!(
            "Bridge rejected CMD_UPDATE_ENTER_OTA: {:02x?}",
            mismatch.as_slice()
        ),
        Err(ExchangeError::Transport(err) | ExchangeError::Malformed(err)) => {
            eprintln!("CMD_UPDATE_ENTER_OTA exchange failed: {err}");
        }
    }
}

/// Next step for the OTA completion loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorAction {
    /// The loader confirmed the expected version with every page sent.
    Complete,
    /// Send one `CMD_UPDATE_ENTER_OTA`, numbered from one.
    TriggerRecovery { attempt: u8 },
    /// Keep polling.
    Continue,
    /// The update cannot succeed.
    Failed(MonitorFailure),
}

/// Why the OTA completion wait failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum MonitorFailure {
    #[error("bridge confirmed version {confirmed}, expected {expected}")]
    VersionMismatch { confirmed: u32, expected: u32 },
    #[error(
        "bridge reported Done after only {pages_sent} of {total} app pages",
        total = update::APP_PAGES_U8
    )]
    IncompletePages { pages_sent: u8 },
    #[error("bridge reports bootloader OTA error (request page {req_page}, version {req_version})")]
    Bootloader { req_page: u8, req_version: u32 },
    #[error("bridge reset to {state:?} before bootloader CONFIRM (pages_sent={pages_sent})")]
    BridgeReset {
        state: BridgeOtaState,
        pages_sent: u8,
    },
    #[error("timed out waiting for bootloader CONFIRM over BLE")]
    TimedOut,
}

/// Clock-free completion and recovery policy for an armed OTA session.
///
/// Every `elapsed` argument is monotonic time since monitoring began; all I/O and
/// sleeping belong to the caller.
#[derive(Debug)]
struct UpdateMonitor {
    expected_version: u32,
    trigger_reboot: bool,
    triggers_sent: u8,
    last_trigger: Option<Duration>,
}

impl UpdateMonitor {
    const fn new(version: ImageVersion, trigger_reboot: bool) -> Self {
        Self {
            expected_version: version.get(),
            trigger_reboot,
            triggers_sent: 0,
            last_trigger: None,
        }
    }

    /// Whether the monitoring window has closed, so no further poll may start.
    fn expired(elapsed: Duration) -> bool {
        elapsed >= BOOTLOADER_UPDATE_TIMEOUT
    }

    /// Decide what to do with a status reply received at `elapsed`.
    ///
    /// Terminal bridge states are honored even if the reply arrived after the window.
    fn observe(&mut self, status: BridgeStatus, elapsed: Duration) -> MonitorAction {
        match status.state {
            BridgeOtaState::Done if status.confirm_version != self.expected_version => {
                MonitorAction::Failed(MonitorFailure::VersionMismatch {
                    confirmed: status.confirm_version,
                    expected: self.expected_version,
                })
            }
            BridgeOtaState::Done if status.pages_sent < update::APP_PAGES_U8 => {
                MonitorAction::Failed(MonitorFailure::IncompletePages {
                    pages_sent: status.pages_sent,
                })
            }
            BridgeOtaState::Done => MonitorAction::Complete,
            BridgeOtaState::Error => MonitorAction::Failed(MonitorFailure::Bootloader {
                req_page: status.req_page,
                req_version: status.req_version,
            }),
            BridgeOtaState::Idle | BridgeOtaState::Loading => {
                MonitorAction::Failed(MonitorFailure::BridgeReset {
                    state: status.state,
                    pages_sent: status.pages_sent,
                })
            }
            BridgeOtaState::Armed | BridgeOtaState::Sending if Self::expired(elapsed) => {
                MonitorAction::Failed(MonitorFailure::TimedOut)
            }
            BridgeOtaState::Armed if status.pages_sent == 0 && self.recovery_due(elapsed) => {
                self.triggers_sent += 1;
                self.last_trigger = Some(elapsed);
                MonitorAction::TriggerRecovery {
                    attempt: self.triggers_sent,
                }
            }
            BridgeOtaState::Armed | BridgeOtaState::Sending => MonitorAction::Continue,
        }
    }

    /// Restart the trigger spacing once the trigger exchange has returned.
    const fn recovery_finished(&mut self, elapsed: Duration) {
        self.last_trigger = Some(elapsed);
    }

    fn recovery_due(&self, elapsed: Duration) -> bool {
        self.trigger_reboot
            && self.triggers_sent < ENTER_OTA_MAX_TRIGGERS
            && self
                .last_trigger
                .is_none_or(|sent| elapsed.saturating_sub(sent) >= ENTER_OTA_RETRY_INTERVAL)
    }
}

/// Names one bridge request in retry logs and errors.
#[derive(Debug, Clone, Copy)]
enum Request {
    Command(&'static str),
    Page(u8),
}

impl Request {
    /// Context attached to transport and decode failures.
    fn context(self) -> String {
        match self {
            Self::Command(name) => name.to_owned(),
            Self::Page(page) => format!("CMD_UPDATE_PAGE {page}"),
        }
    }
}

impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command(name) => f.write_str(name),
            Self::Page(page) => write!(f, "app page {page}"),
        }
    }
}

/// Why one request/reply exchange did not succeed.
#[derive(Debug)]
enum ExchangeError {
    /// No usable reply arrived; the request may be resent.
    Transport(anyhow::Error),
    /// The bridge answered with something other than the expected ACK.
    Rejected(AckMismatch),
    /// The bridge answered with an undecodable status.
    Malformed(anyhow::Error),
}

impl ExchangeError {
    fn into_report(self, request: Request) -> anyhow::Error {
        match self {
            Self::Transport(err) | Self::Malformed(err) => err.context(request.context()),
            Self::Rejected(mismatch) => {
                anyhow::anyhow!("bridge rejected {request}: {:02x?}", mismatch.as_slice())
            }
        }
    }
}

/// Send a request up to [`EXCHANGE_MAX_ATTEMPTS`] times, resending only after
/// transport failures. Protocol rejections are terminal.
fn exchange_with_retry<T>(
    request: Request,
    mut send: impl FnMut() -> Result<T, ExchangeError>,
) -> Result<T> {
    for next_attempt in 2..=EXCHANGE_MAX_ATTEMPTS {
        match send() {
            Err(ExchangeError::Transport(err)) => {
                eprintln!(
                    "Retrying {request} (attempt {next_attempt}/{EXCHANGE_MAX_ATTEMPTS}): {err}"
                );
                thread::sleep(EXCHANGE_RETRY_BACKOFF);
            }
            outcome => return outcome.map_err(|err| err.into_report(request)),
        }
    }
    send().map_err(|err| err.into_report(request))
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

/// Bounded copy of a rejected ACK, kept for diagnostics.
#[derive(Debug, PartialEq, Eq)]
struct AckMismatch(Box<[u8]>);

impl AckMismatch {
    fn from_reply(reply: &[u8]) -> Self {
        Self(reply[..reply.len().min(MAX_SHORT_APP_DATA_REPLY_LEN)].into())
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

fn exchange_ack<const N: usize>(
    session: &mut VescSession,
    payload: &[u8; N],
    expected: [u8; 2],
) -> Result<(), ExchangeError> {
    const {
        assert!(N > 0, "BLE app-data request payload must not be empty");
    }
    let expected_opcode = payload[0];
    exchange_with(session, payload, |reply| {
        classify_ack_reply(expected_opcode, expected, reply)
    })
    .map_err(ExchangeError::Transport)?
    .map_err(ExchangeError::Rejected)
}

fn exchange_page_ack(
    session: &mut VescSession,
    payload: &[u8],
    expected_page: update::PageIndex,
) -> Result<(), ExchangeError> {
    exchange_with(session, payload, |reply| {
        classify_page_ack_reply(expected_page, reply)
    })
    .map_err(ExchangeError::Transport)?
    .map_err(ExchangeError::Rejected)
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

fn exchange_status_reply(session: &mut VescSession) -> Result<BridgeStatus, ExchangeError> {
    exchange_with(session, &[CMD_UPDATE_STATUS], |reply| {
        if reply.first().copied() != Some(CMD_UPDATE_STATUS) {
            AppDataReply::Ignore
        } else {
            AppDataReply::Match(BridgeStatus::parse(reply))
        }
    })
    .map_err(ExchangeError::Transport)?
    .map_err(ExchangeError::Malformed)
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
            BridgeStatus(UpdateStatus {
                state: BridgeOtaState::Armed,
                pages_sent: 17,
                req_page: 9,
                req_version: 0x1234_5678,
                confirm_version: 0x8765_4321,
            })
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

    fn timeout(attempt: u8) -> ExchangeError {
        ExchangeError::Transport(anyhow::anyhow!("ReplyTimeout {attempt}"))
    }

    fn rejected(reply: &[u8]) -> ExchangeError {
        ExchangeError::Rejected(AckMismatch::from_reply(reply))
    }

    #[test]
    fn page_retry_succeeds_on_first_attempt() {
        let mut attempts = 0;
        exchange_with_retry(Request::Page(7), || {
            attempts += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }

    #[test]
    fn page_retry_recovers_after_two_timeouts() {
        let mut attempts = 0;
        exchange_with_retry(Request::Page(81), || {
            attempts += 1;
            if attempts < 3 {
                Err(timeout(attempts))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempts, 3);
    }

    #[test]
    fn page_retry_stops_immediately_on_rejection_ack() {
        let mut attempts = 0;
        let result: Result<()> = exchange_with_retry(Request::Page(109), || {
            attempts += 1;
            Err(rejected(&[CMD_UPDATE_PAGE, 0xff]))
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

        exchange_page_ack(
            &mut session,
            &[CMD_UPDATE_PAGE, 11],
            update::PageIndex::try_new(11).unwrap(),
        )
        .unwrap();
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
        let Err(ExchangeError::Transport(err)) = result else {
            panic!("expected a transport timeout, got {result:?}");
        };
        assert!(err.to_string().contains("ReplyTimeout"), "{err}");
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
            let request = Request::Command(command);
            let mut attempts = 0;
            exchange_with_retry(request, || {
                attempts += 1;
                if attempts < 3 {
                    Err(timeout(attempts))
                } else {
                    Ok(())
                }
            })
            .unwrap();
            assert_eq!(attempts, EXCHANGE_MAX_ATTEMPTS, "{command}");

            let mut exhausted = 0;
            let result: Result<()> = exchange_with_retry(request, || {
                exhausted += 1;
                Err(timeout(exhausted))
            });
            assert_eq!(exhausted, EXCHANGE_MAX_ATTEMPTS, "{command}");
            let msg = format!("{:#}", result.unwrap_err());
            assert!(msg.contains(command), "{msg}");
            assert!(msg.contains("ReplyTimeout 3"), "{msg}");

            let mut nack_attempts = 0;
            let result: Result<()> = exchange_with_retry(request, || {
                nack_attempts += 1;
                Err(rejected(&bad_reply))
            });
            assert_eq!(nack_attempts, 1, "{command} must not retry NACK");
            let err = result.unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("bridge rejected {command}")),
                "{err}"
            );
        }
    }

    #[test]
    fn status_retry_recovers_exhausts_and_does_not_retry_malformed_reply() {
        let request = Request::Command("CMD_UPDATE_STATUS");
        let expected = status(BridgeOtaState::Armed, 4, 0);
        let mut attempts = 0;
        let got = exchange_with_retry(request, || {
            attempts += 1;
            if attempts < 3 {
                Err(timeout(attempts))
            } else {
                Ok(expected)
            }
        })
        .unwrap();
        assert_eq!(got, expected);
        assert_eq!(attempts, EXCHANGE_MAX_ATTEMPTS);

        let mut exhausted = 0;
        let result: Result<BridgeStatus> = exchange_with_retry(request, || {
            exhausted += 1;
            Err(timeout(exhausted))
        });
        assert_eq!(exhausted, EXCHANGE_MAX_ATTEMPTS);
        let msg = format!("{:#}", result.unwrap_err());
        assert!(msg.contains("CMD_UPDATE_STATUS"), "{msg}");
        assert!(msg.contains("ReplyTimeout 3"), "{msg}");

        let mut parse_attempts = 0;
        let result = exchange_with_retry(request, || {
            parse_attempts += 1;
            BridgeStatus::parse(&[CMD_UPDATE_STATUS, 99]).map_err(ExchangeError::Malformed)
        });
        assert_eq!(parse_attempts, 1, "must not retry malformed status reply");
        assert!(format!("{:#}", result.unwrap_err()).contains("CMD_UPDATE_STATUS"));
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
        let result = exchange_status_reply(&mut session);
        assert!(
            matches!(result, Err(ExchangeError::Malformed(_))),
            "{result:?}"
        );
        session.disconnect().unwrap();
    }

    #[test]
    fn page_retry_returns_last_error_after_three_timeouts() {
        let mut attempts = 0;
        let result: Result<()> = exchange_with_retry(Request::Page(24), || {
            attempts += 1;
            Err(timeout(attempts))
        });
        assert_eq!(attempts, EXCHANGE_MAX_ATTEMPTS);
        let context = format!("{:#}", result.unwrap_err());
        assert!(context.contains("CMD_UPDATE_PAGE 24"));
        assert!(context.contains("ReplyTimeout 3"));
    }

    const VERSION: u32 = 7;

    fn status(state: BridgeOtaState, pages_sent: u8, confirm_version: u32) -> BridgeStatus {
        BridgeStatus(UpdateStatus {
            state,
            pages_sent,
            req_page: 2,
            req_version: 9,
            confirm_version,
        })
    }

    fn monitor(trigger_reboot: bool) -> UpdateMonitor {
        UpdateMonitor::new(ImageVersion::try_new(VERSION).unwrap(), trigger_reboot)
    }

    /// Feed an unanswered armed status every poll interval and record each trigger.
    fn trigger_times(monitor: &mut UpdateMonitor) -> Vec<(u8, Duration)> {
        let waiting = status(BridgeOtaState::Armed, 0, 0);
        std::iter::successors(Some(Duration::ZERO), |&at| {
            Some(at + OTA_STATUS_POLL_INTERVAL)
        })
        .take_while(|&at| !UpdateMonitor::expired(at))
        .filter_map(|at| match monitor.observe(waiting, at) {
            MonitorAction::TriggerRecovery { attempt } => Some((attempt, at)),
            MonitorAction::Continue => None,
            action => panic!("unexpected {action:?} at {at:?}"),
        })
        .collect()
    }

    #[test]
    fn monitor_completes_only_once_all_pages_are_sent() {
        assert_eq!(update::APP_PAGES_U8, 112);
        assert_eq!(
            monitor(true).observe(status(BridgeOtaState::Done, 112, VERSION), Duration::ZERO),
            MonitorAction::Complete
        );
        for pages_sent in [0, 1, 111] {
            assert_eq!(
                monitor(true).observe(
                    status(BridgeOtaState::Done, pages_sent, VERSION),
                    Duration::ZERO
                ),
                MonitorAction::Failed(MonitorFailure::IncompletePages { pages_sent })
            );
        }
        assert_eq!(
            MonitorFailure::IncompletePages { pages_sent: 111 }.to_string(),
            "bridge reported Done after only 111 of 112 app pages"
        );
    }

    #[test]
    fn monitor_rejects_done_with_another_version() {
        let action = monitor(true).observe(
            status(BridgeOtaState::Done, 112, VERSION + 1),
            Duration::ZERO,
        );
        let MonitorAction::Failed(failure) = action else {
            panic!("expected failure, got {action:?}");
        };
        assert_eq!(
            failure.to_string(),
            "bridge confirmed version 8, expected 7"
        );
    }

    #[test]
    fn monitor_sends_six_recovery_triggers_at_fixed_spacing() {
        let expected: Vec<_> = (1..=6u8)
            .map(|attempt| (attempt, ENTER_OTA_RETRY_INTERVAL * u32::from(attempt - 1)))
            .collect();
        assert_eq!(trigger_times(&mut monitor(true)), expected);
    }

    #[test]
    fn monitor_spaces_triggers_from_the_end_of_the_previous_exchange() {
        let waiting = status(BridgeOtaState::Armed, 0, 0);
        let mut monitor = monitor(true);
        assert_eq!(
            monitor.observe(waiting, Duration::ZERO),
            MonitorAction::TriggerRecovery { attempt: 1 }
        );
        monitor.recovery_finished(Duration::from_secs(3));
        assert_eq!(
            monitor.observe(waiting, Duration::from_millis(4_499)),
            MonitorAction::Continue
        );
        assert_eq!(
            monitor.observe(waiting, Duration::from_millis(4_500)),
            MonitorAction::TriggerRecovery { attempt: 2 }
        );
    }

    #[test]
    fn monitor_triggers_only_before_the_loader_requests_pages() {
        for busy in [
            status(BridgeOtaState::Armed, 1, 0),
            status(BridgeOtaState::Sending, 0, 0),
            status(BridgeOtaState::Sending, 112, 0),
        ] {
            assert_eq!(
                monitor(true).observe(busy, Duration::ZERO),
                MonitorAction::Continue
            );
        }
    }

    #[test]
    fn monitor_never_triggers_in_no_trigger_mode() {
        assert_eq!(trigger_times(&mut monitor(false)), []);
    }

    #[test]
    fn monitor_times_out_after_the_update_window() {
        let window = Duration::from_secs(45);
        let before = window - Duration::from_millis(1);
        assert!(!UpdateMonitor::expired(before));
        assert!(UpdateMonitor::expired(window));
        for pending in [
            status(BridgeOtaState::Armed, 0, 0),
            status(BridgeOtaState::Sending, 50, 0),
        ] {
            assert_eq!(
                monitor(false).observe(pending, before),
                MonitorAction::Continue
            );
            assert_eq!(
                monitor(true).observe(pending, window),
                MonitorAction::Failed(MonitorFailure::TimedOut)
            );
        }
        // A confirmation already in flight when the window closes still counts.
        assert_eq!(
            monitor(true).observe(status(BridgeOtaState::Done, 112, VERSION), window),
            MonitorAction::Complete
        );
    }

    #[test]
    fn monitor_fails_on_error_and_reset_states() {
        let cases = [
            (
                BridgeOtaState::Error,
                "bridge reports bootloader OTA error (request page 2, version 9)",
            ),
            (
                BridgeOtaState::Idle,
                "bridge reset to Idle before bootloader CONFIRM (pages_sent=5)",
            ),
            (
                BridgeOtaState::Loading,
                "bridge reset to Loading before bootloader CONFIRM (pages_sent=5)",
            ),
        ];
        for (state, message) in cases {
            let action = monitor(true).observe(status(state, 5, 0), Duration::ZERO);
            let MonitorAction::Failed(failure) = action else {
                panic!("expected failure for {state:?}, got {action:?}");
            };
            assert_eq!(failure.to_string(), message);
        }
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
