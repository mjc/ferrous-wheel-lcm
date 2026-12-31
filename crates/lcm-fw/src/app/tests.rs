extern crate std;

use super::eeprom_prefs::MAX_WRITE_ATTEMPTS;
use super::lighting::scale_pct_to_u8 as scale_percent;
use super::trackers::IMU_STALE_MISSES;
use super::*;
use crate::menu::SettingSlot;
use crate::tests::strategies::{arb_brightness, arb_footpad, arb_refloat_state};
use core::num::NonZeroU8;
use lcm_core::anim::{Animator, BAR_PIXELS, Effect};
use lcm_core::prefs::{AnimSlot, PREFS_BYTES};
use lcm_core::{Display, FootpadState, LcmBrightness, Percent, Source, Telemetry};
use proptest::prelude::*;
use refloat_protocol::{
    LcmExtension, LcmFlags, LcmPollReply, LcmSample, Relay, encode_lcm_poll_reply_frame_into,
};
use std::vec::Vec;
use vesc_protocol::{SHORT_FRAME_OVERHEAD, seal_short_frame};
fn status_bar_with_options(
    percent: Percent,
    t: &Telemetry,
    bar_intensity: u8,
    duty_alarm_pct: u8,
    pad_color_rgb: Option<[u8; 3]>,
    slow_ride_battery: bool,
    pixels: &mut [[u8; 3]; BAR_PIXELS],
) {
    if let Some(duty) = Display::high_duty_override(t.motion, duty_alarm_pct) {
        Display::paint_duty_bar(duty, duty_alarm_pct, bar_intensity, pixels);
        return;
    }
    if !t.pads.is_clear()
        && let Some(scale) = Display::footpad_fade_scale(t.motion, t.erpm)
        && Display::paint_footpad_bar(t, scale, bar_intensity, pad_color_rgb, pixels)
    {
        return;
    }
    Display::paint_battery_bar(percent, t, bar_intensity, slow_ride_battery, pixels);
}

#[derive(Default)]
struct Mock {
    reply: Option<[u8; 24]>,
    /// Optional `cmd 51` `battery_level` permille (`0..=1000`) returned when the
    /// app sends `VALUES_SETUP_SELECTIVE_REQUEST_FRAME`.
    battery_permille: Option<u16>,
    pets: u32,
    buzz: bool,
    buzz_seen: bool,
    led: bool,
    delay: u32,
    lights: Headlight,
    pixels: [[u8; 3]; 10],
    pixel_writes: u32,
    button: bool,
    storage: Option<[u8; hk32f030m::EEPROM_SIZE]>,
    writes: Vec<usize>,
    byte_ops: Vec<(usize, u8)>,
    fail_write: Option<usize>,
    fail_eeprom_writes: bool,
}
impl Platform for Mock {
    fn pet_watchdog(&mut self) {
        self.pets += 1;
    }
    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        if tx == lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME
            && let Some(permille) = self.battery_permille
        {
            let reply = vesc_selective_frame(600, permille);
            rx[..reply.len()].copy_from_slice(&reply);
            return Some(reply.len());
        }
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
        self.pixel_writes += 1;
    }
    type WriteError = ();

    fn read_eeprom_into<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        dst: &mut [u8; N],
    ) -> bool {
        let Some(storage) = self.storage.as_ref() else {
            return false;
        };
        dst.copy_from_slice(&storage[region.range()]);
        true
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
        let storage = self.storage.get_or_insert([0xff; hk32f030m::EEPROM_SIZE]);
        for (address, &value) in region.range().zip(data) {
            if storage[address] != value {
                // Match the HAL's observable erase then byte-program boundaries.
                self.byte_ops.push((address, 0xff));
                storage[address] = 0xff;
                self.byte_ops.push((address, value));
                storage[address] = value;
            }
        }
        Ok(())
    }
    fn write_eeprom_record(
        &mut self,
        region: EepromRegion<{ lcm_core::prefs::PREFS_BYTES }>,
        data: &[u8; lcm_core::prefs::PREFS_BYTES],
    ) -> Result<(), Self::WriteError> {
        let start = region.range().start;
        self.writes.push(start);
        if self.fail_eeprom_writes || self.fail_write == Some(self.writes.len()) {
            return Err(());
        }

        let storage = self.storage.get_or_insert([0xff; hk32f030m::EEPROM_SIZE]);
        let current = &storage[region.range()];
        let body_changed = current[1..] != data[1..];
        let header = start;
        if body_changed && storage[header] == data[0] {
            self.byte_ops.push((header, 0xff));
            storage[header] = 0xff;
            self.byte_ops.push((header, !data[0]));
            storage[header] = !data[0];
        }
        for (offset, &value) in (start + 1..start + data.len()).zip(data.iter().skip(1)) {
            if storage[offset] != value {
                self.byte_ops.push((offset, 0xff));
                storage[offset] = 0xff;
                self.byte_ops.push((offset, value));
                storage[offset] = value;
            }
        }
        if storage[header] != data[0] {
            self.byte_ops.push((header, 0xff));
            storage[header] = 0xff;
            self.byte_ops.push((header, data[0]));
            storage[header] = data[0];
        }
        Ok(())
    }
    fn button_pressed(&self) -> bool {
        self.button
    }
}
fn vesc_selective_frame(decivolts: u16, battery_permille: u16) -> [u8; 25] {
    let mut payload = [0u8; 20];
    payload[0] = vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE;
    payload[1..5].copy_from_slice(&lcm_core::VALUES_SETUP_SELECTIVE_MASK.to_be_bytes());
    payload[15..17].copy_from_slice(&i16::try_from(decivolts).unwrap().to_be_bytes());
    payload[17..19].copy_from_slice(&i16::try_from(battery_permille).unwrap().to_be_bytes());
    let mut out = [0u8; 25];
    out[2..22].copy_from_slice(&payload);
    assert!(seal_short_frame(&mut out));
    out
}
fn frame(payload: &[u8]) -> [u8; 24] {
    let mut out = [0; 24];
    let len = payload.len() + SHORT_FRAME_OVERHEAD;
    out[2..2 + payload.len()].copy_from_slice(payload);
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
    let flags = LcmFlags {
        state,
        footpad: pads,
        handtest: false,
    };
    let extension = if let Some(brightness) = brightness {
        LcmExtension::Lighting {
            brightness,
            relay: Relay::try_new(relay).unwrap(),
        }
    } else if !relay.is_empty() {
        LcmExtension::Lighting {
            brightness: LcmBrightness::new(
                Percent::MAX,
                Percent::MAX,
                Percent::try_new(20).unwrap(),
            ),
            relay: Relay::try_new(relay).unwrap(),
        }
    } else {
        LcmExtension::None
    };
    let sample = LcmSample::try_new(
        flags,
        0,
        u8::try_from(duty_or_pitch).unwrap(),
        0,
        0,
        lcm_core::Decivolts::try_new(decivolts).unwrap(),
        extension,
    )
    .unwrap();
    let mut out = [0u8; 24];
    encode_lcm_poll_reply_frame_into(&LcmPollReply::Active(sample), &mut out).unwrap();
    out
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
    use lcm_core::{CentiampCurrent, Decivolts, FootpadState, RefloatState, Source};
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
        input_current: CentiampCurrent::ZERO,
        decivolts: Decivolts::try_new(600).unwrap(),
    }
}
fn click_sequence(app: &mut App, p: &mut Mock, count: usize) {
    let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
    for _ in 0..count {
        p.button = true;
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = false;
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
    }
    // Wait > INTER_CLICK_MS (6 * 76 ms = 456 ms) so the next sequence starts fresh at click 1.
    for _ in 0..6 {
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
    }
}

