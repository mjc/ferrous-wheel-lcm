//! Model a delayed Refloat reply crossing the next 100 ms ADC deadline.
use super::*;
use crate::uart::{RxByte, UartPort, UartSession};

// Time unit = 1/36 us so one 115200 8N1 character is exactly 3125 units.
const US: u32 = 36;
const MS: u32 = 1_000 * US;
const CHAR: u32 = 10 * 1_000_000 * US / 115_200;

struct Wire<'a> {
    pending: &'a [u8],
    next: u32,
    now: u32,
    overruns: usize,
}

impl UartPort for Wire<'_> {
    fn try_write_byte(&mut self, _: u8) -> bool {
        // Only RX service is timed. TX finishes before the delayed response.
        true
    }

    fn poll_rx(&mut self) -> RxByte {
        if self.now < self.next || self.pending.is_empty() {
            return RxByte::Empty;
        }
        // One RDR. Two completed characters between reads lose data.
        let count = (1 + (self.now - self.next) / CHAR).min(self.pending.len() as u32);
        let byte = self.pending[0];
        self.pending = &self.pending[count as usize..];
        self.next += count * CHAR;
        if count > 1 {
            self.overruns += 1;
            RxByte::Error
        } else {
            RxByte::Byte(byte)
        }
    }
}

#[test]
fn refloat_reply_survives_adc_deadline_in_every_pixel_phase() {
    let frame = parked_frame();
    let reply = &frame[..usize::from(frame[1]) + SHORT_FRAME_OVERHEAD];
    for phase in 0..WS2812_PERIOD_MS {
        for offset in (0..CHAR).step_by(US as usize) {
            let mut wire = Wire {
                pending: reply,
                next: 4 * MS + offset,
                now: 0,
                overruns: 0,
            };
            let mut board = Mock::default();
            let mut app = App::new(&mut board);
            for _ in 0..phase {
                app.ws_div.tick();
            }
            // The 76 ms poll at 1596 ms is four ticks before ADC is due.
            let mut adc = Divider::<100>::new();
            for _ in 0..96 {
                assert!(!adc.tick());
            }
            let mut uart = UartSession::new();
            let mut buf = [0; lcm_core::MAX_FRAME];
            uart.begin(&mut wire, app.next_exchange(&mut buf), 0);
            let mut ms = 0u8;
            let mut sampled = None;
            let mut received = None;
            while ms < 8 {
                if let Some((kind, Some(len))) =
                    uart.poll_frame_shared(&mut wire, &mut buf, settings::RESPONSE_FRAME_LEN, ms)
                {
                    let rx = &buf[..usize::from(len.get())];
                    assert_eq!(rx, reply);
                    assert_eq!(
                        app.observe_frame(kind, Some(rx), &mut board),
                        AppAction::Continue
                    );
                    received = Some(ms);
                }
                if wire.now >= (u32::from(ms) + 1) * MS {
                    ms += 1;
                    if uart.idle_when_due(&mut adc).is_some() {
                        sampled = Some(ms);
                        wire.now += 3 * 32 * US;
                    }
                    let before = board.pixel_writes;
                    assert_eq!(
                        app.tick_1ms(&mut board, uart.idle_window()),
                        AppAction::Continue
                    );
                    if before != board.pixel_writes {
                        assert!(uart.is_idle());
                        wire.now += 300 * US;
                    }
                }
                wire.now += 5 * US;
            }
            assert_eq!(wire.overruns, 0, "phase={phase}, offset={offset}");
            assert!(app.telemetry.is_fresh());
            assert_eq!(sampled, Some(received.unwrap() + 1));
            assert!(board.pixel_writes > 0);
        }
    }
}

#[test]
fn pending_scan_resumes_on_timeout_even_across_clock_wrap() {
    let mut wire = Wire {
        pending: &[],
        next: 0,
        now: 0,
        overruns: 0,
    };
    let mut uart = UartSession::new();
    let mut adc = Divider::<100>::fire_first();
    let mut buf = [0; lcm_core::MAX_FRAME];
    let start = 250u8;
    uart.begin(
        &mut wire,
        Exchange::Poll(PollRequest::Telemetry(UniversalRequest::VescValues)),
        start,
    );
    assert!(uart.idle_when_due(&mut adc).is_none());
    for elapsed in 0..crate::uart::RX_TIMEOUT_MS {
        assert_eq!(
            uart.poll_frame_shared(&mut wire, &mut buf, 0, start.wrapping_add(elapsed)),
            None
        );
        assert!(uart.idle_when_due(&mut adc).is_none());
    }
    let timeout = start.wrapping_add(crate::uart::RX_TIMEOUT_MS);
    assert_eq!(
        uart.poll_frame_shared(&mut wire, &mut buf, 0, timeout),
        Some((PollKind::Telemetry, None))
    );
    assert!(uart.idle_when_due(&mut adc).is_some());
    assert!(uart.idle_when_due(&mut adc).is_none());
}

