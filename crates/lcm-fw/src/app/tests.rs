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
    fn footpads(&self) -> (bool, bool) {
        (false, false)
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
#[test]
fn refloat_embedded_relay_is_park_guarded_and_raw_outer_relay_is_ignored() {
    // Standalone raw `[9]` outer VESC payload must never trigger shutdown.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(&[9]));
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );

    // Embedded Refloat relay `[9]` in a parked poll reply triggers Shutdown.
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        600,
        None,
        &[9],
    ));
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Shutdown
    );

    // Embedded Refloat relay `[10]` in a parked poll reply triggers EnterOta.
    let mut app2 = App::<lcm_core::PintV, false>::new(&mut p);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        600,
        None,
        &[10],
    ));
    assert_eq!(
        app2.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );
}
#[test]
fn ota_frame_is_blocked_without_parked_telemetry_except_bench() {
    let mut control = [0; 24];
    control[..ENTER_OTA_FRAME.len()].copy_from_slice(&ENTER_OTA_FRAME);
    let mut p = Mock {
        reply: Some(control),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    let mut bench = App::<lcm_core::PintV, true>::new(&mut p);
    assert_eq!(
        bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );
}
#[test]
fn parked_enter_ota_frame_is_accepted_and_riding_frame_is_rejected() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut parked = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(
        parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
    ));
    assert_eq!(
        parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );

    // Even bench builds must reject ENTER_OTA_FRAME when fresh telemetry reports riding.
    let mut bench = App::<lcm_core::PintV, true>::new(&mut p);
    p.reply = Some(riding_frame(40));
    assert_eq!(
        bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(frame(
        parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
    ));
    assert_eq!(
        bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
}

#[test]
fn continuous_button_hold_reaches_shutdown_when_parked_and_never_while_riding() {
    // Production build with fresh parked Refloat stream reaches Shutdown at 31 held samples.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.button = true;
    let mut shut_down = false;
    for _ in 0..40 {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shut_down = true;
            break;
        }
    }
    assert!(
        shut_down,
        "continuous 31-tick button hold while parked must shut down"
    );

    // Production build with riding telemetry must never shut down on hold.
    p.button = false;
    p.reply = Some(riding_frame(30));
    let mut riding_app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    for _ in 0..40 {
        assert_eq!(
            riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }

    // Bench build with missing telemetry (bridge mode) shuts down on 31-tick hold.
    p.button = false;
    p.reply = None;
    let mut bench_app = App::<lcm_core::PintV, true>::new(&mut p);
    let _ = bench_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    let mut bench_shut_down = false;
    for _ in 0..40 {
        if bench_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            bench_shut_down = true;
            break;
        }
    }
    assert!(
        bench_shut_down,
        "bench-ota hold with missing telemetry must shut down"
    );
}

#[test]
fn stale_parked_telemetry_never_triggers_idle_shutdown_and_expires_display() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert!(app.telemetry.current().is_some());

    // Drop UART replies completely: idle timer must NEVER reach Shutdown and cache clears.
    p.reply = None;
    for _ in 0..crate::power::IDLE_OFF_AT + 10 {
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    assert!(app.telemetry.current().is_none());
    assert!(app.idle.mode() < IdleMode::ShuttingDown);
}

