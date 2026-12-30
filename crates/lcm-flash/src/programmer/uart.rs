//! Direct 115200-baud UART and `unix:` socket updater for the LCM recovery loader.

use anyhow::{Context, Result, bail, ensure};
use lcm_protocol::update::{self, Message, Sender};
use std::{
    io::{ErrorKind, Read, Write},
    time::{Duration, Instant},
};
use vesc_protocol::ShortFrameDecoder;

const BAUD: u32 = 115_200;
const IO_TIMEOUT: Duration = Duration::from_millis(250);
const SESSION_TIMEOUT: Duration = Duration::from_secs(120);

/// Transfer a validated Rev 3 app slot over the bootloader UART request stream.
pub fn transfer(
    mut port: impl Read + Write,
    image: &[u8; update::APP_SLOT_SIZE],
    timeout: Duration,
) -> Result<()> {
    let version = update::verify_app(image).context("invalid application image")?;
    let sender = Sender::new(*image).context("prepare application sender")?;
    let deadline = Instant::now() + timeout;
    let mut decoder = ShortFrameDecoder::<{ update::CONFIRM_LEN }>::new();
    let mut byte = [0u8; 1];
    let mut response = [0u8; update::RESPONSE_LEN];
    let mut served_pages = [false; update::APP_SLOT_SIZE / hk32f030m::PAGE_SIZE];
    while Instant::now() < deadline {
        match port.read_exact(&mut byte) {
            Ok(()) => {}
            Err(err)
                if err.kind() == ErrorKind::TimedOut || err.kind() == ErrorKind::WouldBlock =>
            {
                decoder.reset();
                continue;
            }
            Err(err) => return Err(err).context("failed reading bootloader request"),
        }
        let frame = match decoder.push(byte[0]) {
            Ok(Some(frame)) => frame,
            Ok(None) | Err(_) => continue,
        };
        let Some(payload) = vesc_protocol::parse_short_frame(frame) else {
            continue;
        };
        let Some(event) = update::decode_request_payload(payload) else {
            continue;
        };
        match event {
            Message::Confirm { version: confirmed } => {
                if !served_pages.iter().all(|&sent| sent) {
                    continue;
                }
                ensure!(
                    confirmed == version,
                    "bootloader confirmed version {}, expected {}",
                    confirmed.get(),
                    version.get()
                );
                return Ok(());
            }
            Message::Request { page, .. } => {
                let Ok(request) = <&[u8; update::REQUEST_LEN]>::try_from(frame) else {
                    continue;
                };
                if sender.respond(request, &mut response).unwrap_or(false) {
                    port.write_all(&response)
                        .context("failed writing app page response")?;
                    port.flush().context("failed flushing app page response")?;
                    served_pages[usize::from(page.as_u8())] = true;
                }
            }
        }
    }
    bail!("no verified app installation confirmation before timeout")
}

