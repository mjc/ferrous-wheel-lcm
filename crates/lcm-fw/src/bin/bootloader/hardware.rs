//! Board startup, recovery indication, and hardware handoff.
use super::{button, install, manifest::VerifiedEntry};
use hk32f030m::{
    hal::{
        gpio,
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        startup::{
            FirstGpioReady, GpioUpdate, PolledHardware, ResetEntry, StartupPlan,
            second_gpio_offset, startup_plan_len,
        },
    },
    regs::{
        AlternateFunction, GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, OutputSpeed, OutputType,
        Pin, PinMode, PortConfig, Pull,
    },
};

use lcm_fw::{
    board::{Buzzer, StatusLed, status_bar, wait_for_wake},
    signal::ActiveOutput,
};
use vesc_leds::Grb;

const CLOCK_WAIT_LIMIT: u32 = 1 << 16;
const IWDG_RELOAD_3S: IwdgReload = IwdgReload::new(1335);

const STATUS_LED: u8 = 1;
const POWER_LATCH: u8 = 2;
const BUZZER: u8 = 3;
const REVERSE_HEADLIGHT: u8 = 6;
const FORWARD_HEADLIGHT: u8 = 7;
const STATUS_BAR_DATA: u8 = 4;
const HEADLIGHTS: u32 = Pin::<GPIOC_BASE, REVERSE_HEADLIGHT>::new().bit()
    | Pin::<GPIOC_BASE, FORWARD_HEADLIGHT>::new().bit();
const LATCH_AND_LED: u32 =
    Pin::<GPIOA_BASE, POWER_LATCH>::new().bit() | Pin::<GPIOA_BASE, STATUS_LED>::new().bit();
const LATCH_AND_BUZZER: u32 =
    Pin::<GPIOA_BASE, POWER_LATCH>::new().bit() | Pin::<GPIOA_BASE, BUZZER>::new().bit();

const AF1: AlternateFunction = AlternateFunction::Af1;
const AF3: AlternateFunction = AlternateFunction::Af3;
const PORT_A: PortConfig<GPIOA_BASE> = PortConfig::empty()
    .mode::<STATUS_LED>(PinMode::Output)
    .mode::<POWER_LATCH>(PinMode::Output)
    .mode::<BUZZER>(PinMode::Output);
const PORT_B: PortConfig<GPIOB_BASE> = PortConfig::empty()
    .alternate::<4>(AF3)
    .mode::<4>(PinMode::AlternateFunction);
// Leave PC5 as a floating input on every board: ADV2 ties PC5 to PD2/CHG_IN,
// and V3.4/PintV boards keep PC5 in its hardware reset Hi-Z state (never driven).
const PORT_C: PortConfig<GPIOC_BASE> = PortConfig::empty()
    .pull::<3>(Pull::Up)
    .mode::<3>(PinMode::Input)
    .mode::<4>(PinMode::Analog)
    .pull::<5>(Pull::None)
    .mode::<5>(PinMode::Input)
    .mode::<REVERSE_HEADLIGHT>(PinMode::Output)
    .mode::<FORWARD_HEADLIGHT>(PinMode::Output);
const PORT_D: PortConfig<GPIOD_BASE> = PortConfig::empty()
    .alternate::<1>(AF1)
    .otype::<1>(OutputType::PushPull)
    .mode::<1>(PinMode::AlternateFunction)
    .mode::<2>(PinMode::Analog)
    .mode::<3>(PinMode::Analog)
    .speed::<STATUS_BAR_DATA>(OutputSpeed::Medium)
    .mode::<STATUS_BAR_DATA>(PinMode::Output)
    .alternate::<6>(AF1)
    .otype::<6>(OutputType::OpenDrain)
    .mode::<6>(PinMode::AlternateFunction);

const BEFORE_LATCH: &[GpioUpdate] = &[GpioUpdate::new(PORT_C)];

const AFTER_LATCH: &[GpioUpdate] = &[
    GpioUpdate::new(PORT_A),
    GpioUpdate::new(PORT_B),
    GpioUpdate::new(PORT_D),
];

const PLAN_LEN: usize = startup_plan_len(BEFORE_LATCH, AFTER_LATCH);
const SECOND_GPIO: usize = second_gpio_offset(BEFORE_LATCH);
static STARTUP: StartupPlan<PLAN_LEN, SECOND_GPIO> = StartupPlan::new(BEFORE_LATCH, AFTER_LATCH);

pub(super) struct WakePending(FirstGpioReady<'static, PLAN_LEN, SECOND_GPIO>);

impl WakePending {
    #[inline(always)]
    pub(super) fn start(entry: ResetEntry) -> Self {
        Self(STARTUP.begin(
            entry,
            CLOCK_WAIT_LIMIT,
            gpio::reset_pins::<GPIOC_BASE, HEADLIGHTS>,
        ))
    }

    #[inline(always)]
    pub(super) fn latch_power(self) -> PoweredBoard {
        if self.0.reset_flags().is_cold_boot() {
            // Wake on a button press or after the BMS/charger settle window.
            button::wait_for_wake_press(&self.0.peripherals().tick);
        }
        PoweredBoard(self.0.finish(|| {
            Buzzer::default().deactivate();
            gpio::set_pins::<GPIOA_BASE, LATCH_AND_LED>();
            gpio::reset_pins::<GPIOD_BASE, { Pin::<GPIOD_BASE, STATUS_BAR_DATA>::new().bit() }>();
        }))
    }
}

pub(super) struct PoweredBoard(PolledHardware);

impl PoweredBoard {
    /// Try the verified app or return the hardware needed to shut down.
    #[inline(always)]
    pub(super) fn prepare_handoff(self) -> Result<Handoff, Shutdown> {
        let handoff = install::maintenance(&self.0).and_then(|entry| {
            let ports_locked = self.0.lock_gpio()?;
            Some(Handoff {
                entry,
                ports_locked,
            })
        });
        handoff.ok_or(Shutdown(self.0))
    }
}

pub(super) struct Shutdown(PolledHardware);

impl Shutdown {
    #[inline(always)]
    pub(super) fn power_off(self) -> ! {
        recovery_led(&self.0, false);
        gpio::reset_pins::<GPIOA_BASE, LATCH_AND_BUZZER>();
        gpio::reset_pins::<GPIOC_BASE, HEADLIGHTS>();
        wait_for_wake(&self.0.peripherals().tick)
    }
}

pub(super) struct Handoff {
    entry: VerifiedEntry,
    ports_locked: gpio::PortsLocked,
}

impl Handoff {
    #[inline(always)]
    pub(super) fn boot(self) -> ! {
        Watchdog::start(IwdgPrescaler::Div256, IWDG_RELOAD_3S);
        self.entry.boot(self.ports_locked)
    }
}

#[inline(never)]
pub(super) fn recovery_led(hardware: &PolledHardware, on: bool) {
    // Steady dim cyan-blue across the status bar.
    const RECOVERY: Grb = Grb::new(0, 16, 32);
    StatusLed::default().set_active(on);
    status_bar().fill_grb_masked::<10>(
        if on { RECOVERY } else { Grb::OFF },
        hardware.critical_section(),
    );
}