#[test]
fn multi_click_shortcuts_toggle_cycle_mute_menu_and_factory_reset() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);

    click_sequence(&mut app, &mut p, 1);
    assert!(!app.store.prefs.enable_headlights);
    assert_eq!(p.writes.len(), 2);

    let initial_preset = app.store.prefs.headlight_preset;
    click_sequence(&mut app, &mut p, 2);
    assert_eq!(app.store.prefs.headlight_preset, initial_preset.next());
    assert_eq!(
        app.lighting.brightness(),
        Some(LcmBrightness::new(
            app.store.prefs.headlight_preset.percent(),
            app.store.prefs.headlight_preset.percent(),
            app.store.prefs.headlight_preset.percent(),
        ))
    );

    click_sequence(&mut app, &mut p, 3);
    assert!(app.muted);

    click_sequence(&mut app, &mut p, 4);
    assert!(app.menu.is_active());
    // Pressing one footpad while stationary must keep the menu open and edit the value.
    let preset_before = app.store.prefs.headlight_preset;
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Right,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.menu.is_active());
    assert_eq!(app.store.prefs.headlight_preset, preset_before.next());
    p.reply = Some(parked_frame());
    click_sequence(&mut app, &mut p, 4);
    assert!(!app.menu.is_active());

    app.store.prefs.enable_beep = false;
    app.store.prefs.personal_color_hue = 73;
    click_sequence(&mut app, &mut p, 5);
    assert_eq!(app.store.prefs, Preferences::defaults());
    assert!(p.writes.len() >= 2);
    let stored = p.storage.expect("factory defaults flushed");
    for offset in [0, 64] {
        let record = stored[offset..offset + PREFS_BYTES].try_into().unwrap();
        assert_eq!(Preferences::decode(record), Some(Preferences::defaults()));
    }
}

#[test]
fn disabled_refloat_shows_lock_indicator_and_inhibits_button_shortcut() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::Disabled,
            FootpadState::None,
            0,
            600,
            None,
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let was_enabled = app.store.prefs.enable_headlights;
    click_sequence(&mut app, &mut p, 1);
    assert_eq!(app.store.prefs.enable_headlights, was_enabled);
    assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
    assert!(
        p.buzz_seen,
        "inhibited click on locked board must trigger LockInhibited chirp"
    );
}

#[test]
fn local_button_override_coexists_with_remote_baseline_until_remote_changes() {
    let remote = LcmBrightness::new(
        Percent::try_new(70).unwrap(),
        Percent::try_new(60).unwrap(),
        Percent::try_new(30).unwrap(),
    );
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            600,
            Some(remote),
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    click_sequence(&mut app, &mut p, 2);
    let local = app.lighting.brightness();
    assert_ne!(local, Some(remote));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.baseline(), Some(remote));
    assert_eq!(app.lighting.brightness(), local);
    let changed = LcmBrightness::new(
        Percent::try_new(71).unwrap(),
        Percent::try_new(61).unwrap(),
        Percent::try_new(31).unwrap(),
    );
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        600,
        Some(changed),
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.brightness(), Some(changed));
}

