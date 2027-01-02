//! Hardware-independent controller for the light module.
#![forbid(unsafe_code)]

mod bms;
mod charge;
mod eeprom_prefs;
mod imu;
mod lighting;
mod remote;
#[cfg(all(feature = "imu-probe", target_os = "none"))]
pub(crate) mod ride_imu;
mod telemetry;
#[cfg(test)]
mod tests;

use hk32f030m::EepromRegion;

use lcm_core::{
    FootpadState, Headlight, Motion, Percent, UniversalRequest,
    VALUES_SETUP_SELECTIVE_REQUEST_FRAME, imu::COMM_GET_IMU_DATA_FRAME,
    is_external_shutdown_payload,
};
use lcm_protocol::{
    settings::{self, DecodedSettingsRequest},
    update::ENTER_OTA_FRAME,
};
use vesc_protocol::parse_short_frame;

use self::bms::BmsState;
use self::charge::{ChargeState, ChargeTracker, VoltageDropWatch};
use self::eeprom_prefs::PrefsStore;
use self::imu::ImuTracker;
use self::lighting::{Lighting, LightingFlags, LightingInput};
pub use self::telemetry::AdcState;
#[cfg(target_os = "none")]
pub(crate) use self::telemetry::decode_adc_bits;
use self::telemetry::{Pd2State, PollOutcome, Reading, TelemetryTracker};

#[derive(Clone, Copy)]
enum MenuInput {
    Locked,
    Unavailable,
    Ready(FootpadState),
}

impl From<Option<Reading<'_>>> for MenuInput {
    fn from(reading: Option<Reading<'_>>) -> Self {
        match reading {
            Some(r) if r.locked() => Self::Locked,
            Some(r) => r.control_pads().map_or(Self::Unavailable, Self::Ready),
            None => Self::Unavailable,
        }
    }
}
use crate::{
    buzzer::{BUZZER_TICK_MS, BuzzerEngine, BuzzerInput, ToneId},
    divider::Divider,
    input::{Button, ButtonAction, ButtonSample},
    menu::{SettingSlot, SlotCue, SlotEditor},
    power::{IdleMode, IdleTimer, Shutdown, ShutdownEvidence},
    uart::UartIdle,
};

const SHUTDOWN_CHIRP_MS: u32 = 50;
/// Longer buzzer-on duration used when shutdown follows a parked state.
const PARKED_SHUTDOWN_CHIRP_MS: u32 = 80;
/// Repeat period in milliseconds for the 320 ms [`ToneId::Shutdown`] warning melody.
const SHUTDOWN_WARN_PERIOD_MS: u16 = 400;
const SHUTDOWN_WARN_BUZZ_TICKS: u8 = {
    let buzz_ms = u16::from_le_bytes([BUZZER_TICK_MS, 0]);
    let ticks = SHUTDOWN_WARN_PERIOD_MS / buzz_ms;
    assert!(ticks * buzz_ms == SHUTDOWN_WARN_PERIOD_MS);
    let [lo, hi] = ticks.to_le_bytes();
    assert!(hi == 0 && lo >= 32);
    lo
};
// One in eight polls is reserved for slow VESC queries (alternating IMU and battery SoC).
const SLOW_SLOT_PERIOD: u8 = 8;
const _: () = assert!(SLOW_SLOT_PERIOD.is_power_of_two());

/// Allow four missed battery slots. At 76 ms per poll, five seconds rounds
/// up to 66 completed exchanges. UART stalls can extend the elapsed time.
const BATTERY_SOC_STALE_POLLS: u8 = {
    let polls = crate::power::Frames::at_least(core::time::Duration::from_secs(5)).count();
    let [count, high] = polls.to_le_bytes();
    assert!(high == 0 && count > SLOW_SLOT_PERIOD * 2 * 4);
    count
};

const HEADLIGHT_PERIOD_MS: u8 = 20;
const WS2812_PERIOD_MS: u8 = 4;
// Advance Animator at 2 * 4 ms = 8 ms (125 Hz) for smooth, responsive effects,
// while pacing App::phase overlays/blinks every 3 * 8 ms = 24 ms (~41.7 Hz).
const ANIM_DIV_FRAMES: u8 = 2;
const PHASE_SUB_DIV: u8 = 3;

/// The nine hold steps at which the shutdown countdown ticks, packed at compile time.
const SHUTDOWN_TICK_MASK: u32 = {
    let mut steps: &[u8] = &[4, 9, 14, 18, 22, 25, 28, 29, 30];
    let mut mask = 0;
    while let [step, rest @ ..] = steps {
        mask |= 1 << *step;
        steps = rest;
    }
    mask
};

