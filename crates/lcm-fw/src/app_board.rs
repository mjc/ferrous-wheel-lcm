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

use crate::app::{AdcState, App, AppAction, Platform, PollKind};
use crate::board::{
    Buzzer, PowerButton, PowerLatch, StatusLed, Uart1Port, read_adc, set_headlights, show_pixels,
};
use crate::divider::Divider;
use crate::signal::{ActiveInput, ActiveOutput};
use crate::uart::UartSession;

const POLL_PERIOD_MS: u8 = 76;
const ADC_PERIOD_MS: u8 = 100;

struct BoardPlatform {
    tick: MillisecondTick,
    pwm: Pwm977Hz,
}

impl BoardPlatform {
    fn enter_ota(&mut self) -> ! {
        self.tick.delay_ms(2);
        system::sys_reset()
    }

    fn power_off(&mut self) -> ! {
        StatusLed::default().deactivate();
        Buzzer::default().deactivate();
        set_headlights(&self.pwm, Headlight::OFF);
        PowerLatch::default().deactivate();
        let mut released = false;
        loop {
            Watchdog::pet();
            if !self.button_pressed() {
                released = true;
            } else if released {
                system::sys_reset();
            }
            hk32f030m::cortex_m::asm::nop();
        }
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
        region.write(data)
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
    if let Some(prefs_buf) = frame.first_chunk_mut::<{ lcm_core::prefs::PREFS_BYTES }>() {
        app.load_prefs_with_buf(&mut platform, prefs_buf);
    }
    let mut uart = UartSession::<PollKind>::new();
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
            let payload = if len == 0 {
                None
            } else {
                frame.get(..usize::from(len))
            };
            app.observe_frame(kind, payload, &mut platform)
        } else {
            AppAction::Continue
        };

        if action == AppAction::Continue && platform.tick.tick() {
            now_ms = now_ms.wrapping_add(1);

            if adc_div.tick() {
                let sample = read_adc(&adc);
                app.observe_adc(AdcState {
                    footpads: sample.footpads,
                    pd2_high: sample.pd2_high,
                });
            }

            if poll_div.tick_when(uart.is_idle()) {
                if let Some(reply_buf) =
                    frame.first_chunk_mut::<{ lcm_protocol::settings::RESPONSE_FRAME_LEN }>()
                    && app.take_settings_reply_into(reply_buf)
                {
                    uart.start_buffered(&mut port, PollKind::SettingsReply, now_ms);
                } else {
                    let (tx, kind) = app.next_poll_request();
                    uart.start(&mut port, tx, kind, now_ms);
                }
            }

            action = app.tick_1ms(&mut platform, uart.idle_window());
        }

        match action {
            AppAction::Continue => {}
            AppAction::Shutdown => platform.power_off(),
            AppAction::EnterOta => platform.enter_ota(),
        }
    }
}
