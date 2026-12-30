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

use crate::app::{AdcInputs, App, AppAction, Platform};
use crate::board::{
    Buzzer, PowerButton, PowerLatch, SelectedBoard, StatusLed, Uart1Port, read_adc, set_headlights,
    show_pixels,
};
use crate::signal::{ActiveInput, ActiveOutput};
use crate::uart::{ExchangeOutcome, UartSession};

const POLL_PERIOD_MS: u8 = 76;
const ADC_PERIOD_MS: u8 = 100;

struct BoardPlatform {
    tick: MillisecondTick,
    pwm: Pwm977Hz,
}

impl Platform for BoardPlatform {
    fn pet_watchdog(&mut self) {
        Watchdog::pet();
    }

    fn exchange_uart_frame(&mut self, _tx: &[u8], _rx: &mut [u8]) -> Option<usize> {
        None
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

    fn read_eeprom<const N: usize>(&mut self, region: EepromRegion<N>) -> Option<[u8; N]> {
        Some(region.read())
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

    fn enter_ota(&mut self) {
        self.tick.delay_ms(2);
        system::sys_reset()
    }

    fn power_off(&mut self) -> ! {
        StatusLed::default().deactivate();
        Buzzer::default().deactivate();
        set_headlights(&self.pwm, Headlight::OFF);
        self.pwm.set_percent(0);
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

/// Start the app peripherals (`976.6 Hz` PWM, `ADC1`, inherited `USART1`/`SysTick`)
/// and run the 1 kHz cooperative control loop until a guarded shutdown or OTA reset.
pub fn run_app() -> ! {
    #[expect(unsafe_code, reason = "claim bootloader initialized tick and UART")]
    let inherited = unsafe { BootPeripherals::from_bootloader() };
    let pwm = inherited.start_pwm_977hz();
    let adc = inherited.start_adc1();
    let mut port = Uart1Port(inherited.uart1);
    let mut platform = BoardPlatform {
        tick: inherited.tick,
        pwm,
    };
    let mut app = App::<SelectedBoard, { cfg!(feature = "bench-ota") }>::new(&mut platform);
    let mut uart = UartSession::new();
    let mut frame = [0u8; lcm_core::MAX_FRAME];
    let mut now_ms: u8 = 0;
    // Trigger the first poll and ADC sample immediately on the first millisecond tick.
    let mut poll_elapsed: u8 = POLL_PERIOD_MS - 1;
    let mut adc_elapsed: u8 = ADC_PERIOD_MS - 1;

    loop {
        let mut action = AppAction::Continue;
        // Service UART bytes on every tight-loop iteration so 115200 baud never overruns.
        match uart.poll(&mut port, &mut frame, now_ms) {
            ExchangeOutcome::Pending => {}
            ExchangeOutcome::Frame { kind, len } => {
                action = app.observe_frame(kind, frame.get(..usize::from(len)), &mut platform);
            }
            ExchangeOutcome::Timeout { kind } => {
                action = app.observe_frame(kind, None, &mut platform);
            }
        }

        if action == AppAction::Continue && platform.tick.tick() {
            now_ms = now_ms.wrapping_add(1);

            adc_elapsed += 1;
            if adc_elapsed >= ADC_PERIOD_MS {
                adc_elapsed = 0;
                let sample = read_adc(&adc);
                app.observe_adc(AdcInputs {
                    footpad1_mv: sample.footpad1_mv,
                    footpad2_mv: sample.footpad2_mv,
                    charge_mv: sample.charge_mv,
                });
            }

            poll_elapsed += 1;
            if poll_elapsed >= POLL_PERIOD_MS && uart.is_idle() {
                poll_elapsed = 0;
                let (tx, kind) = app.next_poll_request();
                uart.start(&mut port, tx, kind, now_ms);
            }

            action = app.tick_1ms(&mut platform, uart.is_idle());
        }

        match action {
            AppAction::Continue => {}
            AppAction::Shutdown => platform.power_off(),
            AppAction::EnterOta => platform.enter_ota(),
        }
    }
}