#[test]
fn idle_timeout_tracks_all_tiers_and_can_be_disabled() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let mut saw_default = false;
    let mut saw_dozing = false;
    let mut saw_shutting_down = false;
    let mut saw_shutdown = false;
    let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
    for _ in 0..max_ticks {
        let step = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        match app.idle.mode() {
            IdleMode::Active => {}
            IdleMode::Parked => saw_default = true,
            IdleMode::Dozing => saw_dozing = true,
            IdleMode::ShuttingDown => {
                saw_shutting_down = true;
                assert_eq!(step, AppAction::Continue);
            }
            IdleMode::Off => {
                assert_eq!(step, AppAction::Shutdown);
                // Frame 7936 is an IMU slot, so warning starts on 7937.
                // A further fourteen frames include the full warning interval.
                assert_eq!(p.pets, 7951);
                saw_shutdown = true;
                break;
            }
        }
    }
    assert!(
        saw_default && saw_dozing && saw_shutting_down && saw_shutdown,
        "idle timer must traverse all tiers and return Shutdown"
    );

    let mut no_timeout = App::<lcm_core::PintV, false>::new(&mut p);
    no_timeout.store.prefs.idle_timeout_enabled = false;
    for _ in 0..max_ticks {
        assert_eq!(
            no_timeout.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        assert_eq!(no_timeout.idle.mode(), IdleMode::Active);
    }
}
#[test]
fn preview_and_output_paths_drive_buzzer_led_and_refloat_charging_display() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::Charging,
            FootpadState::None,
            0,
            600,
            None,
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store.prefs.enable_status_leds = true;
    app.buzzer.step(
        0,
        app.store.prefs.duty_alert_pct,
        false,
        false,
        Some(ToneId::Startup),
    );
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
    assert!(p.buzz);
    assert!(p.led);
    assert_eq!(p.delay, crate::power::IDLE_TICK_MS);
}
#[test]
fn framed_remote_shutdown_is_blocked_while_riding() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::Running,
            FootpadState::None,
            30,
            600,
            None,
            &[9],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
}
#[test]
fn refloat_telemetry_updates_remote_brightness_baseline() {
    let brightness = LcmBrightness::new(
        Percent::try_new(80).unwrap(),
        Percent::try_new(60).unwrap(),
        Percent::try_new(40).unwrap(),
    );
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            600,
            Some(brightness),
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.lighting.baseline(), Some(brightness));
}
#[test]
fn framed_imu_suppresses_lifted_light_tracks_side_roll_and_expires_on_miss() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let payload = imu_payload(0x3fc9_0fdb, 0x3fc9_0fdb);
    for _ in 0..7 {
        p.reply = Some(parked_frame());
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    p.reply = Some(frame(&payload));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(app.imu.lifted());
    assert_eq!(app.lighting.fader_target(), Headlight::OFF);
    for _ in 0..3 {
        for _ in 0..7 {
            p.reply = Some(parked_frame());
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = Some(frame(&payload));
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(app.imu.rolled_on_side());
    // Missed IMU polls must expire stale lifted/rolled state.
    for _ in 0..usize::from(IMU_STALE_MISSES) {
        for _ in 0..7 {
            p.reply = Some(parked_frame());
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = None;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(!app.imu.lifted());
    assert!(!app.imu.rolled_on_side());
}
fn imu_payload(roll: u32, pitch: u32) -> [u8; 11] {
    let mut payload = [0; 11];
    payload[0] = 65;
    payload[2] = 3;
    payload[3..7].copy_from_slice(&roll.to_be_bytes());
    payload[7..11].copy_from_slice(&pitch.to_be_bytes());
    payload
}
#[test]
fn parked_idle_timer_reaches_off_and_returns_shutdown() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let mut shutdown_step = None;
    let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
    for step_idx in 0..max_ticks {
        if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == AppAction::Shutdown {
            shutdown_step = Some(step_idx);
            break;
        }
    }
    assert!(shutdown_step.is_some());
}
#[test]
fn local_gesture_toggles_headlights_and_opens_menu() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = true;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    p.button = false;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    for _ in 0..crate::input::INTER_CLICK_TICKS {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(!app.store.prefs.enable_headlights);
    for _ in 0..4 {
        p.button = true;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = false;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    for _ in 0..crate::input::INTER_CLICK_TICKS {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert!(app.menu.is_active());
}

#[test]
fn status_bar_preserves_battery_footpads_and_high_duty_over_decorative_effects() {
    let mut p = Mock {
        reply: Some(refloat_frame(
            lcm_core::RefloatState::FaultStartup,
            FootpadState::None,
            0,
            560,
            None,
            &[],
        )),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);

    // Default Idle effect is Effect::Battery: must match Display::render real SOC gauge.
    let mut parked = safe_telemetry();
    parked.decivolts = lcm_core::Decivolts::try_new(560).unwrap();
    let expected_battery = Display::default().render(Board::PintV, &parked).pixels;
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected_battery);

    // Active footpads must win over a decorative Idle/Ride animation (Rainbow).
    app.store
        .prefs
        .set_animation(AnimSlot::Idle, Effect::Rainbow);
    app.store
        .prefs
        .set_animation(AnimSlot::Ride, Effect::Rainbow);
    let mut with_pad = safe_telemetry();
    with_pad.pads = FootpadState::Left;
    let expected_pad = Display::default().render(Board::PintV, &with_pad).pixels;
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected_pad);

    // High riding duty (>= 75%) must win over Rainbow ride animation.
    let mut high_duty = safe_telemetry();
    high_duty.source = Source::Refloat {
        state: lcm_core::RefloatState::Running,
        handtest: false,
        brightness: None,
    };
    high_duty.motion = Motion::Riding {
        duty: 85,
        inverted: false,
    };
    let expected_duty = Display::default().render(Board::PintV, &high_duty).pixels;
    p.reply = Some(riding_frame(85));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected_duty);
}

#[test]
fn failed_eeprom_write_stops_retrying_after_bound() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        fail_eeprom_writes: true,
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    click_sequence(&mut app, &mut p, 1);
    for _ in 0..10 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.writes.len(), usize::from(MAX_WRITE_ATTEMPTS));
    assert!(p.storage.is_none());
}

