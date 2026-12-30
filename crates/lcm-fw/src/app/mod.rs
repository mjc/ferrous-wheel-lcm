//! Hardware-independent controller for the light module.
#![forbid(unsafe_code)]

mod eeprom_prefs;
mod lighting;
#[cfg(test)]
mod tests;
mod trackers;

use hk32f030m::EepromRegion;

use lcm_core::{
    Board, BoardProfile, Headlight, Motion, anim::BAR_PIXELS, imu::COMM_GET_IMU_DATA_FRAME,
    is_external_shutdown_payload, prefs::Preferences,
};
use lcm_protocol::update::ENTER_OTA_FRAME;
use vesc_protocol::parse_short_frame;

use self::eeprom_prefs::PrefsStore;
use self::lighting::{Lighting, LightingInput};
pub use self::trackers::AdcInputs;
use self::trackers::{ChargeTracker, FreshInput, ImuTracker, TelemetryTracker};
use crate::{
    buzzer::{BUZZER_TICK_MS, BuzzerEngine, BuzzerInput, ToneId},
    input::{GestureEvent, GestureRecognizer, GestureSample},
    menu::{AdjustDir, MenuCategory, MenuFeedback, MenuInput, MenuStatus, SettingsMenu},
    power::{ExternalShutdown, IdleMode, IdleTimer, Shutdown, ShutdownEvidence},
};

const SHUTDOWN_CHIRP_MS: u32 = 50;
// One in eight polls is reserved for orientation, including counter wrap.
const IMU_PERIOD: u8 = 8;
const _: () = assert!(IMU_PERIOD.is_power_of_two());

const POLL_KIND_TELEMETRY: u8 = 0;
const POLL_KIND_IMU: u8 = 1;
const HEADLIGHT_PERIOD_MS: u8 = 20;
const WS2812_PERIOD_MS: u8 = 25;
const ADV2_HEARTBEAT_MS: u16 = 1_000;
const ADV2_HEARTBEAT_ON_MS: u16 = 500;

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
    /// Exchange one bounded short UART frame (used by host tests and simulator).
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
    external_shutdown: ExternalShutdown,
    charge: ChargeTracker,
    buzzer: BuzzerEngine,
    adc: AdcInputs,
    menu_status: MenuStatus,
    pending_tone: Option<ToneId>,
    tick: u8,
    phase: u8,
    buzz_ms: u8,
    headlight_ms: u8,
    ws_ms: u8,
    ws_due: bool,
    hb_ms: u16,
}

impl<B: BoardProfile, const BENCH_OTA: bool> App<B, BENCH_OTA> {
    /// Load stored preferences (falling back to the mirrored backup slot if
    /// power dropped mid-write) and initialize all application state.
    #[must_use]
    pub fn new<P: Platform>(platform: &mut P) -> Self {
        let store = PrefsStore::load(platform);
        Self {
            _board: core::marker::PhantomData,
            telemetry: TelemetryTracker::new(),
            imu: ImuTracker::new(),
            lighting: Lighting::new(),
            store,
            gestures: GestureRecognizer::new(),
            menu: SettingsMenu::new(),
            idle: IdleTimer::new(),
            shutdown: Shutdown::default(),
            external_shutdown: ExternalShutdown::new(),
            charge: ChargeTracker::new(),
            buzzer: BuzzerEngine::new(),
            adc: AdcInputs::default(),
            menu_status: MenuStatus::Closed,
            pending_tone: None,
            tick: 0,
            phase: 0,
            buzz_ms: BUZZER_TICK_MS - 1,
            headlight_ms: HEADLIGHT_PERIOD_MS - 1,
            ws_ms: WS2812_PERIOD_MS - 1,
            ws_due: false,
            hb_ms: 0,
        }
    }

    /// Record the latest sampled `ADC1` footpad and charge-sense voltages.
    pub fn observe_adc(&mut self, adc: AdcInputs) {
        self.adc = adc;
    }

    /// Advance the 7-telemetry / 1-IMU poll schedule and return `(tx_frame, kind)`.
    pub fn next_poll_request(&mut self) -> (&'static [u8], u8) {
        self.tick = self.tick.wrapping_add(1);
        if self.tick.is_multiple_of(IMU_PERIOD) {
            (&COMM_GET_IMU_DATA_FRAME[..], POLL_KIND_IMU)
        } else {
            (self.telemetry.request(B::BOARD), POLL_KIND_TELEMETRY)
        }
    }

