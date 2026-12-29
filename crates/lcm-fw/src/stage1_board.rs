//! Physical board adapter for the combined Stage 1 application.
#![cfg(target_os = "none")]

use crate::full_app::{FullApp, FullAppStep, FullPlatform};
use crate::signal::{ActiveHigh, ActiveLow, ActiveOutput};
use core::convert::Infallible;
use embedded_hal::delay::DelayNs;
use embedded_hal::digital::InputPin;
use embedded_hal::digital::{ErrorType, OutputPin};
use hk32f030m::hal::gpio::{Input, Output};
use hk32f030m::hal::{
    adc::{Adc1Ready, AdcChannel},
    clock::InheritedStage0Peripherals,
    eeprom,
    iwdg::Watchdog,
    system,
    tim1::Pwm100Hz,
    usart::{RxPoll, Uart1Ready},
    ws2812,
};
use hk32f030m::regs::{GPIOA_BASE, GPIOC_BASE};
use lcm_core::Headlight;
use vesc_protocol::push_short_frame_byte;

/// Output wrapper refusing to construct a handle to the PC5 charger MOSFET.
pub struct BoardOutput<const PORT: u32, const PIN: u8>(Output<PORT, PIN>);
impl<const PORT: u32, const PIN: u8> BoardOutput<PORT, PIN> {
    const fn check() {
        assert!(
            !(PORT == GPIOC_BASE && PIN == 5),
            "PC5 charge MOSFET must never be driven"
        );
    }
    /// Construct a checked output capability for one board pin.
    pub const fn new() -> Self {
        const { Self::check() };
        Self(Output::new())
    }
}
impl<const PORT: u32, const PIN: u8> Default for BoardOutput<PORT, PIN> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const PORT: u32, const PIN: u8> ErrorType for BoardOutput<PORT, PIN> {
    type Error = Infallible;
}
impl<const PORT: u32, const PIN: u8> OutputPin for BoardOutput<PORT, PIN> {
    fn set_low(&mut self) -> Result<(), Self::Error> {
        const { Self::check() };
        self.0.set_low()
    }
    fn set_high(&mut self) -> Result<(), Self::Error> {
        const { Self::check() };
        self.0.set_high()
    }
}

#[cfg(feature = "adv2")]
type Profile = lcm_core::Adv2;
#[cfg(all(not(feature = "adv2"), feature = "adv-dg40"))]
type Profile = lcm_core::AdvDg40;
#[cfg(all(not(any(feature = "adv2", feature = "adv-dg40")), feature = "adv-p42a"))]
type Profile = lcm_core::AdvP42a;
#[cfg(all(
    not(any(feature = "adv2", feature = "adv-dg40", feature = "adv-p42a")),
    feature = "gtv"
))]
type Profile = lcm_core::Gtv;
#[cfg(all(
    not(any(
        feature = "adv2",
        feature = "adv-dg40",
        feature = "adv-p42a",
        feature = "gtv"
    )),
    feature = "xrv"
))]
type Profile = lcm_core::Xrv;
#[cfg(not(any(
    feature = "adv2",
    feature = "adv-dg40",
    feature = "adv-p42a",
    feature = "gtv",
    feature = "xrv"
)))]
type Profile = lcm_core::PintV;

const MAX_RX_DRAIN_POLLS: u8 = 64;