/// Serve app pages over a serial port or `unix:` emulator socket.
pub fn update(port: &str, image: &[u8; update::APP_SLOT_SIZE]) -> Result<()> {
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
        return transfer(socket, image, SESSION_TIMEOUT);
    }
    #[cfg(not(unix))]
    if port.starts_with("unix:") {
        bail!("unix socket transport is unavailable on this platform");
    }
    let serial = serialport::new(port, BAUD)
        .timeout(IO_TIMEOUT)
        .open()
        .with_context(|| format!("failed to open serial port {port}"))?;
    transfer(serial, image, SESSION_TIMEOUT)
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use hk32f030m::{INITIAL_MSP, VECTORS_LEN};
    use lcm_protocol::update::{self, InstallStep, Installer, Storage};
    use std::collections::VecDeque;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Flash([u8; update::APP_SLOT_SIZE]);
    impl Storage for Flash {
        fn app_slot(&self) -> &[u8; update::APP_SLOT_SIZE] {
            &self.0
        }
        fn replace_page(
            &mut self,
            page: update::PageIndex,
            data: &[u8; hk32f030m::PAGE_SIZE],
        ) -> bool {
            let range = page.byte_range();
            self.0[range].copy_from_slice(data);
            true
        }
    }

    struct Loopback {
        transfer: Installer,
        flash: Flash,
        request: VecDeque<u8>,
        response: Vec<u8>,
        request_count: Arc<AtomicUsize>,
        request_active: bool,
    }
    impl Loopback {
        fn next_request(&mut self) {
            self.request_active = true;
            let mut frame = [0; update::REQUEST_LEN];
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
            if self.response.len() == update::RESPONSE_LEN {
                let mut frame: [u8; update::RESPONSE_LEN] =
                    self.response.as_slice().try_into().unwrap();
                self.response.clear();
                match self.transfer.accept_in_place(&mut self.flash, &mut frame) {
                    InstallStep::Request(_) | InstallStep::Installed(_) => {}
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

    fn test_image() -> (update::ImageVersion, [u8; update::APP_SLOT_SIZE]) {
        let mut body = vec![0xff; VECTORS_LEN + 16];
        body[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
        body[4..8].copy_from_slice(
            &(update::APP_BASE + u32::try_from(VECTORS_LEN + 8 + 1).unwrap()).to_le_bytes(),
        );
        body[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(update::APP_MARKER);
        body[VECTORS_LEN + 8..VECTORS_LEN + 10].copy_from_slice(&[0xfe, 0xe7]);
        let version = update::ImageVersion::try_new(9).unwrap();
        let image = update::package_app(version, &body).unwrap();
        (version, image)
    }

    #[test]
    fn update_transfer_exchanges_all_pages_and_verified_confirmation() {
        let (version, image) = test_image();
        let request_count = Arc::new(AtomicUsize::new(0));
        let mut noise = VecDeque::new();
        // Inject a corrupt frame, a spoofed Confirm with bad CRC, AND a valid-CRC premature Confirm
        // before any pages have been served; transfer must ignore all three.
        let mut bad_confirm = [0u8; update::CONFIRM_LEN];
        bad_confirm[0] = 2;
        bad_confirm[1] = 11;
        bad_confirm[2..7].copy_from_slice(&update::FRAME_PREFIX);
        bad_confirm[8] = update::DONE_PAGE_INDEX;
        bad_confirm[9..13].copy_from_slice(&version.get().to_le_bytes());
        bad_confirm[15] = 3; // CRC left zeroed (invalid)
        let mut premature_confirm = bad_confirm;
        assert!(vesc_protocol::seal_short_frame(&mut premature_confirm));
        noise.extend([0x02, 0x0b, 0xff, 0x00]);
        noise.extend(bad_confirm);
        noise.extend(premature_confirm);
        let loopback = Loopback {
            transfer: Installer::new(None),
            flash: Flash([0xff; update::APP_SLOT_SIZE]),
            request: noise,
            response: Vec::new(),
            request_count: Arc::clone(&request_count),
            request_active: false,
        };
        transfer(loopback, &image, Duration::from_secs(2)).unwrap_or_else(|err| {
            panic!(
                "{err}; emitted {} requests",
                request_count.load(Ordering::Relaxed)
            )
        });
        assert_eq!(
            request_count.load(Ordering::Relaxed),
            usize::from(update::APP_PAGES_U8) + 1
        );
        // The Installer emits a manifest request, all 107 body requests, then CONFIRM.
    }

    #[test]
    fn update_transfer_resyncs_after_embedded_start_bytes_and_timeout() {
        struct TimeoutBeforeLoopback {
            prefix: VecDeque<u8>,
            sent_timeout: bool,
            inner: Loopback,
        }
        impl Read for TimeoutBeforeLoopback {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if !self.prefix.is_empty() {
                    let count = out.len().min(self.prefix.len());
                    for byte in &mut out[..count] {
                        *byte = self.prefix.pop_front().unwrap();
                    }
                    return Ok(count);
                }
                if !self.sent_timeout {
                    self.sent_timeout = true;
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                self.inner.read(out)
            }
        }
        impl Write for TimeoutBeforeLoopback {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.inner.write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.inner.flush()
            }
        }

        let (_version, image) = test_image();
        let request_count = Arc::new(AtomicUsize::new(0));
        let mut noise = VecDeque::new();
        // Invalid lengths (0, > CONFIRM_LEN) immediately reset the decoder.
        noise.extend([0x02, 0x00, 0x02, 0x0c, 0x02, 0xff]);
        // Valid-length frame missing its 0x03 delimiter: the next request's leading 0x02
        // triggers InvalidFrame while retaining used = 1 so the request is decoded intact.
        noise.extend([0x02, 0x05, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x11, 0x22]);
        let port = TimeoutBeforeLoopback {
            // Partial frame interrupted by WouldBlock must be discarded by decoder.reset().
            prefix: VecDeque::from([0x02, 0x0b, 0x24, 0xf5]),
            sent_timeout: false,
            inner: Loopback {
                transfer: Installer::new(None),
                flash: Flash([0xff; update::APP_SLOT_SIZE]),
                request: noise,
                response: Vec::new(),
                request_count: Arc::clone(&request_count),
                request_active: false,
            },
        };
        transfer(port, &image, Duration::from_secs(2)).unwrap_or_else(|err| {
            panic!(
                "{err}; emitted {} requests",
                request_count.load(Ordering::Relaxed)
            )
        });
        assert_eq!(
            request_count.load(Ordering::Relaxed),
            usize::from(update::APP_PAGES_U8) + 1
        );
    }

    #[cfg(not(target_arch = "arm"))]
    mod properties;
}