#[test]
fn corrupt_primary_eeprom_recovers_from_mirrored_backup_slot() {
    let mut saved = Preferences::defaults();
    saved.idle_timeout_enabled = false;
    saved.personal_color_hue = 123;
    let backup = saved.encode();
    let mut storage = [0xff; hk32f030m::EEPROM_SIZE];
    storage[64..80].copy_from_slice(&backup);
    let mut mock = Mock {
        storage: Some(storage),
        ..Mock::default()
    };
    let app = App::<lcm_core::PintV, false>::new(&mut mock);
    assert_eq!(app.store.prefs, saved);
}

#[test]
fn production_rejects_bench_reboot_and_bench_rejects_repeated_riding_reboots() {
    let bench_reply = frame(parse_short_frame(&BENCH_REBOOT_FRAME).unwrap());
    // Production must reject BENCH_REBOOT_FRAME even while parked.
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut prod = App::<lcm_core::PintV, false>::new(&mut p);
    assert_eq!(
        prod.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.reply = Some(bench_reply);
    assert_eq!(
        prod.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );

    // Bench build must reject repeated BENCH_REBOOT_FRAME while riding (never ageing out unsafe guard).
    let mut bp = Mock {
        reply: Some(riding_frame(45)),
        ..Mock::default()
    };
    let mut bench = App::<lcm_core::PintV, true>::new(&mut bp);
    assert_eq!(
        bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    bp.reply = Some(bench_reply);
    for _ in 0..2 {
        assert_eq!(
            bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
    }
    // Only a fresh parked sample clears the riding guard.
    bp.reply = Some(parked_frame());
    assert_eq!(
        bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    bp.reply = Some(bench_reply);
    assert_eq!(
        bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::EnterOta
    );
}

#[test]
fn scheduled_imu_tick_does_not_complete_button_shutdown_hold() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    // Arm shutdown hold with a released tick (tick 1).
    p.button = false;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    // Hold button across 30 non-IMU parked ticks (ticks 2..=35 has 4 IMU ticks: 8,16,24,32 -> 30 non-IMU ticks).
    p.button = true;
    let mut parked_samples = 0u8;
    while parked_samples < 30 {
        let next_tick = app.tick.wrapping_add(1);
        let is_imu = next_tick & 7 == 0;
        p.reply = if is_imu { None } else { Some(parked_frame()) };
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            AppAction::Continue
        );
        if !is_imu {
            parked_samples += 1;
        }
    }
    // Force the very next tick to be an IMU tick with missing reply: must NOT complete the 31st hold!
    app.tick = 7;
    p.reply = None;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    // Releasing the button ON an IMU tick must cancel the 30-sample hold immediately,
    // so pressing again on the very next parked tick does NOT shut down.
    app.tick = 7;
    p.button = false;
    p.reply = None;
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    p.button = true;
    p.reply = Some(parked_frame());
    assert_eq!(
        app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );

    // Pressing the button ON an IMU tick during ShuttingDown must immediately cancel idle shutdown.
    let mut idle_app = App::<lcm_core::PintV, false>::new(&mut p);
    p.button = false;
    p.reply = Some(parked_frame());
    while idle_app.idle.mode() != IdleMode::ShuttingDown {
        let _ = idle_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    idle_app.tick = 7;
    p.button = true;
    p.reply = None;
    assert_eq!(
        idle_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
        AppAction::Continue
    );
    assert_eq!(idle_app.idle.mode(), IdleMode::Active);
}

#[test]
fn eeprom_mirror_updates_inactive_slot_first_preserving_valid_record() {
    let mut storage = [0xff; hk32f030m::EEPROM_SIZE];
    storage[64..80].copy_from_slice(&Preferences::defaults().encode());
    let mut mock = Mock {
        storage: Some(storage),
        fail_write: Some(1),
        ..Mock::default()
    };
    let (mut store, _) = PrefsStore::load(&mut mock);
    store.mark_dirty();
    store.flush(&mut mock);
    assert_eq!(mock.writes, [0]);
    assert_eq!(mock.storage, Some(storage));
    store.flush(&mut mock);
    assert_eq!(mock.writes, [0, 0, 64]);
}

#[test]
fn failed_second_write_preserves_new_copy_on_retry() {
    let mut mock = Mock {
        fail_write: Some(2),
        ..Mock::default()
    };
    let (mut store, _) = PrefsStore::load(&mut mock);
    store.prefs.personal_color_hue = 41;
    store.mark_dirty();
    store.flush(&mut mock);
    assert_eq!(mock.writes, [64, 0]);
    assert_eq!(PrefsStore::load(&mut mock).0.prefs, store.prefs);
    store.flush(&mut mock);
    store.flush(&mut mock);
    assert_eq!(mock.writes, [64, 0, 0, 64]);
}

fn boot_test_prefs(boot: Effect, idle: Effect, ride: Effect) -> Preferences {
    let mut prefs = Preferences::defaults();
    prefs.status_brightness = Percent::MAX;
    prefs.personal_color_hue = 0;
    prefs.set_animation(AnimSlot::Boot, boot);
    prefs.set_animation(AnimSlot::Idle, idle);
    prefs.set_animation(AnimSlot::Ride, ride);
    prefs
}

fn expected_solid_red(intensity: u8) -> [[u8; 3]; BAR_PIXELS] {
    let mut pixels = [[0; 3]; BAR_PIXELS];
    let mut anim = Animator::new();
    anim.render_effect(Effect::Solid, 0, intensity, &mut pixels);
    pixels
}

fn fault_frame(fault: u8) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] = lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f;
    payload[4] = fault;
    let v = 600i16.to_be_bytes();
    payload[10] = v[0];
    payload[11] = v[1];
    frame(&payload)
}

fn handtest_frame(pads: FootpadState) -> [u8; 24] {
    let mut payload = [0u8; 12];
    payload[0] = 36;
    payload[1] = 101;
    payload[2] = 24;
    payload[3] =
        (lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f) | ((pads.id() & 0x03) << 4) | 0x80;
    let v = 600i16.to_be_bytes();
    payload[10] = v[0];
    payload[11] = v[1];
    frame(&payload)
}

fn charging_frame(decivolts: u16) -> [u8; 24] {
    refloat_frame(
        lcm_core::RefloatState::Charging,
        FootpadState::None,
        0,
        decivolts,
        None,
        &[],
    )
}

#[test]
fn boot_animation_is_one_shot_and_does_not_repeat_at_tick_257() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let boot_pixels = expected_solid_red(255);

    // Tick 1: first eligible parked frame plays Boot.
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.tick, 1);
    assert_eq!(p.pixels, boot_pixels);

    // Tick 2: switches to Idle (Off).
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(app.tick, 2);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);

    // Advance through tick 256 -> tick 257 (wrapped u8 tick == 1).
    for _ in 3..=257 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(app.tick, 1);
    assert_eq!(
        p.pixels, [[0; 3]; BAR_PIXELS],
        "Boot animation must not repeat when u8 tick wraps back to 1 at tick 257"
    );
}

