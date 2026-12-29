//! Direct 115200-baud UART and `unix:` socket updater for the LCM recovery loader.

use anyhow::{Context, Result, bail, ensure};
use lcm_protocol::recovery::{
    CONFIRM_LEN, FRAME_START, REQUEST_LEN, SendStep, Sender, Slots, VerifiedImages,
};
use lcm_protocol::stage0::{self, Stage0Sender, Stage0WireEvent};
use std::{
    io::{ErrorKind, Read, Write},
    time::{Duration, Instant},
};

const BAUD: u32 = 115_200;
const IO_TIMEOUT: Duration = Duration::from_millis(250);
const SESSION_TIMEOUT: Duration = Duration::from_secs(90);
const STAGE0_SESSION_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) fn transfer(
    mut port: impl Read + Write,
    images: &Slots,
    timeout: Duration,
) -> Result<()> {
    let verified = VerifiedImages::verify(images)?;
    let deadline = Instant::now() + timeout;
    let mut window = [0u8; CONFIRM_LEN];
    let mut sender = Sender::default();

    while Instant::now() < deadline {
        // A payload byte (e.g. version 2) can look like a start delimiter.
        // Keep overlapping candidates until a complete 48-byte CONFIRM or
        // trailing 16-byte poll passes validation.
        window.rotate_left(1);
        match port.read_exact(&mut window[CONFIRM_LEN - 1..]) {
            Ok(()) => {}
            Err(err)
                if err.kind() == ErrorKind::TimedOut || err.kind() == ErrorKind::WouldBlock =>
            {
                window.fill(0);
                continue;
            }
            Err(err) => return Err(err).context("failed reading loader request"),
        }
        if window[0] == FRAME_START && sender.confirm_verified(&verified, &window) {
            return Ok(());
        }
        let poll: &[u8; REQUEST_LEN] = window[CONFIRM_LEN - REQUEST_LEN..].try_into().unwrap();
        if poll[0] != FRAME_START {
            continue;
        }
        match sender.respond_verified(&verified, poll)? {
            SendStep::Ignore => {}
            SendStep::Write(frame) => {
                window.fill(0);
                port.write_all(&frame)
                    .context("failed writing loader response")?;
                port.flush().context("failed flushing loader response")?;
            }
        }
    }
    bail!("no installation confirmation before timeout")
}

/// Serve recovery pages over a serial port or `unix:` emulator socket.
///
/// # Errors
///
/// Returns an error if an image fails verification, the port or socket cannot
/// be opened, the loader rejects the update, or confirmation times out.
pub fn update(port: &str, images: &Slots) -> Result<()> {
    #[cfg(unix)]
    if let Some(path) = port.strip_prefix("unix:") {
        ensure!(!path.is_empty(), "unix socket path must not be empty");
        let socket = std::os::unix::net::UnixStream::connect(path)
            .with_context(|| format!("failed to connect to unix socket {path}"))?;
        socket
            .set_read_timeout(Some(IO_TIMEOUT))
            .context("failed to set unix socket read timeout")?;
        socket
            .set_write_timeout(Some(IO_TIMEOUT))
            .context("failed to set unix socket write timeout")?;
        return transfer(socket, images, SESSION_TIMEOUT);
    }

    #[cfg(not(unix))]
    if port.starts_with("unix:") {
        bail!("unix socket transport is unavailable on this platform");
    }

    let serial = serialport::new(port, BAUD)
        .timeout(IO_TIMEOUT)
        .open()
        .with_context(|| format!("failed to open serial port {port}"))?;
    transfer(serial, images, SESSION_TIMEOUT)
}

