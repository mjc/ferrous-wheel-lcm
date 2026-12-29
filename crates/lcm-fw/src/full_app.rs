//! Hardware independent controller for the combined Refloat light module.
#![forbid(unsafe_code)]

use core::num::NonZeroU8;

use crate::{
    app::{LOOP_DELAY_MS, SHUTDOWN_CHIRP_MS, STALE_TIMEOUT_TICKS},
    buzzer::{BuzzerEngine, ToneId},
    charging::{ChargeConfig, ChargeMonitor, ChargeState},
    input::{GestureEvent, GestureRecognizer},
    menu::{MenuFeedback, MenuInput, MenuStatus, SettingsMenu},
    power::{IdleMode, IdleTimer, Shutdown, ShutdownEvidence},
};
use lcm_core::{
    Board, BoardProfile, Display, FootpadState, Headlight, LcmBrightness, Link, Motion, Percent,
    Source, Telemetry,
    anim::{Animator, Effect, hsv_to_rgb, scale_u8, tri_wave},
    battery::{BatteryAlert, BatteryEstimator, CustomCurve},
    fader::{BrightnessTracker, HeadlightFader},
    imu::{COMM_GET_IMU_DATA_FRAME, ImuOrientation, ImuSample},
    prefs::{AnimSlot, PREFS_BYTES, Preferences},
    relay::RelayCommand,
};
use lcm_protocol::{recovery::BENCH_REBOOT_FRAME, stage0::ENTER_OTA_FRAME};
use vesc_protocol::parse_short_frame;

/// Actions the board loop must perform after one application tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FullAppStep {
    /// Continue foreground processing.
    #[default]
    Continue,
    /// Release the board power latch after guarded shutdown.
    Shutdown,
    /// Soft reset into Stage 0 OTA recovery.
    EnterOta,
}

