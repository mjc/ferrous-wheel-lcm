//! Board startup, recovery indication, and hardware handoff.
use super::{button, install, manifest::VerifiedEntry};
use hk32f030m::{
    cortex_m::interrupt::CriticalSection,
    hal::{
        clock::{self, BootPeripherals, ResetFlags},
        gpio,
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        startup::{GpioUpdate, StartupPlan, second_gpio_offset, startup_plan_len},
        system,
        time::MillisecondTick,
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

static STARTUP: StartupPlan<
    { startup_plan_len(BEFORE_LATCH, AFTER_LATCH) },
    { second_gpio_offset(BEFORE_LATCH) },
> = StartupPlan::new(BEFORE_LATCH, AFTER_LATCH);

pub(super) struct WakePending {
    peripherals: BootPeripherals,
    reset: ResetFlags,
    recovery_indicator: RecoveryIndicator,
}

impl WakePending {
    /// Call once on entry with exclusive access to the boot hardware.
    #[inline(always)]
    #[expect(
        unsafe_code,
        clippy::multiple_unsafe_ops_per_block,
        reason = "initialize the exclusively owned reset hardware in order"
    )]
    pub(super) unsafe fn from_reset() -> Self {
        system::disable_interrupts();
        // SAFETY: the caller owns the reset hardware. HSI and the peripheral
        // clocks are ready before their users, and the headlights are preset low.
        unsafe {
            let reset = ResetFlags::take();
            clock::init_hsi_32mhz(CLOCK_WAIT_LIMIT);
            STARTUP.configure_clocks();
            clock::wait_for_hsi_clock(CLOCK_WAIT_LIMIT);
            let peripherals = BootPeripherals::initialize_32mhz();
            gpio::reset_pins::<GPIOC_BASE, HEADLIGHTS>();
            STARTUP.configure_first_gpio();
            Self {
                peripherals,
                reset,
                recovery_indicator: RecoveryIndicator(()),
            }
        }
    }

    #[inline(always)]
    pub(super) fn latch_power(self) -> PoweredBoard {
        if self.reset.is_cold_boot() {
            // Wake on a button press or after the BMS/charger settle window.
            button::wait_for_wake_press(&self.peripherals.tick);
        }

        Buzzer::default().deactivate();
        gpio::set_pins::<GPIOA_BASE, LATCH_AND_LED>();
        gpio::reset_pins::<GPIOD_BASE, { Pin::<GPIOD_BASE, STATUS_BAR_DATA>::new().bit() }>();
        #[expect(unsafe_code, reason = "apply the GPIO plan after presetting outputs")]
        // SAFETY: WakePending owns clocked GPIO, with output levels preset above.
        unsafe {
            STARTUP.configure_second_gpio()
        };

        PoweredBoard {
            peripherals: self.peripherals,
            reset: self.reset,
            recovery_indicator: self.recovery_indicator,
        }
    }
}

pub(super) struct PoweredBoard {
    peripherals: BootPeripherals,
    reset: ResetFlags,
    recovery_indicator: RecoveryIndicator,
}

impl PoweredBoard {
    /// Try the verified app or return the hardware needed to shut down.
    #[inline(always)]
    pub(super) fn prepare_handoff(self) -> Result<Handoff, Shutdown> {
        let entry = install::maintenance(
            &self.peripherals.uart1,
            &self.peripherals.tick,
            self.reset,
            &self.recovery_indicator,
        );
        let handoff = entry.and_then(|entry| {
            #[expect(unsafe_code, reason = "lock the configured GPIO before app handoff")]
            // SAFETY: PoweredBoard owns the clocked GPIO ports.
            let ports_locked = unsafe { gpio::lock_boot_ports() }?;
            Some(Handoff {
                entry,
                _ports_locked: ports_locked,
            })
        });
        handoff.ok_or(Shutdown {
            tick: self.peripherals.tick,
            recovery_indicator: self.recovery_indicator,
        })
    }
}

pub(super) struct Shutdown {
    tick: MillisecondTick,
    recovery_indicator: RecoveryIndicator,
}

impl Shutdown {
    #[inline(always)]
    pub(super) fn power_off(self) -> ! {
        self.recovery_indicator.set(false);
        gpio::reset_pins::<GPIOA_BASE, LATCH_AND_BUZZER>();
        gpio::reset_pins::<GPIOC_BASE, HEADLIGHTS>();
        wait_for_wake(&self.tick)
    }
}

pub(super) struct Handoff {
    entry: VerifiedEntry,
    _ports_locked: gpio::PortsLocked,
}

impl Handoff {
    #[inline(always)]
    pub(super) fn boot(self) -> ! {
        Watchdog::start(IwdgPrescaler::Div256, IWDG_RELOAD_3S);
        #[expect(unsafe_code, reason = "jump to the verified app Thumb entry")]
        // SAFETY: Handoff carries the verified entry and the GPIO lock proof.
        // Interrupts remain masked and thread mode still uses the MSP.
        unsafe {
            system::jump_with_msp(hk32f030m::INITIAL_MSP, self.entry.address())
        }
    }
}

// Constructed only after reset entry masks interrupts for the bootloader.
pub(super) struct RecoveryIndicator(());

impl RecoveryIndicator {
    #[inline(never)]
    pub(super) fn set(&self, on: bool) {
        // Steady dim cyan-blue across the status bar.
        const RECOVERY: Grb = Grb::new(0, 16, 32);
        StatusLed::default().set_active(on);
        #[expect(
            unsafe_code,
            reason = "adapt the bootloader's interrupt mask to the LED driver"
        )]
        // SAFETY: while this indicator can be used, the bootloader keeps interrupts masked.
        let interrupts_masked = unsafe { CriticalSection::new() };
        status_bar().fill_grb_masked::<10>(if on { RECOVERY } else { Grb::OFF }, interrupts_masked);
    }
}
