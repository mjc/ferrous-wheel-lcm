//! Hardware-independent controller for the light module.
#![forbid(unsafe_code)]

mod eeprom_prefs;
mod lighting;
#[cfg(test)]
mod tests;
mod trackers;

use hk32f030m::EepromRegion;

use lcm_core::{
    BoardProfile, Headlight, LcmBrightness, Motion, anim::BAR_PIXELS, imu::COMM_GET_IMU_DATA_FRAME,
    prefs::Preferences, relay::RelayCommand,
};
use lcm_protocol::{BENCH_REBOOT_FRAME, update::ENTER_OTA_FRAME};
use vesc_protocol::parse_short_frame;

use self::eeprom_prefs::PrefsStore;
use self::lighting::{Lighting, LightingInput};
use self::trackers::{FreshInput, ImuTracker, TelemetryTracker};
use crate::{
    buzzer::{BuzzerEngine, ToneId},
    input::{GestureEvent, GestureRecognizer},
    menu::{MenuCategory, MenuFeedback, MenuInput, MenuStatus, SettingsMenu},
    power::{IdleMode, IdleTimer, Shutdown, ShutdownEvidence},
};

const SHUTDOWN_CHIRP_MS: u32 = 50;
const STALE_TIMEOUT_TICKS: u8 = 20;

/// Actions the board loop must perform after one application tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppAction {
    /// Continue foreground processing.
    #[default]
    Continue,
    /// Release the board power latch after guarded shutdown.
    Shutdown,
    /// Soft reset into bootloader OTA recovery.
    EnterOta,
}

/// Narrow hardware boundary used by [`App`].
pub trait Platform {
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
    /// Wait out the part of the current period left after polling the ESC.
    /// A simulated exchange takes no time unless the platform overrides this.
    fn finish_frame(&mut self) {
        self.delay_ms(crate::power::IDLE_TICK_MS);
    }
    /// Wait for a fixed interval, independent of the current frame.
    fn delay_ms(&mut self, ms: u32);
    /// Write ten RGB status pixels.
    fn show_pixels(&mut self, pixels: &[[u8; 3]; 10]);
    /// Platform-specific failure when storing a record.
    type WriteError;
    /// Read one fixed-size image, or return None when storage is unavailable.
    fn read_eeprom<const N: usize>(&mut self, region: EepromRegion<N>) -> Option<[u8; N]>;
    /// Store a complete image at its validated location.
    ///
    /// # Errors
    /// Returns the platform error if writing or verification fails.
    fn write_eeprom<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        data: &[u8; N],
    ) -> Result<(), Self::WriteError>;
    /// Read normalized active-low button state.
    fn button_pressed(&self) -> bool;
    /// Read local left and right footpad state.
    fn footpads(&self) -> (bool, bool);
    /// Drain UART and reset into bootloader.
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

/// Combined app + user application state machine.
pub struct App<B: BoardProfile, const BENCH_OTA: bool> {
    _board: core::marker::PhantomData<B>,
    telemetry: TelemetryTracker,
    imu: ImuTracker,
    lighting: Lighting,
    store: PrefsStore,
    gestures: GestureRecognizer,
    menu: SettingsMenu,
    idle: IdleTimer,
    shutdown: Shutdown,
    buzzer: BuzzerEngine,
    tick: u8,
    muted: bool,
}

impl<B: BoardProfile, const BENCH_OTA: bool> App<B, BENCH_OTA> {
    /// Load stored preferences (falling back to the mirrored backup slot if
    /// power dropped mid-write) and initialize all application state.
    #[must_use]
    pub fn new<P: Platform>(platform: &mut P) -> Self {
        let (store, curve) = PrefsStore::load(platform);
        Self {
            _board: core::marker::PhantomData,
            telemetry: TelemetryTracker::new(),
            imu: ImuTracker::new(),
            lighting: Lighting::new(curve),
            store,
            gestures: GestureRecognizer::new(),
            menu: SettingsMenu::new(),
            idle: IdleTimer::new(),
            shutdown: Shutdown::default(),
            buzzer: BuzzerEngine::new(),
            tick: 0,
            muted: false,
        }
    }

