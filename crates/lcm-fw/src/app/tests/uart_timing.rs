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
fn due_pixels_and_debounced_save_share_the_first_idle_window() {
    let mut board = Mock::default();
    let mut app = App::new(&mut board);
    app.store.mark_dirty();
    app.store
        .tick_debounce_20ms(super::super::eeprom_prefs::EEPROM_DEBOUNCE_20MS);
    for _ in 0..10 {
        assert_eq!(app.tick_1ms(&mut board, None), AppAction::Continue);
    }
    assert!(board.writes.is_empty());
    assert_eq!(board.pixel_writes, 0);
    let mut uart = UartSession::<PollKind>::new();
    assert_eq!(
        app.tick_1ms(&mut board, uart.idle_window()),
        AppAction::Continue
    );
    assert_eq!(board.pixel_writes, 1);
    assert_eq!(board.writes.len(), 2);
    assert!(!app.store.is_dirty());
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
    uart.start(
        &mut wire,
        &VALUES_SETUP_SELECTIVE_REQUEST_FRAME,
        PollKind::Telemetry,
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