#[test]
fn boot_animation_waits_for_first_telemetry_and_skips_when_riding_or_overridden() {
    // First telemetry frame missed -> plays Boot once when parked telemetry arrives on tick 2.
    let mut p = Mock::default();
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let boot_pixels = expected_solid_red(255);

    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
    assert_eq!(p.lights, Headlight::OFF);

    p.reply = Some(parked_frame());
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        p.pixels, boot_pixels,
        "Boot should play on the first eligible parked telemetry frame after a missed tick 1"
    );

    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);

    // First telemetry is riding -> must NOT show Boot late when parked later.
    let mut ride_p = Mock::default();
    let mut ride_app = App::<lcm_core::PintV, false>::new(&mut ride_p);
    ride_app.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
    let _ = ride_app.step(&mut ride_p, &mut [0; lcm_core::MAX_FRAME]);
    ride_p.reply = Some(riding_frame(20));
    let _ = ride_app.step(&mut ride_p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(ride_p.pixels, [[0; 3]; BAR_PIXELS]);
    ride_p.reply = Some(parked_frame());
    let _ = ride_app.step(&mut ride_p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        ride_p.pixels, [[0; 3]; BAR_PIXELS],
        "Boot must not show late after riding"
    );

    // First telemetry is a higher-priority condition -> must NOT show Boot late once cleared.
    for (name, initial_frame, status_leds_enabled) in [
        ("charging", charging_frame(600), true),
        (
            "critical_battery",
            refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::None,
                0,
                460,
                None,
                &[],
            ),
            true,
        ),
        (
            "locked",
            refloat_frame(
                lcm_core::RefloatState::Disabled,
                FootpadState::None,
                0,
                600,
                None,
                &[],
            ),
            true,
        ),
        ("fault", fault_frame(3), true),
        (
            "footpad",
            refloat_frame(
                lcm_core::RefloatState::FaultStartup,
                FootpadState::Left,
                0,
                600,
                None,
                &[],
            ),
            true,
        ),
        ("status_leds_off", parked_frame(), false),
    ] {
        let mut hp = Mock {
            reply: Some(initial_frame),
            ..Mock::default()
        };
        let mut happ = App::<lcm_core::PintV, false>::new(&mut hp);
        happ.store.prefs = boot_test_prefs(Effect::Solid, Effect::Off, Effect::Off);
        happ.store.prefs.enable_status_leds = status_leds_enabled;
        let _ = happ.step(&mut hp, &mut [0; lcm_core::MAX_FRAME]);

        happ.store.prefs.enable_status_leds = true;
        hp.reply = Some(parked_frame());
        let _ = happ.step(&mut hp, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(
            hp.pixels, [[0; 3]; BAR_PIXELS],
            "Boot must not show late after {name}"
        );
    }
}