    /// Process one foreground tick and return any terminal board action.
    pub fn step<P: Platform>(&mut self, platform: &mut P, rx: &mut [u8]) -> AppAction {
        platform.pet_watchdog();
        self.tick = self.tick.wrapping_add(1);
        let imu_poll = self.tick & 7 == 0;
        let tx = if imu_poll {
            &COMM_GET_IMU_DATA_FRAME[..]
        } else {
            self.telemetry.request(B::BOARD)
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
            if self.telemetry.allows_enter_ota::<BENCH_OTA>() {
                self.store.flush(platform);
                return AppAction::EnterOta;
            }
            // Do NOT expire a fresh riding guard on repeated rejected control frames.
        } else if imu_poll {
            self.imu.observe(payload);
        } else {
            let (observed, relay) = self.telemetry.observe_poll(payload);
            evidence = observed;
            if let Some(command) = relay {
                relay_action = self.apply_relay(command, evidence);
            }
        }
        match relay_action {
            RelayAction::EnterOta => {
                self.store.flush(platform);
                return AppAction::EnterOta;
            }
            RelayAction::Shutdown => {
                self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
                return AppAction::Shutdown;
            }
            RelayAction::Continue => {}
        }

        let pressed = platform.button_pressed();
        if imu_poll {
            self.shutdown.observe_button_without_poll(pressed);
        } else if self.shutdown.update::<BENCH_OTA>(pressed, evidence) {
            self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
            return AppAction::Shutdown;
        }

        let gesture = self.gestures.sample(pressed).event;
        let input = self.telemetry.fresh_input(|| platform.footpads());
        let safe = input.access.allows_parked_actions();
        let mode = if !self.store.prefs.idle_timeout_enabled {
            IdleMode::Active
        } else if imu_poll {
            self.idle.observe_imu_slot(pressed, safe)
        } else {
            self.idle.update(pressed, evidence)
        };
        let (mut tone, menu_status) = self.handle_gestures_and_menu(gesture, input);
        let current = self.telemetry.current();
        self.lighting.render(
            platform,
            LightingInput {
                board: B::BOARD,
                telemetry: current,
                prefs: &self.store.prefs,
                mode,
                menu_status,
                safe,
                imu_lifted: self.imu.lifted(),
                imu_rolled_on_side: self.imu.rolled_on_side(),
                tick: self.tick,
            },
        );
        if current.is_some() && mode == IdleMode::ShuttingDown && self.tick & 7 == 0 {
            tone = Some(ToneId::Shutdown);
        }

        if mode == IdleMode::Off && evidence == ShutdownEvidence::Parked {
            self.shutdown_outputs(platform, 80);
            return AppAction::Shutdown;
        }
        let duty = if self.store.prefs.enable_duty_alerts {
            self.telemetry.current().map_or(0, |t| match t.motion {
                Motion::Riding { duty, .. } => duty,
                Motion::Parked { .. } => 0,
            })
        } else {
            0
        };
        let buzz = self.buzzer.step(
            duty,
            self.store.prefs.duty_alert_pct,
            input.fault,
            self.muted || !self.store.prefs.enable_beep,
            tone,
        );
        platform.set_buzzer(buzz);
        platform.set_status_led(
            self.store.prefs.enable_status_leds
                && match mode {
                    IdleMode::ShuttingDown => self.tick & 4 == 0,
                    IdleMode::Off => false,
                    IdleMode::Active | IdleMode::Parked | IdleMode::Dozing => {
                        self.telemetry.current().is_some()
                    }
                },
        );
        self.store.flush(platform);
        platform.finish_frame();
        AppAction::Continue
    }

    fn shutdown_outputs<P: Platform>(&mut self, platform: &mut P, chirp_ms: u32) {
        platform.show_pixels(&[[0; 3]; BAR_PIXELS]);
        platform.set_headlights(Headlight::OFF);
        platform.set_buzzer(true);
        platform.delay_ms(chirp_ms);
        platform.set_buzzer(false);
        self.store.flush(platform);
    }

