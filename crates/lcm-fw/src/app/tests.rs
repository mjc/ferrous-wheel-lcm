extern crate std;

use super::eeprom_prefs::MAX_WRITE_ATTEMPTS;
use super::lighting::scale_percent;
use super::trackers::IMU_STALE_MISSES;
use super::*;
use core::num::NonZeroU8;
use lcm_core::anim::{Animator, Effect};
use lcm_core::battery::BatteryEstimator;
use lcm_core::prefs::{AnimSlot, PREFS_BYTES};
use lcm_core::{Board, Display, FootpadState, Percent, Source, Telemetry};
use std::vec::Vec;
use vesc_protocol::seal_short_frame;
#[derive(Default)]
struct Mock {
    reply: Option<[u8; 24]>,
    pets: u32,
    buzz: bool,
    buzz_seen: bool,
    led: bool,
    delay: u32,
    lights: Headlight,
    pixels: [[u8; 3]; 10],
    button: bool,
    storage: Option<[u8; hk32f030m::EEPROM_SIZE]>,
    writes: Vec<usize>,
    fail_write: Option<usize>,
    fail_eeprom_writes: bool,
}
impl Platform for Mock {
    fn pet_watchdog(&mut self) {
        self.pets += 1;
    }
    fn exchange_uart_frame(&mut self, _tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        let frame = self.reply?;
        let len = usize::from(frame[1]) + 5;
        rx[..len].copy_from_slice(&frame[..len]);
        Some(len)
    }
    fn set_headlights(&mut self, h: Headlight) {
        self.lights = h;
    }
    fn set_buzzer(&mut self, v: bool) {
        self.buzz = v;
        self.buzz_seen |= v;
    }
    fn set_status_led(&mut self, v: bool) {
        self.led = v;
    }
    fn delay_ms(&mut self, ms: u32) {
        self.delay += ms;
    }
    fn show_pixels(&mut self, p: &[[u8; 3]; 10]) {
        self.pixels = *p;
    }
    type WriteError = ();

    fn read_eeprom<const N: usize>(&mut self, region: EepromRegion<N>) -> Option<[u8; N]> {
        self.storage.as_ref()?[region.range()].try_into().ok()
    }

    fn write_eeprom<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        data: &[u8; N],
    ) -> Result<(), Self::WriteError> {
        self.writes.push(region.range().start);
        if self.fail_eeprom_writes || self.fail_write == Some(self.writes.len()) {
            return Err(());
        }
        self.storage.get_or_insert([0xff; hk32f030m::EEPROM_SIZE])[region.range()]
            .copy_from_slice(data);
        Ok(())
    }
    fn button_pressed(&self) -> bool {
        self.button
    }
    fn enter_ota(&mut self) {}
    fn power_off(&mut self) -> ! {
        loop {
            core::hint::spin_loop();
        }
    }
}
fn frame(payload: &[u8]) -> [u8; 24] {
    let mut out = [0; 24];
    let len = payload.len() + 5;
    out[0] = vesc_protocol::SHORT_FRAME_START;
    out[1] = u8::try_from(payload.len()).unwrap_or(0);
    out[2..2 + payload.len()].copy_from_slice(payload);
    out[len - 1] = vesc_protocol::SHORT_FRAME_END;
    assert!(seal_short_frame(&mut out[..len]));
    out
}
fn refloat_frame(
    state: lcm_core::RefloatState,
    pads: FootpadState,
    duty_or_pitch: i8,
    decivolts: u16,
    brightness: Option<LcmBrightness>,
    relay: &[u8],
) -> [u8; 24] {
    let mut payload = [0u8; 19];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    let flags = (state.as_u8() & 0x0f) | ((pads.id() & 0x03) << 4);
    payload[3] = flags;
    payload[4] = 0; // fault
    payload[5] = duty_or_pitch.to_le_bytes()[0];
    // erpm=0 (6..8), input_amps=0 (8..10), voltage_be (10..12)
    let v = i16::try_from(decivolts).unwrap().to_be_bytes();
    payload[10] = v[0];
    payload[11] = v[1];
    let mut len = 12;
    if let Some(b) = brightness {
        payload[len] = b.riding().get();
        payload[len + 1] = b.idle().get();
        payload[len + 2] = b.status().get();
        len += 3;
    } else if !relay.is_empty() {
        payload[len] = 100;
        payload[len + 1] = 100;
        payload[len + 2] = 20;
        len += 3;
    }
    payload[len..len + relay.len()].copy_from_slice(relay);
    len += relay.len();
    frame(&payload[..len])
}
fn parked_frame() -> [u8; 24] {
    refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        600,
        None,
        &[],
    )
}
fn riding_frame(duty: i8) -> [u8; 24] {
    refloat_frame(
        lcm_core::RefloatState::Running,
        FootpadState::None,
        duty,
        600,
        None,
        &[],
    )
}
fn safe_telemetry() -> Telemetry {
    use lcm_core::{Decivolts, FootpadState, RefloatState, Source};
    Telemetry {
        source: Source::Refloat {
            state: RefloatState::FaultStartup,
            handtest: false,
            brightness: None,
        },
        motion: Motion::Parked { pitch: 0 },
        pads: FootpadState::None,
        fault: None,
        erpm: 0,
        input_centiamps: 0,
        decivolts: Decivolts::try_new(600).unwrap(),
    }
}
fn click_sequence(app: &mut App<lcm_core::PintV, false>, p: &mut Mock, count: usize) {
    let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
    for click in 0..count {
        p.button = true;
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = false;
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
        if click + 1 < count {
            for _ in 0..crate::input::INTER_CLICK_TICKS - 1 {
                let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
            }
        }
    }
    for _ in 0..crate::input::INTER_CLICK_TICKS {
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
    }
}
#[test]
fn starts_and_pets_watchdog_and_delays_loop() {
    let mut p = Mock::default();
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert_eq!(p.pets, 1);
    assert_eq!(p.delay, crate::power::IDLE_TICK_MS);
}

mod controls;
mod lighting;
mod power;
mod scenes;
mod storage;