    /// Ingest a completed UART reply (or `None` on timeout) for `kind` and
    /// evaluate guarded shutdown, OTA entry, ADV2 external shutdown, and idle timers.
    #[inline(never)]
    pub fn observe_frame<P: Platform>(
        &mut self,
        kind: u8,
        frame: Option<&[u8]>,
        platform: &mut P,
    ) -> AppAction {
        if let Some(bytes) = frame
            && same_frame(bytes, &ENTER_OTA_FRAME)
        {
            if self.telemetry.allows_enter_ota::<BENCH_OTA>() {
                self.store.flush(platform);
                return AppAction::EnterOta;
            }
            // Keep the riding guard on rejected control frames.
            return self.apply_poll_result(kind, None, platform);
        }
        let payload = frame.and_then(parse_short_frame);
        if matches_board_adv2(B::BOARD)
            && let Some(body) = payload
            && is_external_shutdown_payload(body)
        {
            self.external_shutdown.trigger();
            return AppAction::Continue;
        }
        self.apply_poll_result(kind, payload, platform)
    }

    #[inline(never)]
    fn apply_poll_result<P: Platform>(
        &mut self,
        kind: u8,
        payload: Option<&[u8]>,
        platform: &mut P,
    ) -> AppAction {
        let pressed = platform.button_pressed();
        if kind == POLL_KIND_IMU {
            self.imu.observe(payload);
            self.shutdown.observe_button_without_poll(pressed);
            if !self.store.prefs.idle_timeout_enabled || self.menu.is_active() {
                self.idle.pause_for_config();
            } else {
                let safe = self.telemetry.fresh_input().access.allows_parked_actions();
                let _ = self.idle.observe_imu_slot(pressed, safe);
            }
            return AppAction::Continue;
        }

        let evidence = self
            .telemetry
            .observe_poll_with_adc(payload, self.adc.footpads());
        if let Some(sample) = self.telemetry.fresh_current() {
            self.lighting
                .observe_sample(B::BOARD, sample, self.telemetry.last_vesc_battery_pct());
        }
        if self.shutdown.update(pressed, evidence) {
            return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
        }
        let mode = if !self.store.prefs.idle_timeout_enabled || self.menu.is_active() {
            self.idle.pause_for_config();
            IdleMode::Active
        } else {
            self.idle.update(pressed, evidence)
        };
        if mode == IdleMode::Off && evidence == ShutdownEvidence::Parked {
            return self.shutdown_outputs(platform, 80);
        }
        AppAction::Continue
    }

