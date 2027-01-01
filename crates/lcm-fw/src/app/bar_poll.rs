//! Only the current bar source can grant a supplemental poll. A grant
//! borrows the app until use, so no telemetry or settings change can intervene.

use super::App;
use core::marker::PhantomData;

pub enum BarPoll<'app> {
    #[cfg(feature = "pixel-stream")]
    Pixels(PixelGrant<'app>),
    #[cfg(feature = "imu-probe")]
    Ride(RideGrant<'app>),
}

#[cfg(feature = "pixel-stream")]
pub struct PixelGrant<'app>(PhantomData<&'app App>);

#[cfg(feature = "imu-probe")]
pub struct RideGrant<'app>(PhantomData<&'app App>);

#[cfg(all(feature = "pixel-stream", target_os = "none"))]
impl PixelGrant<'_> {
    pub(crate) fn begin(
        self,
        uart: &mut crate::uart::UartSession<super::PollKind, super::Exchange>,
        port: &mut impl crate::uart::UartPort,
        now_ms: u8,
    ) {
        uart.begin(port, super::Exchange::Pixels, now_ms);
    }
}

impl App {
    pub(crate) fn bar_poll(&self) -> Option<BarPoll<'_>> {
        if !self.store.prefs.enable_status_leds() {
            return None;
        }
        #[cfg(feature = "pixel-stream")]
        if self.lighting.stream.active() {
            return Some(BarPoll::Pixels(PixelGrant(PhantomData)));
        }
        #[cfg(feature = "imu-probe")]
        {
            use lcm_core::{anim::Effect, prefs::AnimSlot};
            // Cached display data cannot authorize another probe.
            if self.telemetry.is_riding()
                && self.store.prefs.animation(AnimSlot::Ride) != Effect::Off
            {
                return Some(BarPoll::Ride(RideGrant(PhantomData)));
            }
        }
        None
    }
}
