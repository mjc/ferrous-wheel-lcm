//! Board pin assignments and ordered GPIO setup batches.
use hk32f030m::{
    hal::startup::{GpioRegister, GpioUpdate, StartupPlan, second_gpio_offset, startup_plan_len},
    regs::{
        AlternateFunction, GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE, OutputSpeed, OutputType,
        Pin, PinMode, PortConfig, Pull,
    },
};

const AF1: AlternateFunction = AlternateFunction::Af1;
const AF3: AlternateFunction = AlternateFunction::Af3;
const PORT_A: PortConfig<GPIOA_BASE> = PortConfig::empty()
    .mode::<1>(PinMode::Output)
    .mode::<2>(PinMode::Output)
    .mode::<3>(PinMode::Output);
const PORT_B: PortConfig<GPIOB_BASE> = PortConfig::empty()
    .alternate::<4>(AF3)
    .mode::<4>(PinMode::AlternateFunction);
// Leave PC5 as a floating input on every board: ADV2 ties PC5 to PD2/CHG_IN,
// and V3.4/PintV boards keep PC5 in its hardware reset Hi-Z state (never driven).
const HEADLIGHTS: u32 = Pin::<GPIOC_BASE, 6>::new().bit() | Pin::<GPIOC_BASE, 7>::new().bit();
pub(super) const GPIOC_RESET_MASK: u32 = HEADLIGHTS;
const PORT_C: PortConfig<GPIOC_BASE> = PortConfig::empty()
    .pull::<3>(Pull::Up)
    .mode::<3>(PinMode::Input)
    .mode::<4>(PinMode::Analog)
    .pull::<5>(Pull::None)
    .mode::<5>(PinMode::Input)
    .mode::<6>(PinMode::Output)
    .mode::<7>(PinMode::Output);
const PORT_D: PortConfig<GPIOD_BASE> = PortConfig::empty()
    .alternate::<1>(AF1)
    .otype::<1>(OutputType::PushPull)
    .mode::<1>(PinMode::AlternateFunction)
    .mode::<2>(PinMode::Analog)
    .mode::<3>(PinMode::Analog)
    .speed::<4>(OutputSpeed::Medium)
    .mode::<4>(PinMode::Output)
    .alternate::<6>(AF1)
    .otype::<6>(OutputType::OpenDrain)
    .mode::<6>(PinMode::AlternateFunction);

const BEFORE_LATCH: &[GpioUpdate] = &[
    GpioUpdate::new(PORT_C, GpioRegister::Pull),
    GpioUpdate::new(PORT_C, GpioRegister::Mode),
];

const AFTER_LATCH: &[GpioUpdate] = &[
    GpioUpdate::new(PORT_A, GpioRegister::Mode),
    GpioUpdate::new(PORT_B, GpioRegister::AlternateLow),
    GpioUpdate::new(PORT_B, GpioRegister::Mode),
    GpioUpdate::new(PORT_D, GpioRegister::AlternateLow),
    GpioUpdate::new(PORT_D, GpioRegister::OutputType),
    GpioUpdate::new(PORT_D, GpioRegister::Speed),
    GpioUpdate::new(PORT_D, GpioRegister::Mode),
];

pub(super) static STARTUP: StartupPlan<
    { startup_plan_len(BEFORE_LATCH, AFTER_LATCH) },
    { second_gpio_offset(BEFORE_LATCH) },
> = StartupPlan::new(BEFORE_LATCH, AFTER_LATCH);
