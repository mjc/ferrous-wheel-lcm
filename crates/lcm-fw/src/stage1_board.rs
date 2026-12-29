//! Physical board adapter for the combined Stage 1 application.
//!
//! Reuses the shared pin newtypes, UART framing, headlight PWM, and WS2812
//! helpers from [`crate::board`] rather than duplicating hardware definitions.
#![cfg(target_os = "none")]

use embedded_hal::delay::DelayNs;
use hk32f030m::hal::{
    clock::InheritedStage0Peripherals, eeprom, iwdg::Watchdog, system, tim1::Pwm100Hz,
    time::MillisecondTick, usart::Uart1Ready,
};
use lcm_core::Headlight;

use crate::board::{
    Buzzer, PowerButton, PowerLatch, SelectedBoard, StatusLed, TX_TIMEOUT_MS, drain_rx,
    receive_short_frame, set_headlights, show_pixels, write_bytes_timeout,
};
use crate::full_app::{FullApp, FullAppStep, FullPlatform};
use crate::signal::{ActiveInput, ActiveOutput};

const RX_TIMEOUT_MS: u32 = 30;

struct Platform {
    uart: Uart1Ready,
    tick: MillisecondTick,
    pwm: Pwm100Hz,
}

impl FullPlatform for Platform {
    fn pet_watchdog(&mut self) {
        Watchdog::pet();
    }

    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        drain_rx(&self.uart);
        if !write_bytes_timeout(&self.uart, &self.tick, tx, TX_TIMEOUT_MS) {
            return None;
        }
        receive_short_frame(&self.uart, &self.tick, rx, RX_TIMEOUT_MS)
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

    fn read_eeprom(&mut self, offset: u16, bytes: &mut [u8]) -> bool {
        eeprom::read_bytes(offset, bytes).is_ok()
    }

    fn write_eeprom(&mut self, offset: u16, bytes: &[u8]) -> bool {
        eeprom::write_bytes(offset, bytes).is_ok()
    }

    fn button_pressed(&self) -> bool {
        PowerButton::default().is_active()
    }

    fn footpads(&self) -> (bool, bool) {
        (false, false)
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

/// Start the Stage 1 app peripherals and run until a guarded shutdown.
pub fn run_stage1_app() -> ! {
    #[expect(unsafe_code, reason = "claim Stage 0 initialized tick and UART")]
    let inherited = unsafe { InheritedStage0Peripherals::from_bootloader() };
    let pwm = inherited.start_stage1_pwm();
    let mut platform = Platform {
        uart: inherited.uart1,
        tick: inherited.tick,
        pwm,
    };
    let mut app = FullApp::<SelectedBoard, { cfg!(feature = "bench-ota") }>::new(&mut platform);
    let mut frame = [0; lcm_core::MAX_FRAME];
    loop {
        match app.step(&mut platform, &mut frame) {
            FullAppStep::Continue => {}
            FullAppStep::Shutdown => platform.power_off(),
            FullAppStep::EnterOta => platform.enter_ota(),
        }
    }
}