    /// Run one 1 kHz (1 ms) cooperative control tick.
    ///
    /// Services the watchdog, 5 ms button debouncer and gestures, immediate fault
    /// kill, 10 ms buzzer, 20 ms 4-factor headlight fader, ADV2 1 Hz status LED
    /// heartbeat, and UART-idle-gated 40 Hz WS2812 rendering + EEPROM flush.
    #[inline(never)]
    pub fn tick_1ms<P: Platform>(&mut self, platform: &mut P, uart_idle: bool) -> AppAction {
        platform.pet_watchdog();
        self.telemetry.tick_comm_ms(1);

        let raw_pressed = platform.button_pressed();
        if !raw_pressed {
            self.shutdown.observe_button_without_poll(false);
        }
        let sample = self.gestures.sample_ms(raw_pressed);
        let input = self.telemetry.fresh_input();

        if self
            .shutdown
            .immediate_fault_kill(sample.pressed, input.fault)
        {
            return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
        }
        if sample.pressed || self.menu.is_active() || !self.store.prefs.idle_timeout_enabled {
            self.idle.pause_for_config();
        }

        let ext_active = self.external_shutdown.tick_ms(1);
        self.handle_gestures_and_menu(sample, input, 1);

        let mode = self.current_idle_mode();
        let current = self.telemetry.current();

        // 10 ms buzzer engine tick.
        self.buzz_ms += 1;
        if self.buzz_ms >= BUZZER_TICK_MS {
            self.buzz_ms = 0;
            self.step_buzzer(platform, input, mode, ext_active, sample.pressed);
        }

        // 20 ms headlight 4-factor fader & charge dwell tick.
        let mut do_headlights = false;
        self.headlight_ms += 1;
        if self.headlight_ms >= HEADLIGHT_PERIOD_MS {
            self.headlight_ms = 0;
            self.charge.update(
                B::BOARD,
                current,
                self.adc.charge_mv,
                u16::from(HEADLIGHT_PERIOD_MS),
            );
            do_headlights = true;
        }

        // 25 ms (40 Hz) WS2812 render schedule, deferred until UART is idle.
        self.ws_ms += 1;
        if self.ws_ms >= WS2812_PERIOD_MS {
            self.ws_ms = 0;
            self.ws_due = true;
        }
        let do_pixels = uart_idle && self.ws_due;
        if do_pixels {
            self.ws_due = false;
            self.phase = self.phase.wrapping_add(1);
        }

        if do_headlights || do_pixels {
            let light_in = LightingInput {
                telemetry: current,
                prefs: &self.store.prefs,
                mode,
                menu_status: self.menu_status,
                charge_state: self.charge.state(),
                external_shutdown: ext_active,
                comm_timeout_fault: self.telemetry.comm_timeout_fault(),
                safe: input.access.allows_parked_actions(),
                imu_lifted: self.imu.lifted(),
                imu_rolled_on_side: self.imu.rolled_on_side(),
                roll_negative: self.imu.roll_negative(),
                phase: self.phase,
                dt_ms: u16::from(WS2812_PERIOD_MS),
            };
            if do_headlights {
                self.lighting.update_headlights(platform, &light_in);
            }
            if do_pixels {
                self.lighting.render_pixels(platform, &light_in);
            }
        }
        if uart_idle {
            self.store.flush(platform);
        }

        // Status indicator LED (PA1): 1 Hz heartbeat on ADV2, steady on others.
        self.hb_ms += 1;
        if self.hb_ms >= ADV2_HEARTBEAT_MS {
            self.hb_ms = 0;
        }
        platform.set_status_led(self.status_led_on(mode, ext_active, current.is_some()));
        AppAction::Continue
    }

    /// Process one synchronous 76 ms foreground tick (host unit tests and `lcm-sim`).
    #[cfg(not(target_os = "none"))]
    #[inline(never)]
    pub fn step<P: Platform>(&mut self, platform: &mut P, rx: &mut [u8]) -> AppAction {
        platform.pet_watchdog();
        let (tx, kind) = self.next_poll_request();
        let frame_len = platform.exchange_uart_frame(tx, rx);
        let frame = frame_len.and_then(|n| rx.get(..n));
        let action = self.observe_frame(kind, frame, platform);
        if action != AppAction::Continue {
            return action;
        }

        let dt_ms = u16::try_from(crate::power::IDLE_TICK_MS).unwrap_or(76);
        self.telemetry.tick_comm_ms(crate::power::IDLE_TICK_MS);
        let pressed = platform.button_pressed();
        let sample = self.gestures.sample(pressed);
        let input = self.telemetry.fresh_input();

        if self.shutdown.immediate_fault_kill(pressed, input.fault) {
            return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
        }
        let ext_active = self.external_shutdown.tick_ms(dt_ms);
        self.handle_gestures_and_menu(sample, input, dt_ms);

        let mode = self.current_idle_mode();
        let current = self.telemetry.current();
        self.charge
            .update(B::BOARD, current, self.adc.charge_mv, dt_ms);
        self.phase = self.tick;

        let light_in = LightingInput {
            telemetry: current,
            prefs: &self.store.prefs,
            mode,
            menu_status: self.menu_status,
            charge_state: self.charge.state(),
            external_shutdown: ext_active,
            comm_timeout_fault: self.telemetry.comm_timeout_fault(),
            safe: input.access.allows_parked_actions(),
            imu_lifted: self.imu.lifted(),
            imu_rolled_on_side: self.imu.rolled_on_side(),
            roll_negative: self.imu.roll_negative(),
            phase: self.phase,
            dt_ms,
        };
        self.lighting.render(platform, light_in);

        if mode != IdleMode::Off {
            self.step_buzzer(platform, input, mode, ext_active, pressed);
            self.hb_ms = (self.hb_ms.wrapping_add(dt_ms)) % ADV2_HEARTBEAT_MS;
            platform.set_status_led(self.status_led_on(mode, ext_active, current.is_some()));
        }

        self.store.flush(platform);
        platform.finish_frame();
        AppAction::Continue
    }