/// Transfer a validated Rev 3 app slot over the Stage 0 UART request stream.
pub fn transfer_stage0(
    mut port: impl Read + Write,
    image: &[u8; stage0::APP_SLOT_SIZE],
    timeout: Duration,
) -> Result<()> {
    let version = stage0::verify_app(image).context("invalid Stage 0 application image")?;
    let sender = Stage0Sender::new(*image).context("prepare Stage 0 application sender")?;
    let deadline = Instant::now() + timeout;
    let mut window = [0u8; stage0::CONFIRM_LEN];
    let mut response = [0u8; stage0::RESPONSE_LEN];
    let mut served_pages = [false; stage0::APP_SLOT_SIZE / hk32f030m::PAGE_SIZE];
    while Instant::now() < deadline {
        window.rotate_left(1);
        match port.read_exact(&mut window[stage0::CONFIRM_LEN - 1..]) {
            Ok(()) => {}
            Err(err)
                if err.kind() == ErrorKind::TimedOut || err.kind() == ErrorKind::WouldBlock =>
            {
                window.fill(0);
                continue;
            }
            Err(err) => return Err(err).context("failed reading Stage 0 request"),
        }
        let request: &[u8; stage0::REQUEST_LEN] = &window;
        if request[0] != 2 || request[1] != 11 {
            continue;
        }
        let Some(payload) = vesc_protocol::parse_short_frame(request) else {
            continue;
        };
        let Some(event) = stage0::decode_request_payload(payload) else {
            continue;
        };
        match event {
            Stage0WireEvent::Confirm { version: confirmed } => {
                if !served_pages.iter().all(|&sent| sent) {
                    window.fill(0);
                    continue;
                }
                ensure!(
                    confirmed == version,
                    "Stage 0 confirmed version {}, expected {}",
                    confirmed.get(),
                    version.get()
                );
                return Ok(());
            }
            Stage0WireEvent::Request { page, .. } => {
                if sender.respond(request, &mut response).unwrap_or(false) {
                    window.fill(0);
                    port.write_all(&response)
                        .context("failed writing Stage 0 page response")?;
                    port.flush()
                        .context("failed flushing Stage 0 page response")?;
                    served_pages[usize::from(page.as_u8())] = true;
                }
            }
        }
    }
    bail!("no verified Stage 0 installation confirmation before timeout")
}

/// Serve Stage 0 pages over a serial port or `unix:` emulator socket.
pub fn update_stage0(port: &str, image: &[u8; stage0::APP_SLOT_SIZE]) -> Result<()> {
    #[cfg(unix)]
    if let Some(path) = port.strip_prefix("unix:") {
        ensure!(!path.is_empty(), "unix socket path must not be empty");
        let socket = std::os::unix::net::UnixStream::connect(path)
            .with_context(|| format!("failed to connect to unix socket {path}"))?;
        socket
            .set_read_timeout(Some(IO_TIMEOUT))
            .context("failed to set unix socket read timeout")?;
        socket
            .set_write_timeout(Some(IO_TIMEOUT))
            .context("failed to set unix socket write timeout")?;
        return transfer_stage0(socket, image, STAGE0_SESSION_TIMEOUT);
    }
    #[cfg(not(unix))]
    if port.starts_with("unix:") {
        bail!("unix socket transport is unavailable on this platform");
    }
    let serial = serialport::new(port, BAUD)
        .timeout(IO_TIMEOUT)
        .open()
        .with_context(|| format!("failed to open serial port {port}"))?;
    transfer_stage0(serial, image, STAGE0_SESSION_TIMEOUT)
}

#[cfg(test)]
mod stage0_tests {
    use super::*;
    use hk32f030m::{INITIAL_MSP, VECTORS_LEN};
    use lcm_protocol::stage0::{self, Stage0Step, Stage0Storage, Stage0Transfer};
    use std::collections::VecDeque;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Flash([u8; stage0::APP_SLOT_SIZE]);
    impl Stage0Storage for Flash {
        fn app_slot(&self) -> &[u8; stage0::APP_SLOT_SIZE] {
            &self.0
        }
        fn replace_page(
            &mut self,
            page: stage0::Stage0PageIndex,
            data: &[u8; hk32f030m::PAGE_SIZE],
        ) -> bool {
            let range = page.byte_range();
            self.0[range].copy_from_slice(data);
            true
        }
    }