    fn handle_gestures_and_menu(
        &mut self,
        gesture: Option<GestureEvent>,
        input: FreshInput,
    ) -> (Option<ToneId>, MenuStatus) {
        let safe = input.access.allows_parked_actions();
        let menu_parked = input.access.allows_menu();
        let (left, right) = input.pads;
        let mut tone = None;
        let mut menu_status = MenuStatus::Closed;
        match gesture {
            Some(
                GestureEvent::SingleClick
                | GestureEvent::DoubleClick
                | GestureEvent::TripleClick
                | GestureEvent::QuadClick
                | GestureEvent::PentaClick,
            ) if input.locked => {
                tone = Some(ToneId::LockInhibited);
            }
            Some(GestureEvent::SingleClick) if safe && !self.menu.is_active() => {
                self.store.prefs.enable_headlights = !self.store.prefs.enable_headlights;
                self.store.mark_dirty();
                tone = Some(ToneId::Ack);
            }
            Some(GestureEvent::DoubleClick) if safe => {
                self.store.prefs.headlight_preset = self.store.prefs.headlight_preset.next();
                let pct = self.store.prefs.headlight_preset.percent();
                self.lighting.preview_preset(pct);
                self.store.mark_dirty();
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
                        &mut self.store.prefs,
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
                self.store.prefs = Preferences::defaults();
                self.store.mark_dirty();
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
                &mut self.store.prefs,
                MenuInput {
                    click: gesture == Some(GestureEvent::SingleClick),
                    left_pad: left,
                    right_pad: right,
                    parked: menu_parked,
                },
            );
            menu_status = out.status;
            if out.dirty {
                self.store.mark_dirty();
                let brightness_changed = match out.status {
                    MenuStatus::Open {
                        category: MenuCategory::HeadlightPreset | MenuCategory::StatusBrightness,
                        ..
                    } => true,
                    MenuStatus::Closed | MenuStatus::Open { .. } => false,
                };
                if brightness_changed {
                    let pct = self.store.prefs.headlight_preset.percent();
                    self.lighting.set_local_brightness(LcmBrightness::new(
                        pct,
                        pct,
                        self.store.prefs.status_brightness,
                    ));
                }
            }
            tone = match out.feedback {
                Some(MenuFeedback::Enter | MenuFeedback::Tick) => Some(ToneId::MenuTick),
                Some(MenuFeedback::Confirm) => Some(ToneId::MenuConfirm),
                Some(MenuFeedback::Exit) | None => tone,
            };
        }
        (tone, menu_status)
    }

    fn apply_relay(&mut self, command: RelayCommand, evidence: ShutdownEvidence) -> RelayAction {
        let safe = evidence == ShutdownEvidence::Parked;
        match command {
            RelayCommand::SetHeadlightBrightness(v) => {
                self.store.prefs.headlight_brightness = v;
                self.lighting.set_local_brightness(LcmBrightness::new(
                    v,
                    v,
                    self.store.prefs.status_brightness,
                ));
                self.store.mark_dirty();
            }
            RelayCommand::SetStatusBrightness(v) => {
                self.store.prefs.status_brightness = v;
                let pct = self.store.prefs.headlight_preset.percent();
                self.lighting
                    .set_local_brightness(LcmBrightness::new(pct, pct, v));
                self.store.mark_dirty();
            }
            RelayCommand::ToggleHeadlights => {
                self.store.prefs.enable_headlights = !self.store.prefs.enable_headlights;
                self.store.mark_dirty();
            }
            RelayCommand::CyclePreset => {
                self.store.prefs.headlight_preset = self.store.prefs.headlight_preset.next();
                let pct = self.store.prefs.headlight_preset.percent();
                self.lighting.preview_preset(pct);
                self.store.mark_dirty();
            }
            RelayCommand::SetMute(v) => self.muted = v,
            RelayCommand::ToggleMute => self.muted = !self.muted,
            RelayCommand::SetAnimation { slot, effect } => {
                self.store.prefs.set_animation(slot, effect);
                self.store.mark_dirty();
            }
            RelayCommand::SetPersonalColor(v) => {
                self.store.prefs.personal_color_hue = v;
                self.store.mark_dirty();
            }
            RelayCommand::RemoteShutdown if safe => return RelayAction::Shutdown,
            RelayCommand::EnterOta if safe => return RelayAction::EnterOta,
            RelayCommand::FactoryReset if safe => {
                self.store.prefs = Preferences::defaults();
                self.store.mark_dirty();
            }
            RelayCommand::RemoteShutdown | RelayCommand::EnterOta | RelayCommand::FactoryReset => {}
        }
        RelayAction::Continue
    }
}

fn is_control_payload(payload: &[u8], frame: &[u8]) -> bool {
    match parse_short_frame(frame) {
        Some(expected) => {
            expected.len() == payload.len() && expected.iter().zip(payload).all(|(&a, &b)| a == b)
        }
        None => false,
    }
}