/// Map battery state of charge to `1..=4` audible pips (`0..=25`, `26..=50`, `51..=75`, `76..=100`).
const fn battery_pips(pct: Percent) -> u8 {
    let p = pct.get();
    1 + (if p > 25 { 1 } else { 0 }) + (if p > 50 { 1 } else { 0 }) + (if p > 75 { 1 } else { 0 })
}

const _: () = {
    assert!(battery_pips(Percent::try_new(0).unwrap()) == 1);
    assert!(battery_pips(Percent::try_new(25).unwrap()) == 1);
    assert!(battery_pips(Percent::try_new(26).unwrap()) == 2);
    assert!(battery_pips(Percent::try_new(50).unwrap()) == 2);
    assert!(battery_pips(Percent::try_new(51).unwrap()) == 3);
    assert!(battery_pips(Percent::try_new(75).unwrap()) == 3);
    assert!(battery_pips(Percent::try_new(76).unwrap()) == 4);
    assert!(battery_pips(Percent::MAX) == 4);
    assert!(SHUTDOWN_TICK_MASK & 0x0f == 0);
    assert!((SHUTDOWN_TICK_MASK >> 30) & 1 == 1);
};

/// Typed UART poll request kind carried through [`crate::uart::UartSession`].
///
/// Discriminants start at `1` so `Option<PollKind>::None` is all-zero.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollKind {
    /// Primary Refloat `LCM_POLL` or fallback `COMM_GET_VALUES_SETUP_SELECTIVE`.
    Telemetry = 1,
    /// `COMM_GET_IMU_DATA` roll/pitch orientation query.
    Imu = 2,
    /// Dedicated `COMM_GET_VALUES_SETUP_SELECTIVE` (`cmd 51`) battery SoC query.
    Battery = 3,
    /// Out-of-band remote settings reply expecting a `cmd 51` telemetry response.
    SettingsReply = 4,
    /// Supplemental Refloat reply used only for the status bar.
    #[cfg(feature = "pixel-stream")]
    Pixels = 5,
}

/// Compact outbound request selected by the adaptive scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollRequest {
    /// Main telemetry poll selected by the Refloat/VESC state machine.
    Telemetry(UniversalRequest),
    /// Query controller orientation.
    Imu,
    /// Query battery state of charge.
    Battery,
}

const _: () = assert!(core::mem::size_of::<Option<PollRequest>>() == 1);

impl PollRequest {
    /// Poll result tag stored by the UART session.
    #[must_use]
    pub const fn kind(self) -> PollKind {
        match self {
            Self::Telemetry(_) => PollKind::Telemetry,
            Self::Imu => PollKind::Imu,
            Self::Battery => PollKind::Battery,
        }
    }

    /// Pre-sealed short request frame.
    #[must_use]
    pub const fn frame(self) -> &'static [u8] {
        match self {
            #[cfg(feature = "pixel-stream")]
            Self::Telemetry(UniversalRequest::IdentifyRefloat) => &lcm_core::RGB_LCM_POLL_FRAME,
            Self::Telemetry(request) => request.frame(),
            Self::Imu => &COMM_GET_IMU_DATA_FRAME,
            Self::Battery => &VALUES_SETUP_SELECTIVE_REQUEST_FRAME,
        }
    }
}

/// A buffered settings reply and a static poll share one transport slot.
#[derive(Clone, Copy)]
pub(crate) enum Exchange {
    Poll(PollRequest),
    SettingsReply,
    #[cfg(all(feature = "pixel-stream", target_os = "none"))]
    Pixels,
}

impl crate::uart::UartRequest for Exchange {
    type Kind = PollKind;

    fn accepts(self, payload: &[u8]) -> bool {
        use vesc_protocol::telemetry::{IMU_ROLL_PITCH_REQUEST, VALUES_SETUP_LCM_REQUEST};

        // The bridge can substitute a control message for a poll response.
        let expected: &[u8] = match self {
            Self::Poll(PollRequest::Imu) => &IMU_ROLL_PITCH_REQUEST,
            Self::Poll(
                PollRequest::Battery | PollRequest::Telemetry(UniversalRequest::VescValues),
            )
            | Self::SettingsReply => &VALUES_SETUP_LCM_REQUEST,
            Self::Poll(PollRequest::Telemetry(_)) => &lcm_core::LCM_POLL_HEADER,
            #[cfg(all(feature = "pixel-stream", target_os = "none"))]
            Self::Pixels => &lcm_core::LCM_POLL_HEADER,
        };
        has_header(payload, expected)
            || has_header(payload, &settings::FRAME_PREFIX)
            || is_enter_ota(payload)
            || is_external_shutdown_payload(payload)
    }