fn flush_debounce(app: &mut App, p: &mut Mock) {
    for _ in 0..26 {
        let _ = app.step(p, &mut [0; lcm_core::MAX_FRAME]);
    }
}

fn arb_effect() -> impl Strategy<Value = Effect> {
    (0u8..Effect::COUNT).prop_map(|id| Effect::from_wire_id(id).unwrap())
}

fn arb_headlight_preset() -> impl Strategy<Value = lcm_core::prefs::HeadlightPreset> {
    (0u8..4).prop_map(|id| lcm_core::prefs::HeadlightPreset::from_wire_id(id).unwrap())
}

fn arb_duty_alarm() -> impl Strategy<Value = lcm_core::prefs::DutyAlertThreshold> {
    (lcm_protocol::settings::DUTY_ALARM_MIN..=lcm_protocol::settings::DUTY_ALARM_MAX)
        .prop_map(|pct| lcm_core::prefs::DutyAlertThreshold::try_new(pct).unwrap())
}

fn arb_prefs() -> impl Strategy<Value = Preferences> {
    (
        0u8..=0x3f,
        arb_headlight_preset(),
        0u8..=100,
        0u8..=100,
        any::<u8>(),
        arb_duty_alarm(),
        prop::array::uniform5(arb_effect()),
    )
        .prop_map(
            |(flags, preset, hl_pct, st_pct, hue, duty_alert_pct, animations)| Preferences {
                flags,
                headlight_preset: preset,
                headlight_brightness: Percent::try_new(hl_pct).unwrap(),
                status_brightness: Percent::try_new(st_pct).unwrap(),
                personal_color_hue: hue,
                duty_alert_pct,
                animations,
            },
        )
}

#[test]
fn starts_and_pets_watchdog_and_delays_loop() {
    let mut p = Mock::default();
    let mut app = App::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert_eq!(p.pets, 1);
    assert_eq!(p.delay, crate::power::IDLE_TICK_MS);
}

mod comm_alarm;
mod controls;
mod lighting;
mod power;
mod remote;
mod scenes;
mod storage;
mod uart_timing;