struct Platform {
    uart: Uart1Ready,
    tick: hk32f030m::hal::time::MillisecondTick,
    pwm: Pwm100Hz,
    adc: Option<Adc1Ready>,
}
impl FullPlatform for Platform {
    fn pet_watchdog(&mut self) {
        Watchdog::pet();
    }
    fn exchange_uart_frame(&mut self, tx: &[u8], rx: &mut [u8]) -> Option<usize> {
        let mut drain = MAX_RX_DRAIN_POLLS;
        while drain != 0 {
            drain -= 1;
            match self.uart.poll_rx() {
                RxPoll::Empty => break,
                RxPoll::Byte(_) | RxPoll::Error => {}
            }
        }
        let mut timeout = 10;
        for &byte in tx {
            while !self.uart.try_write_byte(byte) {
                if self.tick.tick() {
                    if timeout == 0 {
                        return None;
                    }
                    timeout -= 1;
                }
            }
        }
        let mut used = 0;
        timeout = 30;
        while timeout != 0 {
            if self.tick.tick() {
                timeout -= 1;
            }
            match self.uart.poll_rx() {
                RxPoll::Empty => {}
                RxPoll::Error => used = 0,
                RxPoll::Byte(byte) => match push_short_frame_byte(rx, &mut used, byte, false) {
                    Ok(Some(len)) => return Some(len),
                    Ok(None) => {}
                    Err(_) => used = 0,
                },
            }
        }
        None
    }
    fn set_headlights(&mut self, h: Headlight) {
        let p = h.signed_percent();
        self.pwm
            .set_legacy_floatwheel_percent(u16::from(p.unsigned_abs()));
        hk32f030m::hal::gpio::reset_pins::<GPIOC_BASE, { (1 << 6) | (1 << 7) }>();
        if p > 0 {
            let mut pin = ActiveHigh::new(BoardOutput::<GPIOC_BASE, 7>::new());
            pin.activate();
        }
        if p < 0 {
            let mut pin = ActiveHigh::new(BoardOutput::<GPIOC_BASE, 6>::new());
            pin.activate();
        }
    }
    fn set_buzzer(&mut self, active: bool) {
        let mut pin = ActiveHigh::new(BoardOutput::<GPIOA_BASE, 3>::new());
        pin.set_active(active);
    }
    fn set_status_led(&mut self, on: bool) {
        let mut pin = ActiveLow::new(BoardOutput::<GPIOA_BASE, 1>::new());
        pin.set_active(on);
    }
    fn delay_ms(&mut self, ms: u32) {
        self.tick.delay_ms(ms);
    }
    fn send_uart_frame(&mut self, frame: &[u8]) {
        let mut timeout = 10u32;
        for &byte in frame {
            while !self.uart.try_write_byte(byte) {
                if timeout == 0 {
                    return;
                }
                if self.tick.tick() {
                    timeout -= 1;
                }
            }
        }
    }
    fn show_pixels(&mut self, pixels: &[[u8; 3]; 10]) {
        ws2812::bitbang_10_grb::<{ hk32f030m::regs::GPIOD_BASE }, 4>(pixels);
    }
    fn read_adc_channels(&mut self) -> Option<(u16, u16)> {
        let adc = self.adc.as_ref()?;
        // Upstream Floatwheel ADV2 `adc.c` maps `PD2` (`ADC_Channel_4`) to `SENS_Charge`
        // (`Read_ADC_Value(3)`) and `PD3` (`ADC_Channel_3`) to `ADC2`.
        Some((
            adc.read_raw(AdcChannel::Pd2)?,
            adc.read_raw(AdcChannel::Pd3)?,
        ))
    }
    fn read_eeprom(&mut self, o: u16, b: &mut [u8]) -> bool {
        eeprom::read_bytes(o, b).is_ok()
    }
    fn write_eeprom(&mut self, o: u16, b: &[u8]) -> bool {
        eeprom::write_bytes(o, b).is_ok()
    }
    fn button_pressed(&self) -> bool {
        Input::<GPIOC_BASE, 3>::new().is_low().unwrap_or(false)
    }
    fn footpads(&self) -> (bool, bool) {
        (false, false)
    }
    fn enter_ota(&mut self) {
        self.tick.delay_ms(2);
        system::sys_reset()
    }
    fn power_off(&mut self) -> ! {
        self.set_status_led(false);
        self.set_buzzer(false);
        self.set_headlights(Headlight::OFF);
        self.pwm.set_percent(0);
        let mut latch = ActiveHigh::new(BoardOutput::<GPIOA_BASE, 2>::new());
        latch.deactivate();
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
    let (pwm, adc) = inherited.start_stage1_peripherals();
    let mut platform = Platform {
        uart: inherited.uart1,
        tick: inherited.tick,
        pwm,
        adc,
    };
    let mut app = FullApp::<Profile, { cfg!(feature = "bench-ota") }>::new(&mut platform);
    let mut frame = [0; lcm_core::MAX_FRAME];
    loop {
        match app.step(&mut platform, &mut frame) {
            FullAppStep::Continue => {}
            FullAppStep::Shutdown => platform.power_off(),
            FullAppStep::EnterOta => platform.enter_ota(),
        }
    }
}
