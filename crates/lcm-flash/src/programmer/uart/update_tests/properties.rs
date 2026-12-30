use super::*;
use proptest::prelude::*;

fn image_for_version(version: u32) -> (update::ImageVersion, [u8; update::APP_SLOT_SIZE]) {
    let mut body = vec![0xff; VECTORS_LEN + 16];
    body[..4].copy_from_slice(&INITIAL_MSP.to_le_bytes());
    body[4..8].copy_from_slice(
        &(update::APP_BASE + u32::try_from(VECTORS_LEN + 8 + 1).unwrap()).to_le_bytes(),
    );
    body[VECTORS_LEN..VECTORS_LEN + 8].copy_from_slice(update::APP_MARKER);
    body[VECTORS_LEN + 8..VECTORS_LEN + 10].copy_from_slice(&[0xfe, 0xe7]);
    let v = update::ImageVersion::try_new(version).unwrap();
    let image = update::package_app(v, &body).unwrap();
    (v, image)
}

struct NoisyLoopback {
    prefix: VecDeque<u8>,
    timeout_after_prefix: bool,
    retransmits_left: usize,
    pending_retry_gap: bool,
    inner: Loopback,
    override_confirm_version: Option<u32>,
}

impl NoisyLoopback {
    fn queue_current_request(&mut self) {
        let mut frame = [0; update::REQUEST_LEN];
        self.inner.transfer.request_into(&mut frame);
        if let Some(wrong) = self.override_confirm_version
            && frame[8] == update::DONE_PAGE_INDEX
        {
            frame[9..13].copy_from_slice(&wrong.to_le_bytes());
            assert!(vesc_protocol::seal_short_frame(&mut frame));
        }
        self.inner.request.extend(frame);
    }
}

impl Read for NoisyLoopback {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if !self.prefix.is_empty() {
            let count = out.len().min(self.prefix.len());
            for byte in &mut out[..count] {
                *byte = self.prefix.pop_front().unwrap();
            }
            return Ok(count);
        }
        if self.timeout_after_prefix {
            self.timeout_after_prefix = false;
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        if self.pending_retry_gap {
            self.pending_retry_gap = false;
            self.queue_current_request();
        } else if self.inner.request.is_empty() && self.inner.request_active {
            // Simulate bootloader retransmitting after noise swallows a request,
            // preceded by WouldBlock so transfer() resets the decoder.
            if self.retransmits_left == 0 {
                return Err(std::io::Error::other(
                    "mock bootloader stalled without response",
                ));
            }
            self.retransmits_left -= 1;
            self.pending_retry_gap = true;
            return Err(std::io::ErrorKind::WouldBlock.into());
        } else if self.inner.request.is_empty() && !self.inner.request_active {
            self.inner.request_active = true;
            self.inner.request_count.fetch_add(1, Ordering::Relaxed);
            self.queue_current_request();
        }
        self.inner.read(out)
    }
}

impl Write for NoisyLoopback {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.inner.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn noise_byte() -> impl Strategy<Value = u8> {
    prop_oneof![
        2 => prop::sample::select(vec![0x02u8, 0x03, 0x00, 0x0b, 0x24, 0xf5, 0xff]),
        1 => any::<u8>(),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn uart_transfer_succeeds_with_arbitrary_noise_and_timeout(
        version in 1u32..=u32::MAX,
        noise in proptest::collection::vec(noise_byte(), 0..=48),
        inject_timeout in any::<bool>(),
    ) {
        let (_v, image) = image_for_version(version);
        let request_count = Arc::new(AtomicUsize::new(0));
        let port = NoisyLoopback {
            prefix: VecDeque::from(noise),
            timeout_after_prefix: inject_timeout,
            retransmits_left: 2,
            pending_retry_gap: false,
            override_confirm_version: None,
            inner: Loopback {
                transfer: Installer::new(None),
                flash: Flash([0xff; update::APP_SLOT_SIZE]),
                request: VecDeque::new(),
                response: Vec::new(),
                request_count: Arc::clone(&request_count),
                request_active: false,
            },
        };
        transfer(port, &image, Duration::from_secs(2)).unwrap();
        prop_assert_eq!(
            request_count.load(Ordering::Relaxed),
            usize::from(update::APP_PAGES_U8) + 1
        );
    }

    #[test]
    fn uart_transfer_rejects_mismatched_confirm_version(
        version in 1u32..=u32::MAX,
        wrong_version in 1u32..=u32::MAX,
    ) {
        prop_assume!(version != wrong_version);
        let (_v, image) = image_for_version(version);
        let request_count = Arc::new(AtomicUsize::new(0));
        let port = NoisyLoopback {
            prefix: VecDeque::new(),
            timeout_after_prefix: false,
            retransmits_left: 0,
            pending_retry_gap: false,
            override_confirm_version: Some(wrong_version),
            inner: Loopback {
                transfer: Installer::new(None),
                flash: Flash([0xff; update::APP_SLOT_SIZE]),
                request: VecDeque::new(),
                response: Vec::new(),
                request_count: Arc::clone(&request_count),
                request_active: false,
            },
        };
        let err = transfer(port, &image, Duration::from_secs(2))
            .unwrap_err()
            .to_string();
        prop_assert!(err.contains(&wrong_version.to_string()), "err={err}");
        prop_assert!(err.contains(&version.to_string()), "err={err}");
    }
}
