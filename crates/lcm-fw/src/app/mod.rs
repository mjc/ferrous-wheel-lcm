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
// One in eight frames is reserved for orientation, including counter wrap.
const IMU_PERIOD: u8 = 8;
const _: () = assert!(IMU_PERIOD.is_power_of_two());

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
    /// Drain UART and reset into bootloader.
    fn enter_ota(&mut self);
    /// Turn off PWM and release the power latch permanently.
    fn power_off(&mut self) -> !;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Poll {
    Telemetry(ShutdownEvidence),
    Imu,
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
    #[inline(never)]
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
    #[inline(never)]
    pub fn step<P: Platform>(&mut self, platform: &mut P, rx: &mut [u8]) -> AppAction {
        platform.pet_watchdog();
        self.tick = self.tick.wrapping_add(1);
        let poll = self.poll(platform, rx);
        let pressed = platform.button_pressed();
        let input = self.telemetry.fresh_input();
        let evidence = match poll {
            Poll::EnterOta => {
                self.store.flush(platform);
                return AppAction::EnterOta;
            }
            Poll::Shutdown => return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS),
            Poll::Imu => {
                self.shutdown.observe_button_without_poll(pressed);
                None
            }
            Poll::Telemetry(evidence) => {
                if self
                    .shutdown
                    .update(pressed, evidence, self.telemetry.allows_missing_shutdown())
                {
                    return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
                }
                Some(evidence)
            }
        };
        let safe = input.access.allows_parked_actions();
        let mode = match evidence {
            _ if !self.store.prefs.idle_timeout_enabled => IdleMode::Active,
            None => self.idle.observe_imu_slot(pressed, safe),
            Some(sample) => self.idle.update(pressed, sample),
        };
        let gesture = self.gestures.sample(pressed).event;
        let (tone, menu_status) = self.handle_gestures_and_menu(gesture, input);
        self.render(platform, input, mode, menu_status, tone);
        if mode == IdleMode::Off && evidence == Some(ShutdownEvidence::Parked) {
            return self.shutdown_outputs(platform, 80);
        }
        self.store.flush(platform);
        platform.finish_frame();
        AppAction::Continue
    }

    #[inline(never)]
    fn poll(&mut self, platform: &mut impl Platform, rx: &mut [u8]) -> Poll {
        let imu_poll = self.tick.is_multiple_of(IMU_PERIOD);
        let tx = if imu_poll {
            &COMM_GET_IMU_DATA_FRAME[..]
        } else {
            self.telemetry.request(B::BOARD)
        };
        let frame = platform
            .exchange_uart_frame(tx, rx)
            .and_then(|n| rx.get(..n));
        // Both constants include framing and CRC. Accept only an exact packet.
        if let Some(frame) = frame
            && (same_frame(frame, &ENTER_OTA_FRAME)
                || (BENCH_OTA && same_frame(frame, &BENCH_REBOOT_FRAME)))
        {
            if self.telemetry.allows_enter_ota::<BENCH_OTA>() {
                return Poll::EnterOta;
            }
            // Keep the riding guard on rejected control frames.
            if imu_poll {
                return Poll::Imu;
            }
            return Poll::Telemetry(ShutdownEvidence::Missing);
        }
        let payload = frame.and_then(parse_short_frame);
        if imu_poll {
            self.imu.observe(payload);
            return Poll::Imu;
        }
        let (evidence, command) = self.telemetry.observe_poll(payload);
        if let Some(sample) = self.telemetry.fresh_current() {
            self.lighting.observe_sample(B::BOARD, sample);
        }
        match command {
            Some(command) => self.apply_relay(command, evidence),
            None => Poll::Telemetry(evidence),
        }
    }

    #[inline(never)]
    fn render(
        &mut self,
        platform: &mut impl Platform,
        input: FreshInput,
        mode: IdleMode,
        menu_status: MenuStatus,
        mut tone: Option<ToneId>,
    ) {
        let safe = input.access.allows_parked_actions();
        let current = self.telemetry.current();
        self.lighting.render(
            platform,
            LightingInput {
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
        if current.is_some() && mode == IdleMode::ShuttingDown && self.tick.is_multiple_of(8) {
            tone = Some(ToneId::Shutdown);
        }

        if mode == IdleMode::Off {
            return;
        }
        let duty = if self.store.prefs.enable_duty_alerts {
            current.map_or(0, |t| match t.motion {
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
                    IdleMode::Active | IdleMode::Parked | IdleMode::Dozing => current.is_some(),
                },
        );
    }

    fn shutdown_outputs<P: Platform>(&mut self, platform: &mut P, chirp_ms: u32) -> AppAction {
        platform.show_pixels(&[[0; 3]; BAR_PIXELS]);
        platform.set_headlights(Headlight::OFF);
        platform.set_buzzer(true);
        platform.delay_ms(chirp_ms);
        platform.set_buzzer(false);
        self.store.flush(platform);
        AppAction::Shutdown
    }

    fn handle_gestures_and_menu(
        &mut self,
        gesture: Option<GestureEvent>,
        input: FreshInput,
    ) -> (Option<ToneId>, MenuStatus) {
        let safe = input.access.allows_parked_actions();
        let stationary_pads = input.access.stationary_pads();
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
                self.toggle_headlights();
                tone = Some(ToneId::Ack);
            }
            Some(GestureEvent::DoubleClick) if safe => {
                self.cycle_preset();
            }
            Some(GestureEvent::TripleClick) => {
                self.muted = !self.muted;
                tone = Some(if self.muted {
                    ToneId::MuteOn
                } else {
                    ToneId::MuteOff
                });
            }
            Some(GestureEvent::QuadClick) if stationary_pads.is_some() => {
                if self.menu.is_active() {
                    self.menu.close();
                } else {
                    let _ = self.menu.update(
                        &mut self.store.prefs,
                        MenuInput {
                            click: true,
                            stationary_pads,
                        },
                    );
                }
            }
            Some(GestureEvent::PentaClick) if safe => {
                self.reset_preferences();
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
                    stationary_pads,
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

    fn cycle_preset(&mut self) {
        self.store.prefs.headlight_preset = self.store.prefs.headlight_preset.next();
        let pct = self.store.prefs.headlight_preset.percent();
        self.lighting.preview_preset(pct);
        self.store.mark_dirty();
    }

    fn toggle_headlights(&mut self) {
        self.store.prefs.enable_headlights = !self.store.prefs.enable_headlights;
        self.store.mark_dirty();
    }

    #[inline(never)]
    fn reset_preferences(&mut self) {
        self.store.prefs = Preferences::defaults();
        self.store.mark_dirty();
    }

    #[inline(never)]
    fn apply_relay(&mut self, command: RelayCommand, evidence: ShutdownEvidence) -> Poll {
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
                self.toggle_headlights();
            }
            RelayCommand::CyclePreset => {
                self.cycle_preset();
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
            RelayCommand::RemoteShutdown if safe => return Poll::Shutdown,
            RelayCommand::EnterOta if safe => return Poll::EnterOta,
            RelayCommand::FactoryReset if safe => {
                self.reset_preferences();
            }
            RelayCommand::RemoteShutdown | RelayCommand::EnterOta | RelayCommand::FactoryReset => {}
        }
        Poll::Telemetry(evidence)
    }
}

// Slice equality links a general memcmp on Cortex-M0.
fn same_frame(frame: &[u8], expected: &[u8]) -> bool {
    frame.len() == expected.len() && frame.iter().zip(expected).all(|(a, b)| a == b)
}