    fn frame(self) -> Option<&'static [u8]> {
        match self {
            Self::Poll(request) => Some(request.frame()),
            Self::SettingsReply => None,
            #[cfg(all(feature = "pixel-stream", target_os = "none"))]
            Self::Pixels => Some(UniversalRequest::Refloat.frame()),
        }
    }

    #[cfg_attr(all(feature = "pixel-stream", target_os = "none"), inline(never))]
    fn kind(self) -> PollKind {
        match self {
            Self::Poll(request) => request.kind(),
            Self::SettingsReply => PollKind::SettingsReply,
            #[cfg(all(feature = "pixel-stream", target_os = "none"))]
            Self::Pixels => PollKind::Pixels,
        }
    }
}

const _: () = assert!(core::mem::size_of::<crate::uart::UartSession<PollKind, Exchange>>() == 4);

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
    #[cfg(not(target_os = "none"))]
    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize>;
    /// Set signed headlight and taillight brightness.
    fn set_headlights(&mut self, level: Headlight);
    /// Set the active high buzzer pin.
    fn set_buzzer(&mut self, active: bool);
    /// Set the active high status indicator LED.
    fn set_status_led(&mut self, on: bool);
    /// Wait out the part of the current period left after polling the ESC.
    /// A simulated exchange takes no time unless the platform overrides this.
    #[cfg(not(target_os = "none"))]
    fn finish_frame(&mut self) {
        self.delay_ms(crate::power::IDLE_TICK_MS);
    }
    /// Wait for a fixed interval, independent of the current frame.
    fn delay_ms(&mut self, ms: u32);
    /// Write ten RGB status pixels.
    fn show_pixels(&mut self, pixels: &[[u8; 3]; 10]);
    /// Platform-specific failure when storing a record.
    type WriteError;
    /// Read one fixed-size image directly into `dst`, returning `false` when storage is unavailable.
    fn read_eeprom_into<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        dst: &mut [u8; N],
    ) -> bool;
    /// Store one complete preference record at its validated location.
    /// Byte-programmed storage must invalidate the first byte before changing
    /// the body and restore it only after verification. An atomic copy also works.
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
}

/// Universal hardware-independent LCM application state machine.
///
/// Ordered hot-first (`#[repr(C)]`) so small frequently accessed fields sit
/// within Cortex-M0 Thumb-1 immediate load/store offsets (`#0..#31` bytes),
/// pushing larger sub-structs (`Lighting` with its 30-byte pixel buffer and
/// `TelemetryTracker`) to the tail.
#[repr(C, align(4))]
pub struct App {
    buzz_div: Divider<BUZZER_TICK_MS>,
    shutdown_tone_div: Divider<SHUTDOWN_WARN_BUZZ_TICKS>,
    headlight_div: Divider<HEADLIGHT_PERIOD_MS>,
    ws_div: Divider<WS2812_PERIOD_MS>,
    anim_div: Divider<ANIM_DIV_FRAMES>,
    phase_div: Divider<PHASE_SUB_DIV>,
    tick: u8,
    buzzer: BuzzerEngine,
    phase: u8,
    pending_tone: Option<ToneId>,
    boot_batt_announced: bool,
    last_hold_step: u8,
    adc_footpads: FootpadState,
    adc_pd2: Pd2State,
    imu: ImuTracker,
    idle: IdleTimer,
    bms: BmsState,
    voltage_watch: VoltageDropWatch,
    shutdown: Shutdown,
    button: Button,
    menu: SlotEditor,
    store: PrefsStore,
    pending_settings: Option<remote::PendingSettings>,
    telemetry: TelemetryTracker,
    charge: ChargeTracker,
    lighting: Lighting,
}

impl App {
    /// Load stored preferences (falling back to the mirrored backup slot if
    /// power dropped mid-write) and initialize all application state.
    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub fn new<P: Platform>(platform: &mut P) -> Self {
        let mut app = Self::new_blank();
        app.load_prefs(platform);
        app
    }

