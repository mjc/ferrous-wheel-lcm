//! Hardware independent controller for the combined Refloat light module.
#![forbid(unsafe_code)]

use core::num::NonZeroU8;

use crate::{
    app::LOOP_DELAY_MS,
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
    relay::{RelayCommand, decode_relay_payload},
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

const MAX_EEPROM_RETRIES: u8 = 3;
const HIGH_DUTY_DISPLAY_PCT: u8 = 75;

/// Combined Stage 1 + user application state machine.
pub struct FullApp<B: BoardProfile, const BENCH_OTA: bool> {
    _board: core::marker::PhantomData<B>,
    link: Link,
    display: Display,
    animator: Animator,
    battery: BatteryEstimator,
    curve: Option<CustomCurve>,
    prefs: Preferences,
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
    lifted: bool,
    rolled_on_side: bool,
    tick: u8,
    preview: u8,
    muted: bool,
}

impl<B: BoardProfile, const BENCH_OTA: bool> FullApp<B, BENCH_OTA> {
    /// Load stored preferences and initialize all application state.
    #[must_use]
    pub fn new<P: FullPlatform>(platform: &mut P) -> Self {
        let mut raw = [0xff; PREFS_BYTES];
        let prefs = if platform.read_eeprom(0, &mut raw) {
            Preferences::decode(&raw).unwrap_or_else(Preferences::defaults)
        } else {
            Preferences::defaults()
        };
        let curve_offset = u16::try_from(PREFS_BYTES).unwrap_or(u16::MAX);
        let mut curve_raw = [0xff; CustomCurve::SERIALIZED_LEN];
        let curve = if platform.read_eeprom(curve_offset, &mut curve_raw) {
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
            lifted: false,
            rolled_on_side: false,
            tick: 0,
            preview: 0,
            muted: false,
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
        if let Some(n) = platform.exchange_uart_frame(tx, rx)
            && n <= rx.len()
            && let Some(payload) = parse_short_frame(&rx[..n])
        {
            if is_control_payload(payload, &ENTER_OTA_FRAME)
                || is_control_payload(payload, &BENCH_REBOOT_FRAME)
            {
                if self
                    .telemetry
                    .is_some_and(|t| t.is_safe_parked_for_shutdown())
                    || BENCH_OTA
                {
                    return FullAppStep::EnterOta;
                }
            } else if let Some(command) = decode_relay_payload(payload) {
                relay_action = self.apply_relay(command);
            } else if imu_poll {
                if let Some(sample) = ImuSample::decode_payload(payload) {
                    self.lifted = ImuOrientation::is_lifted(sample);
                    self.rolled_on_side = self.orientation.is_rolled_on_side(sample);
                }
            } else if let Ok(Some(t)) = self.link.receive_body(payload) {
                self.telemetry = Some(t);
            }
        }
        match relay_action {
            RelayAction::EnterOta => return FullAppStep::EnterOta,
            RelayAction::Shutdown => return FullAppStep::Shutdown,
            RelayAction::Continue => {}
        }

        let pressed = platform.button_pressed();
        let gesture = self.gestures.sample(pressed).event;
        let locked = self.telemetry.is_some_and(is_disabled_refloat);
        let safe = self
            .telemetry
            .is_some_and(|t| t.is_safe_parked_for_shutdown());
        let (left, right) = self.telemetry.map_or_else(
            || platform.footpads(),
            |t| match t.pads {
                FootpadState::None => (false, false),
                FootpadState::Left => (true, false),
                FootpadState::Right => (false, true),
                FootpadState::Both => (true, true),
            },
        );
        let evidence = if safe {
            ShutdownEvidence::Parked
        } else if self.telemetry.is_some() {
            ShutdownEvidence::Unsafe
        } else {
            ShutdownEvidence::Missing
        };
        let mode = if self.prefs.idle_timeout_enabled {
            self.idle.update(pressed, evidence)
        } else {
            IdleMode::Active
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
                let _ = self.shutdown.update::<BENCH_OTA>(pressed, evidence);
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
            Some(GestureEvent::QuadClick) if safe => {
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
            Some(GestureEvent::LongHoldTick) => {
                if self.shutdown.update::<BENCH_OTA>(true, evidence) {
                    return FullAppStep::Shutdown;
                }
            }
            _ => {
                let _ = self.shutdown.update::<BENCH_OTA>(pressed, evidence);
            }
        }
        if self.menu.is_active() {
            let out = self.menu.update(
                &mut self.prefs,
                MenuInput {
                    click: gesture == Some(GestureEvent::SingleClick),
                    left_pad: left,
                    right_pad: right,
                    parked: safe,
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

        let charge_state = if let Some((charge_adc, batt_adc)) = platform.read_adc_channels() {
            let sample = self.charging.sample(charge_adc, batt_adc);
            if let Some(frame) = sample.report {
                platform.send_uart_frame(&frame);
            }
            sample.state
        } else {
            self.charging.state()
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

        if mode == IdleMode::Off {
            platform.show_pixels(&[[0; 3]; 10]);
            platform.set_headlights(Headlight::OFF);
            platform.set_buzzer(true);
            platform.delay_ms(80);
            platform.set_buzzer(false);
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
            self.telemetry.is_some_and(|t| t.fault.is_some()),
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
        if self.dirty_retries != 0 {
            let mut raw = [0; PREFS_BYTES];
            self.prefs.encode_into(&mut raw);
            if platform.write_eeprom(0, &raw) {
                self.dirty_retries = 0;
            } else {
                self.dirty_retries -= 1;
            }
        }
        platform.delay_ms(LOOP_DELAY_MS);
        FullAppStep::Continue
    }

    fn apply_relay(&mut self, command: RelayCommand) -> RelayAction {
        let safe = self
            .telemetry
            .is_some_and(|t| t.is_safe_parked_for_shutdown());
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
            RelayCommand::EnterOta if safe || BENCH_OTA => return RelayAction::EnterOta,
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
            if offset == 0 && bytes.len() == PREFS_BYTES {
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
    fn framed_remote_shutdown_is_park_guarded_and_enter_ota_is_exhaustive() {
        let mut p = Mock {
            reply: Some(frame(&[9])),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Shutdown
        );
        let mut bench = FullApp::<lcm_core::PintV, true>::new(&mut p);
        p.reply = Some(frame(&[10]));
        assert_eq!(
            bench.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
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
            reply: Some(frame(
                parse_short_frame(&ENTER_OTA_FRAME).expect("valid OTA control frame"),
            )),
            ..Mock::default()
        };
        let mut parked = FullApp::<lcm_core::PintV, false>::new(&mut p);
        parked.telemetry = Some(safe_telemetry());
        assert_eq!(
            parked.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::EnterOta
        );

        let mut riding = safe_telemetry();
        riding.source = Source::Refloat {
            state: lcm_core::RefloatState::Running,
            handtest: false,
            brightness: None,
        };
        riding.motion = Motion::Riding {
            duty: 40,
            inverted: false,
        };
        let mut unsafe_app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        unsafe_app.telemetry = Some(riding);
        assert_eq!(
            unsafe_app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
    }

    #[test]
    fn multi_click_shortcuts_toggle_cycle_mute_menu_and_factory_reset() {
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());

        click_sequence(&mut app, &mut p, 1);
        assert!(!app.prefs.enable_headlights);
        assert_eq!(p.eeprom_writes, 1);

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
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let mut disabled = safe_telemetry();
        disabled.source = Source::Refloat {
            state: lcm_core::RefloatState::Disabled,
            handtest: false,
            brightness: None,
        };
        app.telemetry = Some(disabled);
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
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
        let remote = LcmBrightness::new(
            Percent::try_new(70).unwrap(),
            Percent::try_new(60).unwrap(),
            Percent::try_new(30).unwrap(),
        );
        app.brightness.observe_remote(Some(remote));
        click_sequence(&mut app, &mut p, 2);
        let local = app.brightness.brightness();
        assert_ne!(local, Some(remote));
        app.brightness.observe_remote(Some(remote));
        assert_eq!(app.brightness.baseline(), Some(remote));
        assert_eq!(app.brightness.brightness(), local);
        let changed = LcmBrightness::new(
            Percent::try_new(71).unwrap(),
            Percent::try_new(61).unwrap(),
            Percent::try_new(31).unwrap(),
        );
        app.brightness.observe_remote(Some(changed));
        assert_eq!(app.brightness.brightness(), Some(changed));
    }

    #[test]
    fn idle_timeout_tracks_all_tiers_and_can_be_disabled() {
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
        for tick in 1..=crate::power::IDLE_SHUTDOWN_AT {
            let step = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            if tick == crate::power::IDLE_DEFAULT_AT {
                assert_eq!(app.idle.mode(), IdleMode::Default);
            } else if tick == crate::power::IDLE_DOZING_AT {
                assert_eq!(app.idle.mode(), IdleMode::Dozing);
            } else if tick == crate::power::IDLE_SHUTDOWN_AT {
                assert_eq!(app.idle.mode(), IdleMode::ShuttingDown);
                assert_eq!(step, FullAppStep::Continue);
            }
        }
        let mut saw_shutdown = false;
        for _ in 0..crate::power::IDLE_SHUTDOWN_WARN_TICKS {
            let step = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            if app.idle.mode() == IdleMode::Off {
                assert_eq!(step, FullAppStep::Shutdown);
                saw_shutdown = true;
            }
        }
        assert!(
            saw_shutdown,
            "idle timer must reach Off and return Shutdown"
        );

        let mut no_timeout = FullApp::<lcm_core::PintV, false>::new(&mut p);
        no_timeout.prefs.idle_timeout_enabled = false;
        no_timeout.telemetry = Some(safe_telemetry());
        for _ in 0..crate::power::IDLE_OFF_AT + 1 {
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
            adc: Some((1_600, 1_000)),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.prefs.enable_status_leds = true;
        app.telemetry = Some(safe_telemetry());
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
        use lcm_core::{RefloatState, Source};
        let mut p = Mock {
            reply: Some(frame(&[9])),
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let mut riding = safe_telemetry();
        riding.source = Source::Refloat {
            state: RefloatState::Running,
            handtest: false,
            brightness: None,
        };
        riding.motion = Motion::Riding {
            duty: 30,
            inverted: false,
        };
        app.telemetry = Some(riding);
        assert_eq!(
            app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]),
            FullAppStep::Continue
        );
    }
    #[test]
    fn refloat_telemetry_updates_remote_brightness_baseline() {
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        let mut telemetry = safe_telemetry();
        let brightness = LcmBrightness::new(
            Percent::try_new(80).unwrap(),
            Percent::try_new(60).unwrap(),
            Percent::try_new(40).unwrap(),
        );
        telemetry.source = Source::Refloat {
            state: lcm_core::RefloatState::FaultStartup,
            handtest: false,
            brightness: Some(brightness),
        };
        app.telemetry = Some(telemetry);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(app.brightness.baseline(), Some(brightness));
    }
    #[test]
    fn framed_imu_suppresses_lifted_light_and_tracks_side_roll() {
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
        let payload = imu_payload(0x3fc9_0fdb, 0x3fc9_0fdb);
        for _ in 0..7 {
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        p.reply = Some(frame(&payload));
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert!(app.lifted);
        assert_eq!(app.fader.target(), Headlight::OFF);
        for _ in 0..3 {
            for _ in 0..7 {
                let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            }
            p.reply = Some(frame(&payload));
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert!(app.rolled_on_side);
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
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
        for index in 0..crate::power::IDLE_OFF_AT {
            let step = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
            if index + 1 == crate::power::IDLE_OFF_AT {
                assert_eq!(step, FullAppStep::Shutdown);
            }
        }
    }
    #[test]
    fn local_gesture_toggles_headlights_and_opens_menu() {
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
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
        let mut p = Mock::default();
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);

        // Default Idle effect is Effect::Battery: must match Display::render real SOC gauge.
        let mut parked = safe_telemetry();
        parked.decivolts = lcm_core::Decivolts::try_new(560).unwrap();
        let expected_battery = Display::default().render(Board::PintV, &parked).pixels;
        app.telemetry = Some(parked);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(p.pixels, expected_battery);

        // Active footpads must win over a decorative Idle/Ride animation (Rainbow).
        app.prefs.set_animation(AnimSlot::Idle, Effect::Rainbow);
        app.prefs.set_animation(AnimSlot::Ride, Effect::Rainbow);
        let mut with_pad = safe_telemetry();
        with_pad.pads = FootpadState::Left;
        let expected_pad = Display::default().render(Board::PintV, &with_pad).pixels;
        app.telemetry = Some(with_pad);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(p.pixels, expected_pad);

        // High riding duty (>= 75%) must win over Rainbow ride animation.
        let mut high_duty = safe_telemetry();
        high_duty.motion = Motion::Riding {
            duty: 85,
            inverted: false,
        };
        let expected_duty = Display::default().render(Board::PintV, &high_duty).pixels;
        app.telemetry = Some(high_duty);
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        assert_eq!(p.pixels, expected_duty);
    }

    #[test]
    fn failed_eeprom_write_stops_retrying_after_bound() {
        let mut p = Mock {
            fail_eeprom_writes: true,
            ..Mock::default()
        };
        let mut app = FullApp::<lcm_core::PintV, false>::new(&mut p);
        app.telemetry = Some(safe_telemetry());
        click_sequence(&mut app, &mut p, 1);
        for _ in 0..10 {
            let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
        }
        assert_eq!(p.eeprom_writes, usize::from(MAX_EEPROM_RETRIES));
        assert!(p.last_eeprom_write.is_none());
    }
}
