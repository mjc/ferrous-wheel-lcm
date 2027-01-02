//! Board startup and park-until-wake shared by both bootloader slots.
mod button;

use super::{Buzzer, StatusLed, status_bar, wait_for_wake};
use hk32f030m::{
    MainFlashPage,
    hal::{
        gpio,
        iwdg::{IwdgPrescaler, IwdgReload, Watchdog},
        startup::{
            GpioUpdate, PolledHardware, ResetEntry, StartupPlan, second_gpio_offset,
            startup_plan_len,
        },
    },
    regs::{
        AlternateFunction, GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, OutputSpeed, OutputType,
        Pin, PinMode, PortConfig, Pull,
    },
};
use lcm_core::anim::BAR_PIXELS;
use lcm_protocol::update::{BL_BASE, BodyPage, BootSlot, SLOT_B_BASE, SlotBodyPage};
use vesc_leds::Grb;

/// An installation whose commit page has been invalidated.
pub struct SlotInstall<const BASE: u32>(());

/// Every body page in this slot has been processed successfully.
pub struct BodyComplete<const BASE: u32>(());

impl<const BASE: u32> SlotInstall<BASE> {
    /// Invalidate the commit page before starting body writes.
    #[inline(always)]
    pub fn begin<Error>(
        erase: impl FnOnce(MainFlashPage) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        erase(BootSlot::<BASE>::COMMIT_PAGE)?;
        Ok(Self(()))
    }
}

impl SlotInstall<BL_BASE> {
    /// Visit every resident page after the header, including unchanged pages.
    #[inline(always)]
    pub fn write_body<Error>(
        self,
        write: impl FnMut(SlotBodyPage<BL_BASE>) -> Result<(), Error>,
    ) -> Result<BodyComplete<BL_BASE>, Error> {
        BootSlot::<BL_BASE>::body_pages().try_for_each(write)?;
        Ok(BodyComplete(()))
    }
}

impl SlotInstall<SLOT_B_BASE> {
    /// Visit the entire application body in wire order, excluding the manifest.
    #[inline(always)]
    pub fn write_body<Error>(
        self,
        mut write: impl FnMut(&Self, BodyPage) -> Result<(), Error>,
    ) -> Result<BodyComplete<SLOT_B_BASE>, Error> {
        BodyPage::all().try_for_each(|page| write(&self, page))?;
        Ok(BodyComplete(()))
    }
}

impl<const BASE: u32> BodyComplete<BASE> {
    /// Restore the slot's commit page after the full body traversal.
    #[inline(always)]
    pub fn commit<Error>(
        self,
        write: impl FnOnce(MainFlashPage) -> Result<(), Error>,
    ) -> Result<(), Error> {
        write(BootSlot::<BASE>::COMMIT_PAGE)
    }
}

const CLOCK_WAIT_LIMIT: u32 = 1 << 16;

const STATUS_LED: u8 = 1;
const POWER_LATCH: u8 = super::POWER_LATCH_PIN;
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

/// Configure the board, observe the cold-wake window, and latch power.
#[inline(always)]
#[must_use]
pub fn start(entry: ResetEntry) -> PolledHardware {
    let wake = STARTUP.begin(
        entry,
        CLOCK_WAIT_LIMIT,
        gpio::reset_pins::<GPIOC_BASE, HEADLIGHTS>,
    );
    if wake.reset_flags().is_cold_boot() {
        button::wait_for_wake_press(&wake.peripherals().tick);
    }
    wake.finish(|| {
        Buzzer::default().deactivate();
        gpio::set_pins::<GPIOA_BASE, LATCH_AND_LED>();
        gpio::reset_pins::<GPIOD_BASE, { Pin::<GPIOD_BASE, STATUS_BAR_DATA>::new().bit() }>();
    })
}

/// Whether the button has been held long enough to request UART recovery.
#[inline]
#[must_use]
pub fn recovery_requested(hardware: &PolledHardware) -> bool {
    button::recovery_requested(&hardware.peripherals().tick)
}

/// Wait for release after a recovery request.
#[inline]
pub fn wait_for_recovery_release(hardware: &PolledHardware) {
    button::wait_for_release(&hardware.peripherals().tick);
}

/// Arm the boot watchdog before an update or an application handoff.
#[inline(always)]
pub fn arm_watchdog() {
    const RELOAD_3S: IwdgReload = IwdgReload::new(1335);
    Watchdog::start(IwdgPrescaler::Div256, RELOAD_3S);
}

/// Clear the indicators, release the power latch, and wait for a fresh wake.
#[inline(always)]
pub fn park(hardware: PolledHardware) -> ! {
    recovery_led(&hardware, false);
    gpio::reset_pins::<GPIOA_BASE, LATCH_AND_BUZZER>();
    gpio::reset_pins::<GPIOC_BASE, HEADLIGHTS>();
    wait_for_wake(&hardware.peripherals().tick)
}

/// Set the steady recovery indicator.
#[inline(never)]
pub fn recovery_led(hardware: &PolledHardware, on: bool) {
    // Steady dim cyan-blue across the status bar.
    const RECOVERY: Grb = Grb::new(0, 16, 32);
    StatusLed::default().set_active(on);
    status_bar().fill_grb_masked::<BAR_PIXELS>(
        if on { RECOVERY } else { Grb::OFF },
        hardware.critical_section(),
    );
}