    struct Loopback {
        transfer: Stage0Transfer,
        flash: Flash,
        request: VecDeque<u8>,
        response: Vec<u8>,
        request_count: Arc<AtomicUsize>,
        request_active: bool,
    }
    impl Loopback {
        fn next_request(&mut self) {
            self.request_active = true;
            let mut frame = [0; stage0::REQUEST_LEN];
            self.transfer.request_into(&mut frame);
            self.request.extend(frame);
            self.request_count.fetch_add(1, Ordering::Relaxed);
        }
    }
    impl Read for Loopback {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.request.is_empty() && !self.request_active {
                self.next_request();
            }
            if self.request.is_empty() {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            let count = out.len().min(self.request.len());
            for byte in &mut out[..count] {
                *byte = self.request.pop_front().unwrap();
            }
            Ok(count)
        }
    }
    impl Write for Loopback {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.response.extend_from_slice(bytes);
            if self.response.len() == stage0::RESPONSE_LEN {
                let mut frame: [u8; stage0::RESPONSE_LEN] =
                    self.response.as_slice().try_into().unwrap();
                self.response.clear();
                match self.transfer.accept_in_place(&mut self.flash, &mut frame) {
                    Stage0Step::Request(_) | Stage0Step::Installed(_) => {}
                    other => {
                        return Err(std::io::Error::other(format!(
                            "unexpected transfer step {other:?}"
                        )));
                    }
                }
                self.request.clear();
                self.request_active = false;
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn stage0_transfer_exchanges_all_pages_and_verified_confirmation() {
        let mut body = vec![0xff; VECTORS_LEN + 16];
        body[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
        body[4..8].copy_from_slice(
            &(stage0::APP_BASE + u32::try_from(VECTORS_LEN + 8 + 1).unwrap()).to_le_bytes(),
        );
        body[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(stage0::STAGE1_APP_MARKER);
        body[VECTORS_LEN + 8..VECTORS_LEN + 10].copy_from_slice(&[0xfe, 0xe7]);
        let version = stage0::ImageVersion::try_new(9).unwrap();
        let image = stage0::package_stage0_app(version, &body).unwrap();
        let request_count = Arc::new(AtomicUsize::new(0));
        let mut noise = VecDeque::new();
        // Inject a corrupt frame, a spoofed Confirm with bad CRC, AND a valid-CRC premature Confirm
        // before any pages have been served; transfer_stage0 must ignore all three.
        let mut bad_confirm = [0u8; stage0::CONFIRM_LEN];
        bad_confirm[0] = 2;
        bad_confirm[1] = 11;
        bad_confirm[2..7].copy_from_slice(&stage0::FRAME_PREFIX);
        bad_confirm[8] = stage0::DONE_PAGE_INDEX;
        bad_confirm[9..13].copy_from_slice(&version.get().to_le_bytes());
        bad_confirm[15] = 3; // CRC left zeroed (invalid)
        let mut premature_confirm = bad_confirm;
        assert!(vesc_protocol::seal_short_frame(&mut premature_confirm));
        noise.extend([0x02, 0x0b, 0xff, 0x00]);
        noise.extend(bad_confirm);
        noise.extend(premature_confirm);
        let loopback = Loopback {
            transfer: Stage0Transfer::new(None),
            flash: Flash([0xff; stage0::APP_SLOT_SIZE]),
            request: noise,
            response: Vec::new(),
            request_count: Arc::clone(&request_count),
            request_active: false,
        };
        transfer_stage0(loopback, &image, Duration::from_secs(2)).unwrap_or_else(|err| {
            panic!(
                "{err}; emitted {} requests",
                request_count.load(Ordering::Relaxed)
            )
        });
        assert_eq!(
            request_count.load(Ordering::Relaxed),
            usize::from(stage0::APP_PAGES_U8) + 1
        );
        // The Stage0Transfer emits a manifest request, all 107 body requests, then CONFIRM.
    }
}
