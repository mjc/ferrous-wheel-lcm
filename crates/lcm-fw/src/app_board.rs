//! Physical board adapter for the 1 kHz cooperative application.
//!
//! Reuses the shared pin newtypes, 976.6 Hz headlight PWM, `ADC1` sampling,
//! nonblocking UART session, and WS2812 helpers from [`crate::board`].
#![cfg(target_os = "none")]

use embedded_hal::delay::DelayNs;
use hk32f030m::EepromRegion;
use hk32f030m::hal::{
    clock::BootPeripherals, eeprom, iwdg::Watchdog, system, tim1::Pwm977Hz, time::MillisecondTick,
};
use lcm_core::Headlight;

use crate::app::{AdcState, App, AppAction, Exchange, Platform, PollKind};
use crate::board::{
    Buzzer, PowerButton, PowerLatch, StatusLed, Uart1Port, read_adc, set_headlights, show_pixels,
};
use crate::divider::Divider;
use crate::signal::{ActiveInput, ActiveOutput};
use crate::uart::UartSession;

const POLL_PERIOD_MS: u8 = {
    assert!(crate::power::IDLE_TICK_MS <= 255);
    crate::power::IDLE_TICK_MS.to_le_bytes()[0]
};
const ADC_PERIOD_MS: u8 = 100;

#[cfg(feature = "imu-probe")]
mod probe {
    // While UART is busy the regular poll countdown stops at zero. Comparing
    // its remaining ticks with a deadline also works across now_ms wraparound.
    // The two ticks of margin leave 0 and 1 free for non-active states.
    pub const IDLE: u8 = 0;
    pub const DISABLED: u8 = 1;
    pub const MARGIN: u8 = 2;
    pub const REPLY_MS: u8 = 8;
    pub const MIN_SPARE: u8 = REPLY_MS + MARGIN;
    const _: () = assert!(DISABLED < MARGIN);
}

struct BoardPlatform {
    tick: MillisecondTick,
    pwm: Pwm977Hz,
}

impl BoardPlatform {
    fn enter_ota(&mut self) -> ! {
        self.tick.delay_ms(2);
        system::sys_reset()
    }

    fn power_off(&self) -> ! {
        StatusLed::default().deactivate();
        Buzzer::default().deactivate();
        set_headlights(&self.pwm, Headlight::OFF);
        PowerLatch::default().deactivate();
        crate::board::wait_for_wake(&self.tick)
    }
}

impl Platform for BoardPlatform {
    fn pet_watchdog(&mut self) {
        Watchdog::pet();
    }

    fn set_headlights(&mut self, level: Headlight) {
        set_headlights(&self.pwm, level);
    }

    fn set_buzzer(&mut self, active: bool) {
        Buzzer::default().set_active(active);
    }

    fn set_status_led(&mut self, on: bool) {
        StatusLed::default().set_active(on);
    }

    fn delay_ms(&mut self, ms: u32) {
        self.tick.delay_ms(ms);
    }

    fn show_pixels(&mut self, pixels: &[[u8; 3]; 10]) {
        show_pixels(pixels);
    }

    type WriteError = eeprom::EepromError;

    fn read_eeprom_into<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        dst: &mut [u8; N],
    ) -> bool {
        region.read_into(dst);
        true
    }

    fn write_eeprom<const N: usize>(
        &mut self,
        region: EepromRegion<N>,
        data: &[u8; N],
    ) -> Result<(), Self::WriteError> {
        region.write_header_last(data)
    }

    fn button_pressed(&self) -> bool {
        PowerButton::default().is_active()
    }
}