    #[must_use]
    pub(crate) fn new_blank() -> Self {
        Self {
            store: PrefsStore::blank(),
            telemetry: TelemetryTracker::new(),
            imu: ImuTracker::new(),
            lighting: Lighting::new(),
            button: Button::new(),
            menu: SlotEditor::new(),
            idle: IdleTimer::new(),
            shutdown: Shutdown::default(),
            bms: BmsState::new(),
            charge: ChargeTracker::new(),
            voltage_watch: VoltageDropWatch::new(),
            buzzer: BuzzerEngine::new(),
            adc_footpads: FootpadState::None,
            adc_pd2: Pd2State::Unknown,
            pending_tone: None,
            boot_batt_announced: false,
            last_hold_step: 0,
            pending_settings: None,
            tick: 0,
            phase: 0,
            buzz_div: Divider::fire_first(),
            shutdown_tone_div: Divider::fire_first(),
            headlight_div: Divider::fire_first(),
            ws_div: Divider::fire_first(),
            anim_div: Divider::new(),
            phase_div: Divider::new(),
        }
    }

    #[cfg(not(target_os = "none"))]
    pub(crate) fn load_prefs<P: Platform>(&mut self, platform: &mut P) {
        let mut raw = [0u8; lcm_core::prefs::PREFS_BYTES];
        self.load_prefs_with_buf(platform, &mut raw);
    }

    pub(crate) fn load_prefs_with_buf<P: Platform>(
        &mut self,
        platform: &mut P,
        buf: &mut [u8; lcm_core::prefs::PREFS_BYTES],
    ) {
        self.store.load_into_with_buf(platform, buf);
    }

    /// Record the latest decoded `ADC1` footpad and `PD2` charge-sense state.
    ///
    /// A `PD2 >= 2.5 V` reading is treated as evidence of an active-low ADV2
    /// `CHG_IN` pull-up and latches `active_low_charge_sense` into persistent prefs.
    pub fn observe_adc(&mut self, adc: AdcState) {
        self.observe_adc_sample(Some(adc.footpads), Some(adc.pd2_high));
    }

    /// Apply a polled `ADC1` reading while ignoring any channel whose conversion
    /// timed out so transient timeouts never spoof clear footpads or active-low
    /// charger presence.
    pub(crate) fn observe_adc_sample(
        &mut self,
        footpads: Option<FootpadState>,
        pd2_high: Option<bool>,
    ) {
        if let Some(pads) = footpads {
            self.adc_footpads = pads;
        }
        if let Some(high) = pd2_high {
            self.adc_pd2 = if high { Pd2State::High } else { Pd2State::Low };
            if high && self.store.prefs.latch_active_low_charge_sense() {
                self.store.mark_dirty();
            }
        }
    }

    #[cfg(all(feature = "pixel-stream", target_os = "none"))]
    pub(crate) fn streaming(&self) -> bool {
        self.lighting.stream.active() && self.store.prefs.enable_status_leds()
    }

    /// A queued settings reply takes this slot without advancing the poll schedule.
    pub(crate) fn next_exchange(&mut self, frame: &mut [u8; lcm_core::MAX_FRAME]) -> Exchange {
        if let Some(reply) = frame.first_chunk_mut::<{ settings::RESPONSE_FRAME_LEN }>()
            && self.take_settings_reply_into(reply)
        {
            Exchange::SettingsReply
        } else {
            Exchange::Poll(self.next_poll_request())
        }
    }

    /// Advance the adaptive poll schedule and return a compact outbound request.
    ///
    /// Every 8th poll alternates `Battery` (`tick & 8 != 0`, starting at poll 8 /
    /// ~608 ms after boot) and `Imu` (`tick & 8 == 0`), skipping `Battery` in
    /// VESC fallback mode where every telemetry poll already fetches `cmd 51`.
    #[inline(never)]
    pub fn next_poll_request(&mut self) -> PollRequest {
        self.tick = self.tick.wrapping_add(1);
        if self.tick.is_multiple_of(SLOW_SLOT_PERIOD) {
            if (self.tick & SLOW_SLOT_PERIOD) != 0 && !self.telemetry.in_vesc_fallback() {
                PollRequest::Battery
            } else {
                PollRequest::Imu
            }
        } else {
            PollRequest::Telemetry(self.telemetry.request(self.menu.is_active()))
        }
    }

    /// Ingest a completed UART reply (or `None` on timeout) for `kind` and
    /// evaluate guarded shutdown, OTA entry, ADV2 external shutdown, and idle timers.
    pub fn observe_frame<P: Platform>(
        &mut self,
        kind: PollKind,
        frame: Option<&[u8]>,
        platform: &mut P,
    ) -> AppAction {
        self.observe_reply(kind, frame.and_then(parse_short_frame), platform)
    }

