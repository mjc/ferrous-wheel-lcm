//! Physical board adapter for the application.
//!
//! Reuses the shared pin newtypes, UART framing, headlight PWM, and WS2812
//! helpers from [`crate::board`] rather than duplicating hardware definitions.
#![cfg(target_os = "none")]

use embedded_hal::delay::DelayNs;
use hk32f030m::EepromRegion;
use hk32f030m::hal::{
    clock::BootPeripherals, eeprom, iwdg::Watchdog, system, tim1::Pwm100Hz, usart::Uart1Ready,
};
use lcm_core::Headlight;

use crate::app::{App, AppAction, Platform};
use crate::board::{
    Buzzer, FrameClock, PowerButton, PowerLatch, SelectedBoard, StatusLed, TX_TIMEOUT_MS, drain_rx,
    receive_short_frame, set_headlights, show_pixels, write_bytes_timeout,
};
use crate::signal::{ActiveInput, ActiveOutput};

const RX_TIMEOUT_MS: u32 = 30;
const _: () = assert!(RX_TIMEOUT_MS + TX_TIMEOUT_MS < crate::power::IDLE_TICK_MS);

struct BoardPlatform {
    uart: Uart1Ready,
    clock: FrameClock,
    pwm: Pwm100Hz,
}

impl Platform for BoardPlatform {
    fn pet_watchdog(&mut self) {
        Watchdog::pet();
    }

    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        drain_rx(&self.uart);
        if !write_bytes_timeout(&self.uart, &mut self.clock, tx, TX_TIMEOUT_MS) {
            return None;
        }
        receive_short_frame(&self.uart, &mut self.clock, rx, RX_TIMEOUT_MS)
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

    fn finish_frame(&mut self) {
        self.clock.finish();
    }

    fn delay_ms(&mut self, ms: u32) {
        self.clock.tick.delay_ms(ms);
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

    fn footpads(&self) -> (bool, bool) {
        (false, false)
    }

    fn enter_ota(&mut self) {
        self.clock.tick.delay_ms(2);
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

/// Start the app peripherals and run until a guarded shutdown.
pub fn run_app() -> ! {
    #[expect(unsafe_code, reason = "claim bootloader initialized tick and UART")]
    let inherited = unsafe { BootPeripherals::from_bootloader() };
    let pwm = inherited.start_pwm();
    let mut platform = BoardPlatform {
        uart: inherited.uart1,
        clock: FrameClock::new(inherited.tick),
        pwm,
    };
    let mut app = App::<SelectedBoard, { cfg!(feature = "bench-ota") }>::new(&mut platform);
    let mut frame = [0; lcm_core::MAX_FRAME];
    loop {
        match app.step(&mut platform, &mut frame) {
            AppAction::Continue => {}
            AppAction::Shutdown => platform.power_off(),
            AppAction::EnterOta => platform.enter_ota(),
        }
    }
}