    fn current_idle_mode(&self) -> IdleMode {
        if !self.store.prefs.idle_timeout_enabled || self.menu.is_active() {
            IdleMode::Active
        } else {
            self.idle.mode()
        }
    }

    fn status_led_on(&self, mode: IdleMode, ext_active: bool, has_telemetry: bool) -> bool {
        if self.menu.is_active() {
            return true;
        }
        if !self.store.prefs.enable_status_leds {
            return false;
        }
        if ext_active || mode == IdleMode::ShuttingDown {
            return self.phase & 4 == 0;
        }
        if mode == IdleMode::Off {
            return false;
        }
        if matches_board_adv2(B::BOARD) {
            self.hb_ms < ADV2_HEARTBEAT_ON_MS
        } else {
            has_telemetry
        }
    }

    #[inline(never)]
    fn step_buzzer<P: Platform>(
        &mut self,
        platform: &mut P,
        input: FreshInput,
        mode: IdleMode,
        ext_active: bool,
        pressed: bool,
    ) {
        let current = self.telemetry.current();
        let mut tone = self.pending_tone.take();
        if (ext_active || (current.is_some() && mode == IdleMode::ShuttingDown))
            && self.phase.is_multiple_of(8)
        {
            tone = Some(ToneId::Shutdown);
        }
        if mode == IdleMode::Off {
            platform.set_buzzer(false);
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
        let buzz = self.buzzer.step_10ms(BuzzerInput {
            duty,
            duty_alert_pct: self.store.prefs.duty_alert_pct,
            flywheel_active: self.telemetry.is_flywheel(),
            fault_active: input.fault,
            lock_alarm_active: input.locked && (pressed || !input.pads.is_clear()),
            force_unmuted: self.menu.is_active(),
            muted: !self.store.prefs.enable_beep,
            trigger: tone,
        });
        platform.set_buzzer(buzz);
    }

    fn shutdown_outputs<P: Platform>(&mut self, platform: &mut P, chirp_ms: u32) -> AppAction {
        let blank = [[0; 3]; BAR_PIXELS];
        platform.show_pixels(&blank);
        platform.set_headlights(Headlight::OFF);
        platform.set_buzzer(true);
        platform.delay_ms(chirp_ms);
        platform.set_buzzer(false);
        self.store.flush(platform);
        AppAction::Shutdown
    }

    #[inline(never)]
    fn handle_gestures_and_menu(&mut self, sample: GestureSample, input: FreshInput, dt_ms: u16) {
        let safe = input.access.allows_parked_actions();
        let stationary_pads = input.access.stationary_pads();
        let gesture = sample.event;

        if input.locked {
            if let Some(
                GestureEvent::SingleClick
                | GestureEvent::DoubleClick
                | GestureEvent::TripleClick
                | GestureEvent::QuadClick
                | GestureEvent::PentaClick
                | GestureEvent::UnknownClick,
            ) = gesture
            {
                self.pending_tone = Some(ToneId::LockInhibited);
            }
            if self.menu.is_active() {
                self.menu.close();
                self.menu_status = MenuStatus::Closed;
            }
            return;
        }

        if self.menu.is_active() {
            let button_adjust = if sample.held {
                match sample.held_clicks {
                    1 => AdjustDir::Up,
                    2 => AdjustDir::Down,
                    _ => AdjustDir::None,
                }
            } else {
                AdjustDir::None
            };
            let out = self.menu.update(
                &mut self.store.prefs,
                MenuInput {
                    next_category: gesture == Some(GestureEvent::SingleClick),
                    prev_category: gesture == Some(GestureEvent::DoubleClick),
                    exit_requested: gesture == Some(GestureEvent::QuadClick),
                    button_adjust,
                    stationary_pads,
                    dt_ms,
                },
            );
            self.menu_status = out.status;
            if out.dirty {
                self.store.mark_dirty();
                if let MenuStatus::Open { category, .. } = out.status {
                    match category {
                        MenuCategory::HeadlightPreset => {
                            self.lighting
                                .set_local_headlight(self.store.prefs.headlight_preset.percent());
                        }
                        MenuCategory::HeadlightBrightness => {
                            self.lighting
                                .set_local_headlight(self.store.prefs.headlight_brightness);
                        }
                        MenuCategory::StatusBrightness => {
                            self.lighting
                                .set_local_status(self.store.prefs.status_brightness);
                        }
                        MenuCategory::BootAnim
                        | MenuCategory::IdleAnim
                        | MenuCategory::RideAnim
                        | MenuCategory::DozeAnim
                        | MenuCategory::ShutdownAnim
                        | MenuCategory::PersonalColor
                        | MenuCategory::DutyAlerts
                        | MenuCategory::IdleTimeout
                        | MenuCategory::EnableBeep
                        | MenuCategory::EnableStatusLeds => {}
                    }
                }
            }
            if let Some(fb) = out.feedback {
                self.pending_tone = Some(match fb {
                    MenuFeedback::Enter | MenuFeedback::Tick => ToneId::MenuTick,
                    MenuFeedback::Confirm => ToneId::MenuConfirm,
                    MenuFeedback::Exit => ToneId::Ack,
                });
            }
            return;
        }

        self.menu_status = MenuStatus::Closed;
        match gesture {
            Some(GestureEvent::SingleClick) if safe => {
                self.toggle_lights();
                self.pending_tone = Some(ToneId::Ack);
            }
            Some(GestureEvent::DoubleClick) if safe => {
                self.cycle_preset();
            }
            Some(GestureEvent::TripleClick) => {
                self.store.prefs.enable_beep = !self.store.prefs.enable_beep;
                self.store.mark_dirty();
                self.pending_tone = Some(if self.store.prefs.enable_beep {
                    ToneId::MuteOff
                } else {
                    ToneId::MuteOn
                });
            }
            Some(GestureEvent::QuadClick) => {
                if let Some(pads) = stationary_pads {
                    let _ = self.menu.open(pads);
                    self.idle.pause_for_config();
                    self.menu_status = MenuStatus::Open {
                        category: MenuCategory::HeadlightPreset,
                        preview: crate::menu::MenuPreview::CategoryFlash {
                            category: MenuCategory::HeadlightPreset,
                        },
                    };
                    self.pending_tone = Some(ToneId::MenuTick);
                }
            }
            Some(GestureEvent::PentaClick) if safe => {
                self.reset_preferences();
                self.pending_tone = Some(ToneId::FactoryReset);
            }
            Some(GestureEvent::UnknownClick) => {
                self.pending_tone = Some(ToneId::Nack);
            }
            Some(
                GestureEvent::SingleClick
                | GestureEvent::DoubleClick
                | GestureEvent::PentaClick
                | GestureEvent::Hold
                | GestureEvent::ClickHold
                | GestureEvent::DoubleClickHold,
            )
            | None => {}
        }
    }

    fn cycle_preset(&mut self) {
        self.store.prefs.headlight_preset = self.store.prefs.headlight_preset.next();
        let pct = self.store.prefs.headlight_preset.percent();
        self.lighting.preview_preset(pct);
        self.buzzer
            .trigger_preset_beeps(4 - self.store.prefs.headlight_preset.id());
        self.store.mark_dirty();
    }

    fn toggle_lights(&mut self) {
        let next = !self.store.prefs.enable_headlights;
        self.store.prefs.enable_headlights = next;
        self.store.prefs.enable_status_leds = next;
        self.lighting.trigger_toggle_flash(next);
        self.store.mark_dirty();
    }

    #[inline(never)]
    fn reset_preferences(&mut self) {
        self.store.prefs = Preferences::defaults();
        self.store.mark_dirty();
    }
}

const fn matches_board_adv2(board: Board) -> bool {
    match board {
        Board::Adv2 => true,
        Board::PintV | Board::Xrv | Board::Gtv | Board::AdvP42a | Board::AdvDg40 | Board::Atom => {
            false
        }
    }
}

// Slice equality links a general memcmp on Cortex-M0.
fn same_frame(frame: &[u8], expected: &[u8]) -> bool {
    frame.len() == expected.len() && frame.iter().zip(expected).all(|(a, b)| a == b)
}