    // The board session verifies framing and CRC before handing the payload over.
    pub(crate) fn observe_reply<P: Platform>(
        &mut self,
        kind: PollKind,
        payload: Option<&[u8]>,
        platform: &mut P,
    ) -> AppAction {
        #[cfg(feature = "pixel-stream")]
        let is_pixels = kind == PollKind::Pixels;
        #[cfg(not(feature = "pixel-stream"))]
        let is_pixels = false;
        if !is_pixels && self.lighting.age_battery_poll() {
            self.charge.expire_full_soc();
        }
        if let Some(body) = payload {
            if !is_pixels && is_enter_ota(body) {
                if self.telemetry.allows_enter_ota() {
                    self.store.flush_all(platform);
                    return AppAction::EnterOta;
                }
                return self.apply_poll_result(kind, None, platform);
            }
            if is_external_shutdown_payload(body) {
                #[cfg(feature = "pixel-stream")]
                if is_pixels {
                    self.lighting.stream.clear();
                }
                self.bms.trigger_external_shutdown();
                return AppAction::Continue;
            }
            if !is_pixels {
                match settings::classify_request_payload(body) {
                    DecodedSettingsRequest::NotSettings => {}
                    DecodedSettingsRequest::Valid(req) => {
                        let action = self.observe_settings_slot(kind, platform);
                        if action == AppAction::Continue {
                            self.handle_settings_request(req, platform);
                        }
                        return action;
                    }
                    DecodedSettingsRequest::InvalidValue { seq } => {
                        let action = self.observe_settings_slot(kind, platform);
                        if action == AppAction::Continue {
                            self.queue_invalid_settings_reply(seq);
                        }
                        return action;
                    }
                }
            }
        }
        #[cfg(feature = "pixel-stream")]
        if is_pixels {
            self.lighting.stream.observe(payload);
            return AppAction::Continue;
        }
        self.apply_poll_result(kind, payload, platform)
    }

    // Normal bridge cadence alternates one settings request with a cmd 51 reply
    // on PollKind::SettingsReply. Repeated or malformed prefix frames without
    // fresh telemetry must still age freshness and advance shutdown.
    fn observe_settings_slot<P: Platform>(
        &mut self,
        kind: PollKind,
        platform: &mut P,
    ) -> AppAction {
        if self.pending_settings.is_some()
            || kind == PollKind::SettingsReply
            || !self.telemetry.is_fresh()
        {
            self.apply_poll_result(PollKind::Telemetry, None, platform)
        } else {
            self.shutdown
                .observe_button_without_poll(self.button.pressed());
            AppAction::Continue
        }
    }

    fn apply_poll_result<P: Platform>(
        &mut self,
        kind: PollKind,
        payload: Option<&[u8]>,
        platform: &mut P,
    ) -> AppAction {
        let pressed = self.button.pressed();
        let evidence = match kind {
            #[cfg(feature = "pixel-stream")]
            PollKind::Pixels => return AppAction::Continue,
            PollKind::Battery => {
                if let Some(pct) = self.telemetry.observe_battery_poll(payload) {
                    self.lighting.observe_battery(pct);
                }
                self.shutdown.observe_button_without_poll(pressed);
                None
            }
            PollKind::Imu => {
                let sample = payload.and_then(lcm_core::imu::decode_imu);
                self.imu.observe(sample.map(|reading| reading.flags));
                #[cfg(feature = "mercury")]
                self.lighting.mercury.regular_sample(sample);
                self.shutdown.observe_button_without_poll(pressed);
                None
            }
            PollKind::Telemetry | PollKind::SettingsReply => {
                let ev = self.apply_telemetry_poll(payload);
                if self.shutdown.update(pressed, ev) {
                    return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
                }
                Some(ev)
            }
        };
        if !self.boot_batt_announced {
            self.maybe_announce_boot_battery();
        }

        if self.idle_inhibited() {
            self.idle.pause_for_config();
            return AppAction::Continue;
        }
        match evidence {
            None => {
                let safe = self
                    .telemetry
                    .live()
                    .is_some_and(Reading::allows_parked_actions);
                let _ = self.idle.observe_imu_slot(pressed, safe);
            }
            Some(ev) => {
                let mode = self.idle.update(pressed, ev);
                if mode >= IdleMode::ShuttingDown && !self.voltage_watch.has_dropped() {
                    self.idle.hold_dozing();
                } else if mode == IdleMode::Off && ev == ShutdownEvidence::Parked {
                    return self.shutdown_outputs(platform, PARKED_SHUTDOWN_CHIRP_MS);
                }
            }
        }
        AppAction::Continue
    }