#[test]
fn display_scene_precedence_and_override_state_advancement() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    app.store.prefs.headlight_preset = lcm_core::prefs::HeadlightPreset::Full;

    let mut expected = [[0; 3]; BAR_PIXELS];
    let mut ref_anim = Animator::new();

    // Verify Lock beats StatusBar (footpads) and Off (!enable_status_leds).
    app.store.prefs.enable_status_leds = false;
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::Disabled,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim.render_lock_breathe(96, &mut expected);
    assert_eq!(p.pixels, expected, "Lock must beat footpads and status-off");

    // Verify PresetPreview beats Lock.
    app.store.prefs.enable_status_leds = true;
    app.lighting.set_preview(12);
    let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim = Animator::new();
    ref_anim.render_preset_preview(app.store.prefs.headlight_preset, 12 * 21, &mut expected);
    assert_eq!(p.pixels, expected, "PresetPreview must beat Lock");

    // Verify CriticalBattery beats PresetPreview and pauses preview countdown.
    // Use a fresh App so the battery EMA starts at the critical voltage (46.0 V).
    let mut crit_app = App::<lcm_core::PintV, false>::new(&mut p);
    crit_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    crit_app.lighting.set_preview(11);
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::None,
        0,
        460,
        None,
        &[],
    ));
    let _ = crit_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        crit_app.lighting.preview(),
        11,
        "CriticalBattery must pause preview countdown"
    );
    let est = {
        let mut b = BatteryEstimator::default();
        b.update(
            Board::PintV,
            lcm_core::Decivolts::try_new(460).unwrap(),
            0,
            None,
        )
    };
    ref_anim.render_critical_battery_pulse(
        crit_app.tick,
        scale_percent(est.percent.get()),
        &mut expected,
    );
    assert_eq!(
        p.pixels, expected,
        "CriticalBattery must beat PresetPreview"
    );

    // Verify Charging beats CriticalBattery and pauses preview countdown.
    p.reply = Some(charging_frame(460));
    let _ = crit_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        crit_app.lighting.preview(),
        11,
        "Charging must pause preview countdown"
    );
    ref_anim.render_charging(est.percent, crit_app.tick, 255, &mut expected);
    assert_eq!(
        p.pixels, expected,
        "Charging progress bar at low SOC must beat CriticalBattery pulse"
    );

    // Verify Fault beats Charging, PresetPreview still decrements under Fault, and Handtest beats Fault.
    let mut f_app = App::<lcm_core::PintV, false>::new(&mut p);
    f_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    f_app.lighting.set_preview(5);
    p.reply = Some(fault_frame(3));
    let _ = f_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(
        f_app.lighting.preview(),
        4,
        "Fault overlay must still decrement PresetPreview"
    );
    ref_anim = Animator::new();
    ref_anim.render_fault_bar(NonZeroU8::new(3).unwrap(), f_app.tick, 255, &mut expected);
    assert_eq!(p.pixels, expected, "Fault must beat PresetPreview");

    // Handtest beats Fault.
    let mut ht_payload = [0u8; 12];
    ht_payload[0] = 36;
    ht_payload[1] = 101;
    ht_payload[2] = 24;
    ht_payload[3] = (lcm_core::RefloatState::FaultStartup.as_u8() & 0x0f)
        | ((FootpadState::Left.id() & 0x03) << 4)
        | 0x80;
    ht_payload[4] = 3;
    let v = 600i16.to_be_bytes();
    ht_payload[10] = v[0];
    ht_payload[11] = v[1];
    p.reply = Some(frame(&ht_payload));
    let _ = f_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    ref_anim.render_handtest(FootpadState::Left, 255, &mut expected);
    assert_eq!(p.pixels, expected, "Handtest must beat Fault");

    // Handtest closes the menu via App::step's parked guard, then shows handtest.
    let mut m_app = App::<lcm_core::PintV, false>::new(&mut p);
    m_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(parked_frame());
    click_sequence(&mut m_app, &mut p, 4);
    assert!(m_app.menu.is_active());
    p.reply = Some(handtest_frame(FootpadState::Right));
    let _ = m_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert!(!m_app.menu.is_active());
    ref_anim.render_handtest(FootpadState::Right, 255, &mut expected);
    assert_eq!(p.pixels, expected, "Handtest must close menu and render");

    // Verify Lighting's direct overlay precedence: ShutdownFlash > Menu > Handtest > Fault.
    let mut direct_lighting = super::lighting::Lighting::new(None);
    let mut ht_fault_sample = safe_telemetry();
    ht_fault_sample.source = Source::Refloat {
        state: lcm_core::RefloatState::FaultStartup,
        handtest: true,
        brightness: None,
    };
    ht_fault_sample.pads = FootpadState::Right;
    ht_fault_sample.fault = NonZeroU8::new(3);
    let menu_open = MenuStatus::Open {
        category: MenuCategory::StatusBrightness,
        value: Percent::try_new(60).unwrap(),
    };
    let direct_prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    direct_lighting.render(
        &mut p,
        super::lighting::LightingInput {
            board: Board::PintV,
            telemetry: Some(ht_fault_sample),
            prefs: &direct_prefs,
            mode: IdleMode::Active,
            menu_status: menu_open,
            safe: true,
            imu_lifted: false,
            imu_rolled_on_side: false,
            tick: 2,
        },
    );
    ref_anim.render_menu_bar(
        MenuCategory::StatusBrightness.index(),
        Percent::try_new(60).unwrap(),
        direct_prefs.personal_color_hue,
        255,
        &mut expected,
    );
    assert_eq!(p.pixels, expected, "Menu must beat Handtest and Fault");

    direct_lighting.render(
        &mut p,
        super::lighting::LightingInput {
            board: Board::PintV,
            telemetry: Some(ht_fault_sample),
            prefs: &direct_prefs,
            mode: IdleMode::ShuttingDown,
            menu_status: menu_open,
            safe: true,
            imu_lifted: false,
            imu_rolled_on_side: false,
            tick: 8,
        },
    );
    assert_eq!(
        p.pixels,
        [[255, 0, 0]; BAR_PIXELS],
        "ShutdownFlash must beat Menu, Handtest, and Fault when tick & 4 == 0"
    );

    // Verify Fault overlay over Rainbow still advances animator phase.
    let mut a_app = App::<lcm_core::PintV, false>::new(&mut p);
    a_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(fault_frame(2));
    let _ = a_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]); // advances Rainbow phase 0 -> 1
    p.reply = Some(parked_frame());
    let _ = a_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]); // renders Rainbow phase 1
    let mut phase_ref = Animator::new();
    let mut dummy = [[0; 3]; BAR_PIXELS];
    phase_ref.render_effect(Effect::Rainbow, 0, 255, &mut dummy); // phase 0 -> 1
    phase_ref.render_effect(Effect::Rainbow, 0, 255, &mut expected); // phase 1 -> 2
    assert_eq!(
        p.pixels, expected,
        "Rainbow animator phase must still advance while shadowed by Fault overlay"
    );

    // ShutdownFlash beats Menu when tick & 4 == 0, and Menu wins again when tick & 4 != 0.
    let mut s_app = App::<lcm_core::PintV, false>::new(&mut p);
    s_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    p.reply = Some(parked_frame());
    while s_app.idle.mode() != IdleMode::ShuttingDown {
        let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    s_app.tick = 3; // next tick is 4 (4 & 4 == 4 != 0)
    let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_ne!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);
    s_app.tick = 7; // next tick is 8 (8 & 4 == 0)
    let _ = s_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[255, 0, 0]; BAR_PIXELS]);

    // StatusBar (!enable_status_leds overridden by footpads / high duty).
    let mut sb_app = App::<lcm_core::PintV, false>::new(&mut p);
    sb_app.store.prefs = boot_test_prefs(Effect::Rainbow, Effect::Rainbow, Effect::Rainbow);
    sb_app.store.prefs.enable_status_leds = false;
    p.reply = Some(parked_frame());
    let _ = sb_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, [[0; 3]; BAR_PIXELS]);
    let mut pad_sample = safe_telemetry();
    pad_sample.pads = FootpadState::Left;
    expected = Display::default().render(Board::PintV, &pad_sample).pixels;
    p.reply = Some(refloat_frame(
        lcm_core::RefloatState::FaultStartup,
        FootpadState::Left,
        0,
        600,
        None,
        &[],
    ));
    let _ = sb_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    assert_eq!(p.pixels, expected, "Footpads must beat status-off");
}
