//! Sample the active-low power button during cold boot and recovery.
use hk32f030m::{
    hal::{gpio, time::MillisecondTick},
    regs::{GPIOC_BASE, Pin},
};

const COLD_BOOT_WAIT_MS: u32 = 500;
const RELEASE_DEBOUNCE_MS: u32 = 50;
const HOLD_MS: u32 = 4_000;
const RELEASE_WAIT_MS: u32 = 10 << 10;

pub(super) fn wait_for_wake_press(tick: &MillisecondTick) {
    let _ = wait_button(
        tick,
        Pin::<GPIOC_BASE, 3>::new().bit(),
        COLD_BOOT_WAIT_MS,
        1,
    );
}

pub(super) fn recovery_requested(tick: &MillisecondTick) -> bool {
    wait_button(tick, 0, HOLD_MS, RELEASE_DEBOUNCE_MS)
}

pub(super) fn wait_for_release(tick: &MillisecondTick) {
    let _ = wait_button(tick, 0, RELEASE_WAIT_MS, RELEASE_DEBOUNCE_MS);
}

/// Count matching samples up to the limit. A sustained opposite level
/// ends the wait early (50 released samples during recovery, one at cold boot).
#[inline(never)]
fn wait_button(tick: &MillisecondTick, want_high_bit: u32, mut left: u32, tolerance: u32) -> bool {
    const BUTTON_BIT: u32 = Pin::<GPIOC_BASE, 3>::new().bit();
    let mut miss = tolerance;
    loop {
        if (gpio::read_idr::<GPIOC_BASE>() ^ want_high_bit) & BUTTON_BIT == 0 {
            miss = tolerance;
            left -= 1;
        } else {
            miss -= 1;
            if miss == 0 {
                return false;
            }
        }
        while !tick.tick() {}
        if left == 0 {
            return true;
        }
    }
}