    fn apply_telemetry_poll(&mut self, payload: Option<&[u8]>) -> ShutdownEvidence {
        let mut slot = None;
        let ev = match self.telemetry.ingest(payload, self.adc_footpads, &mut slot) {
            PollOutcome::Sample {
                evidence,
                telemetry,
                battery,
                #[cfg(feature = "pixel-stream")]
                relay,
            } => {
                self.lighting.observe_sample(telemetry, battery);
                #[cfg(feature = "pixel-stream")]
                self.lighting.stream.observe_relay(relay);
                if self.voltage_watch.observe(
                    telemetry.decivolts.get(),
                    self.idle.mode() >= IdleMode::Dozing,
                ) {
                    self.idle.reset_dozing();
                }
                evidence
            }
            PollOutcome::Missed(evidence) => {
                #[cfg(feature = "pixel-stream")]
                self.lighting.stream.clear();
                evidence
            }
        };
        #[cfg(feature = "mercury")]
        if !self.telemetry.is_riding() {
            self.lighting.mercury.clear();
        }
        ev
    }

    /// Run one 1 kHz (1 ms) cooperative control tick.
    ///
    /// Passing a borrow-checked [`UartIdle`] witness token guarantees that
    /// timing-sensitive 250 Hz WS2812 bitbanging and blocking EEPROM flushes
    /// can only run while the UART session is exclusively borrowed as idle.
    #[inline(never)]
    pub fn tick_1ms<P: Platform>(
        &mut self,
        platform: &mut P,
        uart_idle: Option<UartIdle<'_, PollKind>>,
    ) -> AppAction {
        platform.pet_watchdog();
        #[cfg(feature = "pixel-stream")]
        self.lighting.stream.elapse(1);

        let sample = self.button.sample_ms(platform.button_pressed());

        if self.shutdown.immediate_fault_kill(
            sample.pressed,
            self.telemetry.live().is_some_and(Reading::fault) && self.telemetry.allows_fault_kill(),
        ) {
            return self.shutdown_outputs(platform, SHUTDOWN_CHIRP_MS);
        }
        if sample.pressed || self.idle_inhibited() {
            self.idle.pause_for_config();
        }

        let ext_active = self.bms.tick_external_shutdown_ms(1);
        if self.button.has_clicks() || self.menu.is_active() {
            self.handle_button_and_slots(sample);
        }

        // Inhibited timers reset above. Opening the menu also resets the timer.
        let mode = self.idle.mode();

        if self.buzz_div.tick() {
            self.step_buzzer(platform, mode, ext_active, sample.pressed);
        }

        let current = self.telemetry.display();

        let do_headlights = self.headlight_div.tick();
        if do_headlights {
            #[cfg(feature = "mercury")]
            self.lighting.mercury.tick(
                self.telemetry.is_riding(),
                self.lighting.battery_soc().percent().is_some(),
            );
            self.store.tick_debounce_20ms(1);
            let charger_present =
                self.store.prefs.active_low_charge_sense() && self.adc_pd2 == Pd2State::Low;
            self.charge.update_20ms(
                current,
                charger_present,
                self.lighting.battery_soc().is_full(),
            );
            if self.pending_tone.is_none() && self.charge.take_full_reminder() {
                self.pending_tone = Some(ToneId::Ack);
            }
        }

        let idle_now = uart_idle.is_some();
        let do_pixels = self.ws_div.tick_when(idle_now);
        let advance_anim = do_pixels && self.anim_div.tick();
        if advance_anim && self.phase_div.tick() {
            self.phase = self.phase.wrapping_add(1);
        }

        if do_headlights || do_pixels {
            let flags = self
                .lighting_flags(ext_active)
                .with_advance_anim(advance_anim);
            let light_in = LightingInput {
                telemetry: current,
                prefs: &self.store.prefs,
                mode,
                active_slot: self.menu.active_slot(),
                charge_state: self.charge.state(),
                flags,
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
        if idle_now && self.store.flush_debounced(platform) {
            self.pending_tone = Some(ToneId::Nack);
        }

        self.bms.tick_heartbeat_ms(1);
        platform.set_status_led(self.status_led_on(mode, ext_active, current.is_some()));
        AppAction::Continue
    }

    /// Drive one synchronous poll through the shipped 1 ms foreground loop.
    #[cfg(not(target_os = "none"))]
    #[inline(never)]
    pub fn step<P: Platform>(&mut self, platform: &mut P, rx: &mut [u8]) -> AppAction {
        let mut settings_tx = [0u8; lcm_core::MAX_FRAME];
        use crate::uart::UartRequest;
        let request = self.next_exchange(&mut settings_tx);
        let tx = request
            .frame()
            .unwrap_or(&settings_tx[..settings::RESPONSE_FRAME_LEN]);
        let kind = request.kind();
        let frame_len = platform.exchange_uart_frame(tx, rx);
        let frame = frame_len.and_then(|n| rx.get(..n));
        let action = self.observe_frame(kind, frame, platform);
        if action != AppAction::Continue {
            return action;
        }

        for _ in 0..crate::power::IDLE_TICK_MS {
            let action = self.tick_1ms(platform, Some(UartIdle::simulated()));
            if action != AppAction::Continue {
                return action;
            }
        }
        platform.finish_frame();
        AppAction::Continue
    }

    /// Announce initial battery quartile (`1..=4` pips) once after boot for bar-less boards.
    fn maybe_announce_boot_battery(&mut self) {
        let Some(input) = self.telemetry.live().filter(|r| r.control_pads().is_some()) else {
            if self.telemetry.display().is_some() {
                self.boot_batt_announced = true;
            }
            return;
        };
        if let Some(pct) = self.lighting.battery_soc().percent() {
            self.boot_batt_announced = true;
            if !self.menu.is_active() && !input.locked() && !input.fault() {
                self.buzzer.trigger_preset_beeps(battery_pips(pct));
            }
        }
    }

    #[inline(always)]
    fn lighting_flags(&self, ext_active: bool) -> LightingFlags {
        let parked_display = self
            .telemetry
            .live()
            .is_some_and(Reading::allows_parked_display);
        LightingFlags::from_orientation(self.imu.orientation())
            .with_parked_display(parked_display)
            .with_external_shutdown(ext_active)
            .with_comm_fault(self.telemetry.comm_timeout_fault())
            .with_menu_marker(self.menu.show_marker())
    }

    #[inline(always)]
    fn idle_inhibited(&self) -> bool {
        !self.store.prefs.idle_timeout_enabled()
            || self.menu.is_active()
            || self.charge.state() != ChargeState::None
    }

    fn status_led_on(&self, mode: IdleMode, ext_active: bool, has_telemetry: bool) -> bool {
        if self.menu.is_active() {
            return true;
        }
        if !self.store.prefs.enable_status_leds() {
            return false;
        }
        if ext_active || mode == IdleMode::ShuttingDown {
            return self.phase & 16 == 0;
        }
        if mode == IdleMode::Off {
            return false;
        }
        self.bms
            .status_led_steady(self.store.prefs.active_low_charge_sense(), has_telemetry)
    }

    fn step_buzzer<P: Platform>(
        &mut self,
        platform: &mut P,
        mode: IdleMode,
        ext_active: bool,
        pressed: bool,
    ) {
        let mut tone = self.pending_tone.take();
        if mode == IdleMode::Off {
            platform.set_buzzer(false);
            return;
        }
        let hold_step = self.shutdown.hold_step();
        if hold_step != self.last_hold_step {
            self.last_hold_step = hold_step;
            let tick_due = (SHUTDOWN_TICK_MASK >> hold_step) & 1 != 0;
            if tick_due && tone.is_none() {
                tone = Some(ToneId::MenuTick);
            }
        }
        let current = self.telemetry.display();
        let shutting_down = mode == IdleMode::ShuttingDown;
        let warn_active = ext_active || (shutting_down && current.is_some());
        if warn_active {
            if self.shutdown_tone_div.tick() {
                tone = Some(ToneId::Shutdown);
            }
        } else {
            self.shutdown_tone_div = Divider::fire_first();
        }
        let duty = if self.store.prefs.enable_duty_alerts() {
            current.map_or(0, |t| match t.motion {
                Motion::Riding { duty, .. } => duty,
                Motion::Parked { .. } => 0,
            })
        } else {
            0
        };
        let force_unmuted = self.menu.is_active()
            || tone == Some(ToneId::MuteOn)
            || tone == Some(ToneId::MuteOff)
            || hold_step >= 4;
        let (fault_active, lock_alarm_active) = match self.telemetry.live() {
            Some(r) => (r.fault(), r.locked() && (pressed || !r.pads().is_clear())),
            None => (false, false),
        };
        let buzz = self.buzzer.step_10ms(BuzzerInput {
            duty,
            duty_alert_pct: self.store.prefs.duty_alert_pct,
            flywheel_active: current.is_some_and(lcm_core::DisplaySample::is_flywheel),
            fault_active,
            lock_alarm_active,
            force_unmuted,
            muted: !self.store.prefs.enable_beep(),
            trigger: tone,
        });
        platform.set_buzzer(buzz);
    }

    fn shutdown_outputs<P: Platform>(&mut self, platform: &mut P, chirp_ms: u32) -> AppAction {
        self.lighting.clear_and_show(platform);
        platform.set_headlights(Headlight::OFF);
        platform.set_buzzer(true);
        platform.delay_ms(chirp_ms);
        platform.set_buzzer(false);
        self.store.flush_all(platform);
        AppAction::Shutdown
    }

    #[inline(never)]
    fn handle_button_and_slots(&mut self, sample: ButtonSample) {
        let pads = match MenuInput::from(self.telemetry.live()) {
            MenuInput::Locked => {
                if sample.click != 0 {
                    self.pending_tone = Some(ToneId::LockInhibited);
                }
                self.button.reset_chain();
                self.menu.close();
                return;
            }
            MenuInput::Unavailable => {
                self.button.reset_chain();
                None
            }
            MenuInput::Ready(pads) => Some(pads),
        };
        let mut pips = 0;
        if let (Some(pads), Some(action)) = (pads, self.button.take_action(self.menu.is_active())) {
            match (action, pads) {
                (ButtonAction::ToggleLights, _) => {
                    let on = !self.store.prefs.enable_headlights();
                    self.store.prefs.apply_lights_enabled(on);
                    self.store.mark_dirty();
                    self.lighting.trigger_toggle_flash(on);
                    if !on && let Some(pct) = self.lighting.battery_soc().percent() {
                        pips = battery_pips(pct);
                    } else {
                        self.pending_tone = Some(ToneId::Ack);
                    }
                }
                (ButtonAction::ToggleSound, _) => {
                    let on = !self.store.prefs.enable_beep();
                    self.store.prefs.apply_sound_enabled(on);
                    self.store.mark_dirty();
                    self.pending_tone = Some(if on { ToneId::MuteOff } else { ToneId::MuteOn });
                }
                // A release consumes the click instead of running the normal slot update.
                (ButtonAction::OpenMenu | ButtonAction::NextSetting, FootpadState::Both) => {
                    self.menu.close();
                }
                (ButtonAction::OpenMenu, pads) => {
                    pips = self.menu.open(SettingSlot::Brightness, pads);
                    self.idle.pause_for_config();
                }
                (ButtonAction::NextSetting, pads) => match self.menu.step_next(pads) {
                    Some(beeps) => pips = beeps,
                    None => self.pending_tone = Some(ToneId::Ack),
                },
            }
        } else if self.menu.is_active() {
            // A press begun inside the menu belongs to it through release.
            // Keep checking motion and both pads even while the button is down.
            let elapsed = u16::from(!sample.pressed);
            let (dirty, cue) = self.menu.update(&mut self.store.prefs, pads, elapsed);
            if dirty {
                self.store.mark_dirty();
                if self.menu.active_slot() == Some(SettingSlot::Brightness) {
                    self.lighting
                        .set_local_headlight(self.store.prefs.headlight_brightness);
                }
            }
            match cue {
                SlotCue::Silent => {}
                SlotCue::Pips(count) => pips = count,
                SlotCue::Tick => self.pending_tone = Some(ToneId::MenuTick),
                SlotCue::Confirm => self.pending_tone = Some(ToneId::MenuConfirm),
                SlotCue::Limit => self.pending_tone = Some(ToneId::Nack),
                SlotCue::Exit => self.pending_tone = Some(ToneId::Ack),
            }
        }

        if pips != 0 {
            self.buzzer.trigger_preset_beeps(pips);
        }
    }
}

// Slice::starts_with links a general memcmp on Cortex-M0.
fn has_header(payload: &[u8], header: &[u8]) -> bool {
    payload.len() >= header.len() && payload.iter().zip(header).all(|(a, b)| a == b)
}

fn is_enter_ota(payload: &[u8]) -> bool {
    let [_, _, expected @ .., _, _, _] = &ENTER_OTA_FRAME;
    payload.len() == expected.len() && has_header(payload, expected)
}