/// Feed actual short frames through the same session as the board loop.
fn receive(request: Exchange, input: &[u8]) -> Option<Vec<u8>> {
    let mut wire = Wire {
        pending: input,
        next: CHAR,
        now: 0,
        overruns: 0,
    };
    let mut uart = UartSession::new();
    let mut buf = [0; lcm_core::MAX_FRAME];
    let start = 250u8;
    uart.begin(&mut wire, request, start);
    for elapsed in 0..=crate::uart::RX_TIMEOUT_MS {
        let now = start.wrapping_add(elapsed);
        while wire.now < (u32::from(elapsed) + 1) * MS {
            if let Some((_, len)) =
                uart.poll_frame_shared(&mut wire, &mut buf, settings::RESPONSE_FRAME_LEN, now)
            {
                assert_eq!(wire.overruns, 0);
                if len.is_none() {
                    assert_eq!(elapsed, crate::uart::RX_TIMEOUT_MS);
                }
                return len.map(|n| buf[..usize::from(n.get())].to_vec());
            }
            wire.now += 5 * US;
        }
    }
    panic!("RX exceeded its original deadline");
}

#[test]
fn traffic_before_a_reply_does_not_end_the_poll() {
    let [p0, p1, p2] = refloat_protocol::LCM_POLL_HEADER;
    let refloat = frame(&[p0, p1, p2, 11, 0, 2, 0, 0, 0, 0, 2, 102, 50, 50, 20]);
    let refloat = &refloat[..20];
    let values = vesc_selective_frame(614, 780);
    let print = frame(&[vesc_protocol::comm::COMM_PRINT, b'x']);
    let [i0, i1, i2] = refloat_protocol::LCM_LIGHT_INFO_HEADER;
    let other_app = frame(&[i0, i1, i2, 1]);
    let mut bad_crc = values;
    bad_crc[22] ^= 1;
    for (poll, expected, late) in [
        (
            PollRequest::Telemetry(UniversalRequest::Refloat),
            refloat,
            &values[..],
        ),
        (
            PollRequest::Telemetry(UniversalRequest::VescValues),
            &values[..],
            refloat,
        ),
        (PollRequest::Battery, &values[..], refloat),
    ] {
        let request = Exchange::Poll(poll);
        for noise in [&print[..7], &other_app[..9], &bad_crc, &bad_crc[..24], late] {
            let stream = [noise, expected].concat();
            assert_eq!(
                receive(request, &stream).as_deref(),
                Some(expected),
                "{poll:?}, {noise:?}"
            );
            assert_eq!(receive(request, noise), None);
        }
    }
}

#[test]
fn removing_refloat_does_not_raise_the_alarm_while_native_vesc_replies() {
    use crate::uart::UartRequest;
    let mut board = Mock::default();
    let mut app = App::new(&mut board);
    let mut buf = [0; lcm_core::MAX_FRAME];
    let parked = parked_frame();
    let values = vesc_selective_frame(614, 780);
    let print = frame(&[vesc_protocol::comm::COMM_PRINT, b'x']);
    let mut native_polls = 0;
    for slot in 0..128 {
        let request = app.next_exchange(&mut buf);
        let reply = match request {
            Exchange::Poll(PollRequest::Telemetry(UniversalRequest::VescValues)) => {
                native_polls += 1;
                &values[..]
            }
            Exchange::Poll(PollRequest::Telemetry(_)) if slot == 0 => {
                &parked[..usize::from(parked[1]) + SHORT_FRAME_OVERHEAD]
            }
            Exchange::Poll(PollRequest::Battery) => &values[..],
            _ => &[],
        };
        let input = [&print[..7], reply].concat();
        let received = receive(request, &input);
        assert_eq!(
            app.observe_frame(request.kind(), received.as_deref(), &mut board),
            AppAction::Continue
        );
        assert!(!app.telemetry.comm_timeout_fault(), "alarm on poll {slot}");
        if slot == 0 {
            assert!(app.telemetry.is_fresh());
        }
    }
    assert!(native_polls > 100);
    assert_eq!(app.telemetry.current().unwrap().source, Source::Vesc);
}

#[test]
fn control_frames_still_reach_the_app_during_a_native_poll() {
    let mut settings_frame = [0; settings::REQUEST_FRAME_LEN];
    assert!(settings::encode_request_into(
        settings::SettingsRequest {
            seq: 4,
            action: settings::SettingsAction::Get,
        },
        &mut settings_frame
    ));
    let shutdown = frame(&[36, 202, 0, 1]);
    let request = Exchange::Poll(PollRequest::Telemetry(UniversalRequest::VescValues));
    for command in [&settings_frame[..], &ENTER_OTA_FRAME, &shutdown[..9]] {
        assert_eq!(receive(request, command).as_deref(), Some(command));
    }
}
