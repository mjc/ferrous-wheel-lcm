//! Sample the active-low power button during cold boot and recovery.
use core::{iter::repeat_with, num::NonZeroU32};
use hk32f030m::hal::time::MillisecondTick;
use hk32f030m::{
    hal::gpio,
    regs::{GPIOC_BASE, Pin},
};

const COLD_BOOT_WAIT_MS: NonZeroU32 = NonZeroU32::new(500).unwrap();
const RELEASE_DEBOUNCE_MS: NonZeroU32 = NonZeroU32::new(50).unwrap();
const HOLD_MS: NonZeroU32 = NonZeroU32::new(4_000).unwrap();
const RELEASE_WAIT_MS: NonZeroU32 = NonZeroU32::new(10_240).unwrap();

// PC3 is active low. Compare the sampled pin with its electrical level.
const BUTTON_BIT: u32 = Pin::<GPIOC_BASE, 3>::new().bit();
#[derive(Clone, Copy)]
struct ButtonLevel(u32);

impl ButtonLevel {
    const RELEASED: Self = Self(BUTTON_BIT);
    const PRESSED: Self = Self(0);

    fn is_sampled(self) -> bool {
        (gpio::read_idr::<GPIOC_BASE>() ^ self.0) & BUTTON_BIT == 0
    }
}

pub(super) fn wait_for_wake_press(tick: &MillisecondTick) {
    // Count released samples until the first press or the settle deadline.
    let _ = wait_button(
        tick,
        ButtonLevel::RELEASED,
        COLD_BOOT_WAIT_MS,
        NonZeroU32::MIN,
    );
}

pub(super) fn recovery_requested(tick: &MillisecondTick) -> bool {
    wait_button(tick, ButtonLevel::PRESSED, HOLD_MS, RELEASE_DEBOUNCE_MS)
}

pub(super) fn wait_for_release(tick: &MillisecondTick) {
    let _ = wait_button(
        tick,
        ButtonLevel::PRESSED,
        RELEASE_WAIT_MS,
        RELEASE_DEBOUNCE_MS,
    );
}

/// Count matching samples up to the limit. A sustained opposite level
/// ends the wait early (50 released samples during recovery, one at cold boot).
#[inline(never)]
fn wait_button(
    tick: &MillisecondTick,
    want: ButtonLevel,
    samples: NonZeroU32,
    tolerance: NonZeroU32,
) -> bool {
    let mut left = samples.get();
    let tolerance = tolerance.get();
    let mut grace = tolerance;
    repeat_with(|| want.is_sampled())
        .map_while(|matched| {
            if matched {
                grace = tolerance;
                left -= 1;
            } else {
                grace -= 1;
                if grace == 0 {
                    return None;
                }
            }
            Some(left)
        })
        .any(|remaining| {
            while !tick.tick() {}
            remaining == 0
        })
}