/// Narrow hardware boundary used by [`FullApp`]. EEPROM methods return false on I/O failure.
pub trait FullPlatform {
    /// Reload the independent watchdog.
    fn pet_watchdog(&mut self);
    /// Exchange one bounded short UART frame.
    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize>;
    /// Set signed headlight and taillight brightness.
    fn set_headlights(&mut self, level: Headlight);
    /// Set the active high buzzer pin.
    fn set_buzzer(&mut self, active: bool);
    /// Set the active high status indicator LED.
    fn set_status_led(&mut self, on: bool);
    /// Delay the foreground loop.
    fn delay_ms(&mut self, ms: u32);
    /// Transmit a complete pre-sealed UART frame.
    fn send_uart_frame(&mut self, frame: &[u8]);
    /// Write ten RGB status pixels.
    fn show_pixels(&mut self, pixels: &[[u8; 3]; 10]);
    /// Read charge and battery ADC channels without driving PC5.
    fn read_adc_channels(&mut self) -> Option<(u16, u16)>;
    /// Read an EEPROM range.
    fn read_eeprom(&mut self, offset: u16, bytes: &mut [u8]) -> bool;
    /// Write an EEPROM range.
    fn write_eeprom(&mut self, offset: u16, bytes: &[u8]) -> bool;
    /// Read normalized active-low button state.
    fn button_pressed(&self) -> bool;
    /// Read local left and right footpad state.
    fn footpads(&self) -> (bool, bool);
    /// Drain UART and reset into Stage 0.
    fn enter_ota(&mut self);
    /// Turn off PWM and release the power latch permanently.
    fn power_off(&mut self) -> !;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayAction {
    Continue,
    Shutdown,
    EnterOta,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrefsSlot {
    Primary,
    Backup,
}

impl PrefsSlot {
    const fn offset(self) -> u16 {
        match self {
            Self::Primary => PREFS_PRIMARY_OFFSET,
            Self::Backup => PREFS_BACKUP_OFFSET,
        }
    }

    const fn other(self) -> Self {
        match self {
            Self::Primary => Self::Backup,
            Self::Backup => Self::Primary,
        }
    }
}

const MAX_EEPROM_RETRIES: u8 = 3;
const HIGH_DUTY_DISPLAY_PCT: u8 = 75;
const IMU_STALE_MISSES: u8 = 4;
const PREFS_PRIMARY_OFFSET: u16 = 0;
const PREFS_BACKUP_OFFSET: u16 = 64;
const CURVE_EEPROM_OFFSET: u16 = 128;

const _: () = {
    assert!(PREFS_BYTES == 16);
    assert!(PREFS_BACKUP_OFFSET == 64);
    assert!(CURVE_EEPROM_OFFSET == 128);
};

const fn supports_charge_reporting(board: Board) -> bool {
    match board {
        Board::Adv2 | Board::AdvDg40 | Board::AdvP42a => true,
        Board::PintV | Board::Gtv | Board::Xrv => false,
    }
}

/// Combined Stage 1 + user application state machine.
pub struct FullApp<B: BoardProfile, const BENCH_OTA: bool> {
    _board: core::marker::PhantomData<B>,
    link: Link,
    display: Display,
    animator: Animator,
    battery: BatteryEstimator,
    curve: Option<CustomCurve>,
    prefs: Preferences,
    active_prefs_slot: PrefsSlot,
    dirty_retries: u8,
    fader: HeadlightFader,
    brightness: BrightnessTracker,
    gestures: GestureRecognizer,
    menu: SettingsMenu,
    idle: IdleTimer,
    shutdown: Shutdown,
    buzzer: BuzzerEngine,
    charging: ChargeMonitor,
    orientation: ImuOrientation,
    telemetry: Option<Telemetry>,
    telemetry_misses: u8,
    last_telemetry_unsafe: bool,
    imu_misses: u8,
    lifted: bool,
    rolled_on_side: bool,
    tick: u8,
    preview: u8,
    muted: bool,
}

impl<B: BoardProfile, const BENCH_OTA: bool> FullApp<B, BENCH_OTA> {
    /// Load stored preferences (falling back to the mirrored backup slot if
    /// power dropped mid-write) and initialize all application state.
    #[must_use]
    pub fn new<P: FullPlatform>(platform: &mut P) -> Self {
        let mut raw = [0xff; PREFS_BYTES];
        let primary = if platform.read_eeprom(PREFS_PRIMARY_OFFSET, &mut raw) {
            Preferences::decode(&raw)
        } else {
            None
        };
        let (prefs, active_prefs_slot) = match primary {
            Some(p) => (p, PrefsSlot::Primary),
            None => {
                raw = [0xff; PREFS_BYTES];
                if platform.read_eeprom(PREFS_BACKUP_OFFSET, &mut raw) {
                    match Preferences::decode(&raw) {
                        Some(p) => (p, PrefsSlot::Backup),
                        None => (Preferences::defaults(), PrefsSlot::Primary),
                    }
                } else {
                    (Preferences::defaults(), PrefsSlot::Primary)
                }
            }
        };
        let mut curve_raw = [0xff; CustomCurve::SERIALIZED_LEN];
        let curve = if platform.read_eeprom(CURVE_EEPROM_OFFSET, &mut curve_raw) {
            CustomCurve::decode(&curve_raw)
        } else {
            None
        };
        let threshold = NonZeroU8::new(8).unwrap_or(NonZeroU8::MIN);
        Self {
            _board: core::marker::PhantomData,
            link: Link::default(),
            display: Display::default(),
            animator: Animator::new(),
            battery: BatteryEstimator::default(),
            curve,
            prefs,
            active_prefs_slot,
            dirty_retries: 0,
            fader: HeadlightFader::new(Headlight::OFF, threshold),
            brightness: BrightnessTracker::new(),
            gestures: GestureRecognizer::new(),
            menu: SettingsMenu::new(),
            idle: IdleTimer::new(),
            shutdown: Shutdown::default(),
            buzzer: BuzzerEngine::new(),
            charging: ChargeMonitor::new(if B::BOARD == Board::Adv2 {
                ChargeConfig::adv2_bms()
            } else {
                ChargeConfig::adv_analog()
            }),
            orientation: ImuOrientation::default(),
            telemetry: None,
            telemetry_misses: STALE_TIMEOUT_TICKS,
            last_telemetry_unsafe: false,
            imu_misses: IMU_STALE_MISSES,
            lifted: false,
            rolled_on_side: false,
            tick: 0,
            preview: 0,
            muted: false,
        }
    }

    fn flush_dirty_prefs<P: FullPlatform>(&mut self, platform: &mut P) {
        if self.dirty_retries != 0 {
            let mut raw = [0; PREFS_BYTES];
            self.prefs.encode_into(&mut raw);
            // Always update the inactive mirror slot first so the currently valid
            // slot remains intact if power drops mid-erase or mid-program.
            let secondary = self.active_prefs_slot.other();
            if platform.write_eeprom(secondary.offset(), &raw) {
                self.active_prefs_slot = secondary;
                if platform.write_eeprom(secondary.other().offset(), &raw) {
                    self.dirty_retries = 0;
                } else {
                    self.dirty_retries -= 1;
                }
            } else {
                self.dirty_retries -= 1;
            }
        }
    }

    /// Process one foreground tick and return any terminal board action.
    pub fn step<P: FullPlatform>(&mut self, platform: &mut P, rx: &mut [u8]) -> FullAppStep {
        platform.pet_watchdog();
        self.tick = self.tick.wrapping_add(1);
        let imu_poll = self.tick & 7 == 0;
        let tx = if imu_poll {
            &COMM_GET_IMU_DATA_FRAME[..]
        } else {
            self.link.request(B::BOARD)
        };
        let mut relay_action = RelayAction::Continue;
        let mut evidence = ShutdownEvidence::Missing;
        let payload = platform
            .exchange_uart_frame(tx, rx)
            .filter(|&n| n <= rx.len())
            .and_then(|n| parse_short_frame(&rx[..n]));

        if let Some(payload) = payload
            && (is_control_payload(payload, &ENTER_OTA_FRAME)
                || (BENCH_OTA && is_control_payload(payload, &BENCH_REBOOT_FRAME)))
        {
            let fresh_parked = self.telemetry_misses == 0
                && self
                    .telemetry
                    .is_some_and(|t| t.is_safe_parked_for_shutdown());
            if fresh_parked || (BENCH_OTA && !self.last_telemetry_unsafe) {
                self.flush_dirty_prefs(platform);
                return FullAppStep::EnterOta;
            }
            // Do NOT clear `last_telemetry_unsafe` or advance `telemetry_misses`
            // on a rejected control frame while riding, so repeated frames cannot
            // expire a fresh riding guard.
        } else if imu_poll {
            if let Some(sample) = payload.and_then(ImuSample::decode_payload) {
                self.imu_misses = 0;
                self.lifted = ImuOrientation::is_lifted(sample);
                self.rolled_on_side = self.orientation.is_rolled_on_side(sample);
            } else {
                self.imu_misses = self.imu_misses.saturating_add(1);
                if self.imu_misses >= IMU_STALE_MISSES {
                    self.lifted = false;
                    self.rolled_on_side = false;
                    self.orientation = ImuOrientation::default();
                }
            }
        } else {
            match payload.map(|p| self.link.receive_body_with_relay(p)) {
                Some(Ok(Some((t, relay)))) => {
                    self.telemetry = Some(t);
                    self.telemetry_misses = 0;
                    if t.is_safe_parked_for_shutdown() {
                        self.last_telemetry_unsafe = false;
                        evidence = ShutdownEvidence::Parked;
                    } else {
                        self.last_telemetry_unsafe = true;
                        evidence = ShutdownEvidence::Unsafe;
                    }
                    if let Some(command) = relay {
                        relay_action = self.apply_relay(command, evidence);
                    }
                }
                Some(Ok(None)) => {
                    self.telemetry = None;
                    self.telemetry_misses = STALE_TIMEOUT_TICKS;
                }
                Some(Err(_)) | None => {
                    self.telemetry_misses = self.telemetry_misses.saturating_add(1);
                    if self.telemetry_misses >= STALE_TIMEOUT_TICKS {
                        self.telemetry = None;
                    }
                }
            }
        }
        match relay_action {
            RelayAction::EnterOta => {
                self.flush_dirty_prefs(platform);
                return FullAppStep::EnterOta;
            }
            RelayAction::Shutdown => {
                self.flush_dirty_prefs(platform);
                return FullAppStep::Shutdown;
            }
            RelayAction::Continue => {}
        }

        let pressed = platform.button_pressed();
        // On scheduled 1-in-8 IMU polls, process button release immediately so a
        // release on an IMU tick cancels any hold, without advancing toward shutdown.
        if imu_poll {
            self.shutdown.observe_button_without_poll(pressed);
        } else if self.shutdown.update::<BENCH_OTA>(pressed, evidence) {
            platform.set_buzzer(true);
            platform.delay_ms(SHUTDOWN_CHIRP_MS);
            platform.set_buzzer(false);
            platform.show_pixels(&[[0; 3]; 10]);
            platform.set_headlights(Headlight::OFF);
            self.flush_dirty_prefs(platform);
            return FullAppStep::Shutdown;
        }

        let gesture = self.gestures.sample(pressed).event;
        let fresh = self.telemetry_misses == 0;
        let locked = fresh && self.telemetry.is_some_and(is_disabled_refloat);
        let safe = fresh
            && self
                .telemetry
                .is_some_and(|t| t.is_safe_parked_for_shutdown());
        let menu_parked = fresh && self.telemetry.is_some_and(|t| t.is_stationary_for_menu());
        let (left, right) = self.telemetry.filter(|_| fresh).map_or_else(
            || platform.footpads(),
            |t| match t.pads {
                FootpadState::None => (false, false),
                FootpadState::Left => (true, false),
                FootpadState::Right => (false, true),
                FootpadState::Both => (true, true),
            },
        );
        let mode = if !self.prefs.idle_timeout_enabled {
            IdleMode::Active
        } else if imu_poll {
            self.idle.observe_button_without_poll(pressed)
        } else {
            self.idle.update(pressed, evidence)
        };
        let mut tone = None;
        let mut menu_status = MenuStatus::Closed;
        match gesture {
            Some(
                GestureEvent::SingleClick
                | GestureEvent::DoubleClick
                | GestureEvent::TripleClick
                | GestureEvent::QuadClick
                | GestureEvent::PentaClick,
            ) if locked => {
                tone = Some(ToneId::LockInhibited);
            }
            Some(GestureEvent::SingleClick) if safe && !self.menu.is_active() => {
                self.prefs.enable_headlights = !self.prefs.enable_headlights;
                self.dirty_retries = MAX_EEPROM_RETRIES;
                tone = Some(ToneId::Ack);
            }
            Some(GestureEvent::DoubleClick) if safe => {
                self.prefs.headlight_preset = self.prefs.headlight_preset.next();
                let pct = self.prefs.headlight_preset.percent();
                self.brightness.set_local(LcmBrightness::new(pct, pct, pct));
                self.preview = 12;
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            Some(GestureEvent::TripleClick) => {
                self.muted = !self.muted;
                tone = Some(if self.muted {
                    ToneId::MuteOn
                } else {
                    ToneId::MuteOff
                });
            }
            Some(GestureEvent::QuadClick) if menu_parked => {
                if self.menu.is_active() {
                    self.menu.close();
                } else {
                    let _ = self.menu.update(
                        &mut self.prefs,
                        MenuInput {
                            click: true,
                            left_pad: left,
                            right_pad: right,
                            parked: true,
                        },
                    );
                }
            }
            Some(GestureEvent::PentaClick) if safe => {
                self.prefs = Preferences::defaults();
                self.dirty_retries = MAX_EEPROM_RETRIES;
                tone = Some(ToneId::FactoryReset);
            }
            Some(
                GestureEvent::SingleClick
                | GestureEvent::DoubleClick
                | GestureEvent::QuadClick
                | GestureEvent::PentaClick
                | GestureEvent::LongHoldTick,
            )
            | None => {}
        }
        if self.menu.is_active() {
            let out = self.menu.update(
                &mut self.prefs,
                MenuInput {
                    click: gesture == Some(GestureEvent::SingleClick),
                    left_pad: left,
                    right_pad: right,
                    parked: menu_parked,
                },
            );
            menu_status = out.status;
            if out.dirty {
                self.dirty_retries = MAX_EEPROM_RETRIES;
                let brightness_changed = match out.status {
                    MenuStatus::Open {
                        category:
                            crate::menu::MenuCategory::HeadlightPreset
                            | crate::menu::MenuCategory::StatusBrightness,
                        ..
                    } => true,
                    MenuStatus::Closed
                    | MenuStatus::Open {
                        category:
                            crate::menu::MenuCategory::BootAnim
                            | crate::menu::MenuCategory::IdleAnim
                            | crate::menu::MenuCategory::RideAnim
                            | crate::menu::MenuCategory::DozeAnim
                            | crate::menu::MenuCategory::ShutdownAnim
                            | crate::menu::MenuCategory::PersonalColor
                            | crate::menu::MenuCategory::DutyAlerts
                            | crate::menu::MenuCategory::IdleTimeout,
                        ..
                    } => false,
                };
                if brightness_changed {
                    let pct = self.prefs.headlight_preset.percent();
                    self.brightness.set_local(LcmBrightness::new(
                        pct,
                        pct,
                        self.prefs.status_brightness,
                    ));
                }
            }
            tone = match out.feedback {
                Some(MenuFeedback::Enter | MenuFeedback::Tick) => Some(ToneId::MenuTick),
                Some(MenuFeedback::Confirm) => Some(ToneId::MenuConfirm),
                _ => tone,
            };
        }

        // Gate Refloat charging reporting strictly to boards with validated analog/BMS
        // charge-sense hardware (matching Floatwheel task.c); PintV/GTV/XRV stay NotCharging.
        let charge_state = if supports_charge_reporting(B::BOARD) {
            if let Some((charge_adc, batt_adc)) = platform.read_adc_channels() {
                let sample = self.charging.sample(charge_adc, batt_adc);
                if let Some(frame) = sample.report {
                    platform.send_uart_frame(&frame);
                }
                sample.state
            } else {
                ChargeState::NotCharging
            }
        } else {
            ChargeState::NotCharging
        };
        let mut pixels = [[0; 3]; 10];
        if let Some(t) = self.telemetry {
            let lights = self.display.render(B::BOARD, &t);
            let effective = self.brightness.observe_remote(t.brightness());
            let direction = lights.headlight.signed_percent();
            let percent = effective.map_or(self.prefs.headlight_brightness, |b| {
                if safe { b.idle() } else { b.riding() }
            });
            let headlight =
                if !self.prefs.enable_headlights || (safe && self.lifted) || direction == 0 {
                    Headlight::OFF
                } else if direction < 0 {
                    Headlight::reverse(percent)
                } else {
                    Headlight::forward(percent)
                };
            self.fader.set_target(headlight);
            platform.set_headlights(
                self.fader
                    .tick(mode == IdleMode::Dozing || (safe && self.rolled_on_side)),
            );
            let estimate = self.battery.update(
                B::BOARD,
                t.decivolts,
                t.input_centiamps,
                self.curve.as_ref(),
            );
            match charge_state {
                ChargeState::Charging { percent, .. } => {
                    self.animator
                        .render_charging(percent, self.tick, 255, &mut pixels)
                }
                ChargeState::Charged => {
                    self.animator
                        .render_charging(Percent::MAX, self.tick, 255, &mut pixels)
                }
                ChargeState::NotCharging if estimate.alert == BatteryAlert::Critical => {
                    self.animator.render_critical_battery_pulse(
                        self.tick,
                        scale_percent(estimate.percent.get()),
                        &mut pixels,
                    )
                }
                ChargeState::NotCharging if self.preview != 0 => {
                    self.animator.render_preset_preview(
                        self.prefs.headlight_preset,
                        self.preview.saturating_mul(21),
                        &mut pixels,
                    );
                    self.preview -= 1;
                }
                ChargeState::NotCharging
                    if let Source::Refloat {
                        state: lcm_core::RefloatState::Disabled,
                        ..
                    } = t.source =>
                {
                    self.animator.render_lock_breathe(96, &mut pixels)
                }
                ChargeState::NotCharging => {
                    pixels = lights.pixels;
                    let high_duty = match t.motion {
                        Motion::Riding { duty, .. } => duty >= HIGH_DUTY_DISPLAY_PCT,
                        Motion::Parked { .. } => false,
                    };
                    let preserve_status_bar = t.pads != FootpadState::None || high_duty;
                    if !self.prefs.enable_status_leds && !preserve_status_bar {
                        pixels = [[0; 3]; 10];
                    } else if !preserve_status_bar {
                        let slot = if self.tick == 1 {
                            AnimSlot::Boot
                        } else {
                            match mode {
                                IdleMode::Dozing => AnimSlot::Doze,
                                IdleMode::ShuttingDown | IdleMode::Off => AnimSlot::Shutdown,
                                IdleMode::Active | IdleMode::Default if safe => AnimSlot::Idle,
                                IdleMode::Active | IdleMode::Default => AnimSlot::Ride,
                            }
                        };
                        let effect: Effect = self.prefs.animation(slot);
                        if effect != Effect::Battery {
                            let status_brightness = effective
                                .map_or(self.prefs.status_brightness, LcmBrightness::status);
                            let intensity = scale_percent(status_brightness.get());
                            render_selected_effect(
                                effect,
                                self.prefs.personal_color_hue,
                                intensity,
                                self.tick,
                                &mut pixels,
                            );
                        }
                    }
                }
            }
            if let Some(fault) = t.fault {
                self.animator
                    .render_fault_bar(fault, self.tick, 255, &mut pixels);
            }
            if t.pads != FootpadState::None
                && let Source::Refloat { handtest: true, .. } = t.source
            {
                self.animator.render_handtest(t.pads, 255, &mut pixels);
            }
            if let MenuStatus::Open { category, value } = menu_status {
                self.animator.render_menu_bar(
                    category_index(category),
                    value,
                    self.prefs.personal_color_hue,
                    255,
                    &mut pixels,
                );
            }
            if mode == IdleMode::ShuttingDown && self.tick & 4 == 0 {
                pixels = [[255, 0, 0]; 10];
            }
            if mode == IdleMode::ShuttingDown && self.tick & 7 == 0 {
                tone = Some(ToneId::Shutdown);
            }
            platform.show_pixels(&pixels);
        } else {
            platform.set_headlights(Headlight::OFF);
            match charge_state {
                ChargeState::Charging { percent, .. } => {
                    self.animator
                        .render_charging(percent, self.tick, 255, &mut pixels)
                }
                ChargeState::Charged => {
                    self.animator
                        .render_charging(Percent::MAX, self.tick, 255, &mut pixels)
                }
                ChargeState::NotCharging => {}
            }
            platform.show_pixels(&pixels);
        }

        if mode == IdleMode::Off && evidence == ShutdownEvidence::Parked {
            platform.show_pixels(&[[0; 3]; 10]);
            platform.set_headlights(Headlight::OFF);
            platform.set_buzzer(true);
            platform.delay_ms(80);
            platform.set_buzzer(false);
            self.flush_dirty_prefs(platform);
            return FullAppStep::Shutdown;
        }
        let duty = if self.prefs.enable_duty_alerts {
            self.telemetry.map_or(0, |t| match t.motion {
                Motion::Riding { duty, .. } => duty,
                Motion::Parked { .. } => 0,
            })
        } else {
            0
        };
        let buzz = self.buzzer.step(
            duty,
            self.prefs.duty_alert_pct,
            fresh && self.telemetry.is_some_and(|t| t.fault.is_some()),
            self.muted || !self.prefs.enable_beep,
            tone,
        );
        platform.set_buzzer(buzz);
        platform.set_status_led(
            self.prefs.enable_status_leds
                && match mode {
                    IdleMode::ShuttingDown => self.tick & 4 == 0,
                    IdleMode::Off => false,
                    _ => self.telemetry.is_some(),
                },
        );
        self.flush_dirty_prefs(platform);
        platform.delay_ms(LOOP_DELAY_MS);
        FullAppStep::Continue
    }

    fn apply_relay(&mut self, command: RelayCommand, evidence: ShutdownEvidence) -> RelayAction {
        let safe = evidence == ShutdownEvidence::Parked;
        match command {
            RelayCommand::SetHeadlightBrightness(v) => {
                self.prefs.headlight_brightness = v;
                self.brightness
                    .set_local(LcmBrightness::new(v, v, self.prefs.status_brightness));
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::SetStatusBrightness(v) => {
                self.prefs.status_brightness = v;
                let pct = self.prefs.headlight_preset.percent();
                self.brightness.set_local(LcmBrightness::new(pct, pct, v));
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::ToggleHeadlights => {
                self.prefs.enable_headlights = !self.prefs.enable_headlights;
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::CyclePreset => {
                self.prefs.headlight_preset = self.prefs.headlight_preset.next();
                let pct = self.prefs.headlight_preset.percent();
                self.brightness.set_local(LcmBrightness::new(pct, pct, pct));
                self.preview = 12;
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::SetMute(v) => self.muted = v,
            RelayCommand::ToggleMute => self.muted = !self.muted,
            RelayCommand::SetAnimation { slot, effect } => {
                self.prefs.set_animation(slot, effect);
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::SetPersonalColor(v) => {
                self.prefs.personal_color_hue = v;
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::RemoteShutdown if safe => return RelayAction::Shutdown,
            RelayCommand::EnterOta if safe => return RelayAction::EnterOta,
            RelayCommand::FactoryReset if safe => {
                self.prefs = Preferences::defaults();
                self.dirty_retries = MAX_EEPROM_RETRIES;
            }
            RelayCommand::RemoteShutdown | RelayCommand::EnterOta | RelayCommand::FactoryReset => {}
        }
        RelayAction::Continue
    }
}

fn is_control_payload(payload: &[u8], frame: &[u8]) -> bool {
    match parse_short_frame(frame) {
        Some(expected) if expected.len() == payload.len() => {
            let mut index = 0;
            while index < expected.len() {
                if expected[index] != payload[index] {
                    return false;
                }
                index += 1;
            }
            true
        }
        Some(_) | None => false,
    }
}

fn is_disabled_refloat(telemetry: Telemetry) -> bool {
    match telemetry.source {
        Source::Refloat {
            state: lcm_core::RefloatState::Disabled,
            ..
        } => true,
        Source::Refloat { .. } | Source::Vesc => false,
    }
}

fn scale_percent(value: u8) -> u8 {
    ((u16::from(value.min(100)) * 653) >> 8).to_le_bytes()[0]
}

fn render_selected_effect(
    effect: Effect,
    hue: u8,
    intensity: u8,
    phase: u8,
    pixels: &mut [[u8; 3]; 10],
) {
    let solid = hsv_to_rgb(hue, intensity);
    let mut index = 0usize;
    while index < pixels.len() {
        let position = u8::try_from(index).unwrap_or(0);
        let color = match effect {
            Effect::Off => [0; 3],
            Effect::Solid => solid,
            Effect::Battery => return,
            Effect::KnightRider | Effect::Classic => {
                let mut head = phase >> 3;
                if head >= 18 {
                    head -= 18;
                }
                let distance = position.abs_diff(head);
                hsv_to_rgb(hue, intensity.saturating_sub(distance.saturating_mul(44)))
            }
            Effect::Fire => {
                let heat = intensity
                    .saturating_sub(position.saturating_mul(12))
                    .saturating_add(phase.wrapping_add(position.wrapping_mul(37)) & 31)
                    .min(intensity);
                [heat, scale_u8(heat, 72), 0]
            }
            Effect::Rainbow => hsv_to_rgb(phase.wrapping_add(position.wrapping_mul(25)), intensity),
            Effect::Breathe => hsv_to_rgb(hue, scale_u8(tri_wave(phase), intensity)),
            Effect::Expand | Effect::Implode => {
                let mut radius = phase >> 4;
                if radius >= 6 {
                    radius -= 6;
                }
                if radius >= 6 {
                    radius -= 6;
                }
                let distance = if index < 5 { 4 - index } else { index - 5 };
                let lit = match effect {
                    Effect::Expand => distance <= usize::from(radius),
                    Effect::Implode => distance >= usize::from(radius),
                    _ => false,
                };
                if lit { solid } else { [0; 3] }
            }
            Effect::Sparkle => {
                let noise = phase
                    .wrapping_mul(73)
                    .wrapping_add(position.wrapping_mul(29));
                if noise & 7 == 0 { solid } else { [0; 3] }
            }
            Effect::Comet => {
                let mut head = phase >> 3;
                if head >= 10 {
                    head -= 10;
                }
                if head >= 10 {
                    head -= 10;
                }
                if head >= 10 {
                    head -= 10;
                }
                let distance = position.abs_diff(head);
                hsv_to_rgb(hue, intensity.saturating_sub(distance.saturating_mul(48)))
            }
            Effect::Police => {
                if (position + (phase >> 4)) & 1 == 0 {
                    [intensity, 0, 0]
                } else {
                    [0, 0, intensity]
                }
            }
            Effect::Wave => hsv_to_rgb(
                hue,
                scale_u8(
                    tri_wave(phase.wrapping_add(position.wrapping_mul(21))),
                    intensity,
                ),
            ),
        };
        pixels[index] = color;
        index += 1;
    }
}

fn category_index(category: crate::menu::MenuCategory) -> u8 {
    match category {
        crate::menu::MenuCategory::HeadlightPreset => 0,
        crate::menu::MenuCategory::StatusBrightness => 1,
        crate::menu::MenuCategory::BootAnim => 2,
        crate::menu::MenuCategory::IdleAnim => 3,
        crate::menu::MenuCategory::RideAnim => 4,
        crate::menu::MenuCategory::DozeAnim => 5,
        crate::menu::MenuCategory::ShutdownAnim => 6,
        crate::menu::MenuCategory::PersonalColor => 7,
        crate::menu::MenuCategory::DutyAlerts => 8,
        crate::menu::MenuCategory::IdleTimeout => 9,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vesc_protocol::seal_short_frame;
    #[derive(Default)]
    struct Mock {
        reply: Option<[u8; 24]>,
        pets: u32,
        buzz: bool,
        buzz_seen: bool,
        led: bool,
        tx: usize,
        delay: u32,
        lights: Headlight,
        pixels: [[u8; 3]; 10],
        adc: Option<(u16, u16)>,
        button: bool,
        eeprom_writes: usize,
        fail_eeprom_writes: bool,
        last_eeprom_write: Option<[u8; PREFS_BYTES]>,
    }
    impl FullPlatform for Mock {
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
        fn send_uart_frame(&mut self, _: &[u8]) {
            self.tx += 1;
        }
        fn show_pixels(&mut self, p: &[[u8; 3]; 10]) {
            self.pixels = *p;
        }
        fn read_adc_channels(&mut self) -> Option<(u16, u16)> {
            self.adc
        }
        fn read_eeprom(&mut self, _: u16, _: &mut [u8]) -> bool {
            false
        }
        fn write_eeprom(&mut self, offset: u16, bytes: &[u8]) -> bool {
            if (offset == PREFS_PRIMARY_OFFSET || offset == PREFS_BACKUP_OFFSET)
                && bytes.len() == PREFS_BYTES
            {
                self.eeprom_writes += 1;
                if self.fail_eeprom_writes {
                    return false;
                }
                let mut stored = [0; PREFS_BYTES];
                stored.copy_from_slice(bytes);
                self.last_eeprom_write = Some(stored);
            }
            !self.fail_eeprom_writes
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
    fn click_sequence(app: &mut FullApp<lcm_core::PintV, false>, p: &mut Mock, count: usize) {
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        assert_eq!(p.pets, 1);
        assert_eq!(p.delay, LOOP_DELAY_MS);
    }
    #[test]
    fn refloat_embedded_relay_is_park_guarded_and_raw_outer_relay_is_ignored() {
        // Standalone raw `[9]` outer VESC payload must never trigger shutdown.
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        p.reply = Some(frame(&[9]));
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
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
            FullAppStep::Shutdown
        );

        // Embedded Refloat relay `[10]` in a parked poll reply triggers EnterOta.
        let mut app2 = FullApp::<lcm_core::PintV, false>::new(&mut p);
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
            FullAppStep::EnterOta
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        let mut bench = FullApp::<lcm_core::PintV, true>::new(&mut p);
        assert_eq!(
            bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::EnterOta
        );
    }
    #[test]
    fn parked_enter_ota_frame_is_accepted_and_riding_frame_is_rejected() {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut parked = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        p.reply = Some(frame(
            parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
        ));
        assert_eq!(
            parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::EnterOta
        );

        // Even bench builds must reject ENTER_OTA_FRAME when fresh telemetry reports riding.
        let mut bench = FullApp::<lcm_core::PintV, true>::new(&mut p);
        p.reply = Some(riding_frame(40));
        assert_eq!(
            bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        p.reply = Some(frame(
            parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
        ));
        assert_eq!(
            bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
    }

    #[test]
    fn continuous_button_hold_reaches_shutdown_when_parked_and_never_while_riding() {
        // Production build with fresh parked Refloat stream reaches Shutdown at 31 held samples.
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        p.button = true;
        let mut shut_down = false;
        for _ in 0..40 {
            if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == FullAppStep::Shutdown {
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
        let mut riding_app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let _ = riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = true;
        for _ in 0..40 {
            assert_eq!(
                riding_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
                FullAppStep::Continue
            );
        }

        // Bench build with missing telemetry (bridge mode) shuts down on 31-tick hold.
        p.button = false;
        p.reply = None;
        let mut bench_app = FullApp::<lcm_core::PintV, true>::new(&mut p);
        let _ = bench_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = true;
        let mut bench_shut_down = false;
        for _ in 0..40 {
            if bench_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == FullAppStep::Shutdown {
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        assert!(app.telemetry.is_some());

        // Drop UART replies completely: idle timer must NEVER reach Shutdown and cache clears.
        p.reply = None;
        for _ in 0..crate::power::IDLE_OFF_AT + 10 {
            assert_eq!(
                app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
                FullAppStep::Continue
            );
        }
        assert!(app.telemetry.is_none());
        assert!(app.idle.mode() < IdleMode::ShuttingDown);
    }

    #[test]
    fn multi_click_shortcuts_toggle_cycle_mute_menu_and_factory_reset() {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);

        click_sequence(&mut app, &mut p, 1);
        assert!(!app.prefs.enable_headlights);
        assert_eq!(p.eeprom_writes, 2);

        let initial_preset = app.prefs.headlight_preset;
        click_sequence(&mut app, &mut p, 2);
        assert_eq!(app.prefs.headlight_preset, initial_preset.next());
        assert_eq!(
            app.brightness.brightness(),
            Some(LcmBrightness::new(
                app.prefs.headlight_preset.percent(),
                app.prefs.headlight_preset.percent(),
                app.prefs.headlight_preset.percent(),
            ))
        );

        click_sequence(&mut app, &mut p, 3);
        assert!(app.muted);

        click_sequence(&mut app, &mut p, 4);
        assert!(app.menu.is_active());
        // Pressing one footpad while stationary must keep the menu open and edit the value.
        let preset_before = app.prefs.headlight_preset;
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
        assert_eq!(app.prefs.headlight_preset, preset_before.next());
        p.reply = Some(parked_frame());
        click_sequence(&mut app, &mut p, 4);
        assert!(!app.menu.is_active());

        app.prefs.enable_beep = false;
        app.prefs.personal_color_hue = 73;
        click_sequence(&mut app, &mut p, 5);
        assert_eq!(app.prefs, Preferences::defaults());
        assert!(p.eeprom_writes >= 2);
        let persisted = p.last_eeprom_write.expect("factory defaults flushed");
        assert_eq!(
            Preferences::decode(&persisted),
            Some(Preferences::defaults())
        );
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let was_enabled = app.prefs.enable_headlights;
        click_sequence(&mut app, &mut p, 1);
        assert_eq!(app.prefs.enable_headlights, was_enabled);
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        click_sequence(&mut app, &mut p, 2);
        let local = app.brightness.brightness();
        assert_ne!(local, Some(remote));
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(app.brightness.baseline(), Some(remote));
        assert_eq!(app.brightness.brightness(), local);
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
        assert_eq!(app.brightness.brightness(), Some(changed));
    }

    #[test]
    fn idle_timeout_tracks_all_tiers_and_can_be_disabled() {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let mut saw_default = false;
        let mut saw_dozing = false;
        let mut saw_shutting_down = false;
        let mut saw_shutdown = false;
        let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
        for _ in 0..max_ticks {
            let step = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            match app.idle.mode() {
                IdleMode::Active => {}
                IdleMode::Default => saw_default = true,
                IdleMode::Dozing => saw_dozing = true,
                IdleMode::ShuttingDown => {
                    saw_shutting_down = true;
                    assert_eq!(step, FullAppStep::Continue);
                }
                IdleMode::Off => {
                    assert_eq!(step, FullAppStep::Shutdown);
                    saw_shutdown = true;
                    break;
                }
            }
        }
        assert!(
            saw_default && saw_dozing && saw_shutting_down && saw_shutdown,
            "idle timer must traverse all tiers and return Shutdown"
        );

        let mut no_timeout = FullApp::<lcm_core::PintV, false>::new(&mut p);
        no_timeout.prefs.idle_timeout_enabled = false;
        for _ in 0..max_ticks {
            assert_eq!(
                no_timeout.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
                FullAppStep::Continue
            );
            assert_eq!(no_timeout.idle.mode(), IdleMode::Active);
        }
    }
    #[test]
    fn preview_and_output_paths_drive_buzzer_led_and_charging_report() {
        let mut p = Mock {
            reply: Some(parked_frame()),
            adc: Some((3_000, 1_000)),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::Adv2, false>::new(&mut p);
        app.prefs.enable_status_leds = true;
        app.buzzer.step(
            0,
            app.prefs.duty_alert_pct,
            false,
            false,
            Some(ToneId::Startup),
        );
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert!(p.tx > 0);
        assert!(p.pixels.iter().any(|pixel| *pixel != [0; 3]));
        assert!(p.buzz);
        assert!(p.led);
        assert_eq!(p.delay, LOOP_DELAY_MS);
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(app.brightness.baseline(), Some(brightness));
    }
    #[test]
    fn framed_imu_suppresses_lifted_light_tracks_side_roll_and_expires_on_miss() {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let payload = imu_payload(0x3fc9_0fdb, 0x3fc9_0fdb);
        for _ in 0..7 {
            p.reply = Some(parked_frame());
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = Some(frame(&payload));
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert!(app.lifted);
        assert_eq!(app.fader.target(), Headlight::OFF);
        for _ in 0..3 {
            for _ in 0..7 {
                p.reply = Some(parked_frame());
                let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            }
            p.reply = Some(frame(&payload));
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert!(app.rolled_on_side);
        // Missed IMU polls must expire stale lifted/rolled state.
        for _ in 0..usize::from(IMU_STALE_MISSES) {
            for _ in 0..7 {
                p.reply = Some(parked_frame());
                let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            }
            p.reply = None;
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert!(!app.lifted);
        assert!(!app.rolled_on_side);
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let mut shutdown_step = None;
        let max_ticks = usize::from(crate::power::IDLE_OFF_AT) * 2;
        for step_idx in 0..max_ticks {
            if app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]) == FullAppStep::Shutdown {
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = true;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        p.button = false;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        for _ in 0..crate::input::INTER_CLICK_TICKS {
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert!(!app.prefs.enable_headlights);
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);

        // Default Idle effect is Effect::Battery: must match Display::render real SOC gauge.
        let mut parked = safe_telemetry();
        parked.decivolts = lcm_core::Decivolts::try_new(560).unwrap();
        let expected_battery = Display::default().render(Board::PintV, &parked).pixels;
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(p.pixels, expected_battery);

        // Active footpads must win over a decorative Idle/Ride animation (Rainbow).
        app.prefs.set_animation(AnimSlot::Idle, Effect::Rainbow);
        app.prefs.set_animation(AnimSlot::Ride, Effect::Rainbow);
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
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        click_sequence(&mut app, &mut p, 1);
        for _ in 0..10 {
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert_eq!(p.eeprom_writes, usize::from(MAX_EEPROM_RETRIES));
        assert!(p.last_eeprom_write.is_none());
    }

    #[test]
    fn corrupt_primary_eeprom_recovers_from_mirrored_backup_slot() {
        struct SplitEepromMock {
            primary: [u8; PREFS_BYTES],
            backup: [u8; PREFS_BYTES],
        }
        impl FullPlatform for SplitEepromMock {
            fn pet_watchdog(&mut self) {}
            fn exchange_uart_frame(&mut self, _: &[u8], _: &mut [u8]) -> Option<usize> {
                None
            }
            fn set_headlights(&mut self, _: Headlight) {}
            fn set_buzzer(&mut self, _: bool) {}
            fn set_status_led(&mut self, _: bool) {}
            fn delay_ms(&mut self, _: u32) {}
            fn send_uart_frame(&mut self, _: &[u8]) {}
            fn show_pixels(&mut self, _: &[[u8; 3]; 10]) {}
            fn read_adc_channels(&mut self) -> Option<(u16, u16)> {
                None
            }
            fn read_eeprom(&mut self, offset: u16, bytes: &mut [u8]) -> bool {
                if offset == PREFS_PRIMARY_OFFSET && bytes.len() == PREFS_BYTES {
                    bytes.copy_from_slice(&self.primary);
                    return true;
                }
                if offset == PREFS_BACKUP_OFFSET && bytes.len() == PREFS_BYTES {
                    bytes.copy_from_slice(&self.backup);
                    return true;
                }
                false
            }
            fn write_eeprom(&mut self, _: u16, _: &[u8]) -> bool {
                false
            }
            fn button_pressed(&self) -> bool {
                false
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
        let mut saved = Preferences::defaults();
        saved.idle_timeout_enabled = false;
        saved.personal_color_hue = 123;
        let mut backup = [0u8; PREFS_BYTES];
        saved.encode_into(&mut backup);
        let mut mock = SplitEepromMock {
            primary: [0xff; PREFS_BYTES],
            backup,
        };
        let app = FullApp::<lcm_core::PintV, false>::new(&mut mock);
        assert_eq!(app.prefs, saved);
    }

    #[test]
    fn production_rejects_bench_reboot_and_bench_rejects_repeated_riding_reboots() {
        let bench_reply = frame(parse_short_frame(&BENCH_REBOOT_FRAME).unwrap());
        // Production must reject BENCH_REBOOT_FRAME even while parked.
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut prod = FullApp::<lcm_core::PintV, false>::new(&mut p);
        assert_eq!(
            prod.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        p.reply = Some(bench_reply);
        assert_eq!(
            prod.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );

        // Bench build must reject repeated BENCH_REBOOT_FRAME while riding (never ageing out unsafe guard).
        let mut bp = Mock {
            reply: Some(riding_frame(45)),
            ..Mock::default()
        };
        let mut bench = FullApp::<lcm_core::PintV, true>::new(&mut bp);
        assert_eq!(
            bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        bp.reply = Some(bench_reply);
        for _ in 0..2 {
            assert_eq!(
                bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
                FullAppStep::Continue
            );
        }
        // Only a fresh parked sample clears the riding guard.
        bp.reply = Some(parked_frame());
        assert_eq!(
            bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        bp.reply = Some(bench_reply);
        assert_eq!(
            bench.step(&mut bp, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::EnterOta
        );
    }

    #[test]
    fn scheduled_imu_tick_does_not_complete_button_shutdown_hold() {
        let mut p = Mock {
            reply: Some(parked_frame()),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        // Arm shutdown hold with a released tick (tick 1).
        p.button = false;
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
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
                FullAppStep::Continue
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
            FullAppStep::Continue
        );
        // Releasing the button ON an IMU tick must cancel the 30-sample hold immediately,
        // so pressing again on the very next parked tick does NOT shut down.
        app.tick = 7;
        p.button = false;
        p.reply = None;
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
        p.button = true;
        p.reply = Some(parked_frame());
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );

        // Pressing the button ON an IMU tick during ShuttingDown must immediately cancel idle shutdown.
        let mut idle_app = FullApp::<lcm_core::PintV, false>::new(&mut p);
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
            FullAppStep::Continue
        );
        assert_eq!(idle_app.idle.mode(), IdleMode::Active);
    }

    #[test]
    fn eeprom_mirror_updates_inactive_slot_first_preserving_valid_record() {
        struct OrderMock {
            writes: [u16; 8],
            write_len: usize,
            fail_first: bool,
            reply: Option<[u8; 24]>,
            button: bool,
            backup_seed: [u8; PREFS_BYTES],
        }
        impl FullPlatform for OrderMock {
            fn pet_watchdog(&mut self) {}
            fn exchange_uart_frame(&mut self, _: &[u8], rx: &mut [u8]) -> Option<usize> {
                let bytes = self.reply?;
                let len = usize::from(bytes[1]) + 5;
                rx[..len].copy_from_slice(&bytes[..len]);
                Some(len)
            }
            fn set_headlights(&mut self, _: Headlight) {}
            fn set_buzzer(&mut self, _: bool) {}
            fn set_status_led(&mut self, _: bool) {}
            fn delay_ms(&mut self, _: u32) {}
            fn send_uart_frame(&mut self, _: &[u8]) {}
            fn show_pixels(&mut self, _: &[[u8; 3]; 10]) {}
            fn read_adc_channels(&mut self) -> Option<(u16, u16)> {
                None
            }
            fn read_eeprom(&mut self, offset: u16, bytes: &mut [u8]) -> bool {
                if offset == PREFS_BACKUP_OFFSET && bytes.len() == PREFS_BYTES {
                    bytes.copy_from_slice(&self.backup_seed);
                    return true;
                }
                false
            }
            fn write_eeprom(&mut self, offset: u16, _: &[u8]) -> bool {
                self.writes[self.write_len] = offset;
                self.write_len += 1;
                !(self.fail_first && self.write_len == 1)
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
        let mut backup_seed = [0u8; PREFS_BYTES];
        Preferences::defaults().encode_into(&mut backup_seed);
        let mut mock = OrderMock {
            writes: [0; 8],
            write_len: 0,
            fail_first: true,
            reply: Some(parked_frame()),
            button: false,
            backup_seed,
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut mock);
        // Active slot is Backup; first write must target Primary (inactive) so Backup stays untouched on failure!
        app.dirty_retries = 2;
        let _ = app.step(&mut mock, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(&mock.writes[..mock.write_len], &[PREFS_PRIMARY_OFFSET]);
        // Retry succeeds on Primary (flips active to Primary) then writes Backup.
        let _ = app.step(&mut mock, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(
            &mock.writes[..mock.write_len],
            &[
                PREFS_PRIMARY_OFFSET,
                PREFS_PRIMARY_OFFSET,
                PREFS_BACKUP_OFFSET
            ]
        );
    }

    #[test]
    fn charge_reporting_is_enabled_on_adv2_and_suppressed_on_pintv() {
        let mut pintv_mock = Mock {
            reply: Some(parked_frame()),
            adc: Some((1_600, 2_000)),
            ..Mock::default()
        };
        let mut pintv = FullApp::<lcm_core::PintV, false>::new(&mut pintv_mock);
        let _ = pintv.step(&mut pintv_mock, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(pintv_mock.tx, 0);

        let mut adv2_mock = Mock {
            reply: Some(parked_frame()),
            adc: Some((3_000, 2_000)),
            ..Mock::default()
        };
        let mut adv2 = FullApp::<lcm_core::Adv2, false>::new(&mut adv2_mock);
        let _ = adv2.step(&mut adv2_mock, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(adv2_mock.tx, 1);
    }
}