/// Start the app peripherals (`976.6 Hz` PWM, `ADC1`, inherited `USART1`/`SysTick`)
/// and run the 1 kHz cooperative control loop until a guarded shutdown or OTA reset.
pub fn run_app() -> ! {
    #[expect(unsafe_code, reason = "claim bootloader initialized tick and UART")]
    // SAFETY: bootloader initialized 32 MHz HSI, 1 ms SysTick, and USART1 115200 8N1
    // before transferring control to `run_app`; called once at app entry.
    let inherited = unsafe { BootPeripherals::from_bootloader() };
    let (pwm, adc) = inherited.start_pwm_977hz_and_adc1();
    let mut port = Uart1Port(inherited.uart1);
    let mut platform = BoardPlatform {
        tick: inherited.tick,
        pwm,
    };
    let mut app = App::new_blank();
    let mut frame = [0u8; lcm_core::MAX_FRAME];
    const _: () = assert!(lcm_core::MAX_FRAME >= lcm_core::prefs::PREFS_BYTES);
    if let Some(prefs_buf) = frame.first_chunk_mut::<{ lcm_core::prefs::PREFS_BYTES }>() {
        app.load_prefs_with_buf(&mut platform, prefs_buf);
    }
    let mut uart = UartSession::<PollKind, Exchange>::new();
    #[cfg(feature = "imu-probe")]
    // A new sample can become due before the previous reply arrives.
    let (mut pending, mut deadline) = (None, probe::IDLE);
    let mut now_ms: u8 = 0;
    let mut poll_div = Divider::<POLL_PERIOD_MS>::fire_first();
    let mut adc_div = Divider::<ADC_PERIOD_MS>::fire_first();

    loop {
        // Service UART bytes on every tight-loop iteration so 115200 baud never overruns.
        let mut action = if let Some((kind, len)) = uart.poll_frame_shared(
            &mut port,
            &mut frame,
            lcm_protocol::settings::RESPONSE_FRAME_LEN,
            now_ms,
        ) {
            let bytes = len.map(|len| &frame[..usize::from(len.get())]);
            #[cfg(feature = "imu-probe")]
            let payload = bytes.and_then(vesc_protocol::parse_short_frame);
            #[cfg(feature = "imu-probe")]
            if deadline >= probe::MARGIN {
                // Fail closed for this run. Never age the normal battery, button,
                // idle or orientation trackers on an extra exchange.
                deadline = if poll_div.spare_ticks() >= deadline
                    && payload.and_then(lcm_core::imu::decode_imu_flags).is_some()
                {
                    probe::IDLE
                } else {
                    probe::DISABLED
                };
                AppAction::Continue
            } else {
                app.observe_reply(kind, bytes, &mut platform, || payload)
            }
            #[cfg(not(feature = "imu-probe"))]
            app.observe_frame(kind, bytes, &mut platform)
        } else {
            AppAction::Continue
        };

        if action == AppAction::Continue && platform.tick.tick() {
            now_ms = now_ms.wrapping_add(1);

            // Three polled conversions (~96 us) exceed one 115200 8N1 byte (~87 us).
            // Finish a due scan before arming the next poll, never during a reply.
            if let Some(idle) = uart.idle_when_due(&mut adc_div) {
                let sample = read_adc(&adc, idle);
                app.observe_adc(AdcState {
                    footpads: sample.footpads,
                    pd2_high: sample.pd2_high,
                });
            }

            #[cfg(feature = "imu-probe")]
            if let Some(due) = app.ride_imu_due() {
                pending = Some(due);
            }
            if poll_div.tick_when(uart.is_idle()) {
                let request = app.next_exchange(&mut frame);
                #[cfg(feature = "imu-probe")]
                if matches!(request, Exchange::Poll(crate::app::PollRequest::Imu)) {
                    pending = None;
                }
                uart.begin(&mut port, request, now_ms);
            }

            action = app.tick_1ms(&mut platform, uart.idle_window());

            // Let any due pixel transfer finish first. Reserve a 2 ms margin
            // beyond the 8 ms target. The first slow reply can still overrun.
            #[cfg(feature = "imu-probe")]
            match pending {
                Some(due)
                    if action == AppAction::Continue
                        && deadline == probe::IDLE
                        && uart.is_idle()
                        && poll_div.spare_ticks() >= probe::MIN_SPARE =>
                {
                    match due.qualify(&app) {
                        Ok(sample) => {
                            pending = None;
                            deadline = poll_div.spare_ticks() - probe::REPLY_MS;
                            sample.begin(&mut uart, &mut port, now_ms);
                        }
                        Err(due) => pending = Some(due),
                    }
                }
                _ => {}
            }
        }

        match action {
            AppAction::Continue => {}
            AppAction::Shutdown => platform.power_off(),
            AppAction::EnterOta => platform.enter_ota(),
        }
    }
}
