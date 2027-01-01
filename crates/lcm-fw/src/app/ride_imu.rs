//! A sample may wait for the UART. Permission to send it lasts only until
//! the next mutation of the app, including a telemetry or settings change.

use core::marker::PhantomData;
use lcm_core::{anim::Effect, prefs::AnimSlot};

use super::{App, Exchange, HEADLIGHT_PERIOD_MS, PollKind, PollRequest};
use crate::uart::{UartPort, UartSession};

/// One pending opportunity, independent of any request already in flight.
pub struct Due(());

/// A single supplemental request qualified against the current app state.
pub struct Ready<'app>(PhantomData<&'app App>);

impl App {
    pub(crate) const fn ride_imu_due(&self) -> Option<Due> {
        // Sample before tick_1ms advances the shared lighting clock.
        const _: () = assert!(HEADLIGHT_PERIOD_MS == 20);
        if self.headlight_div.spare_ticks() == 0 {
            Some(Due(()))
        } else {
            None
        }
    }
}

impl Due {
    /// Consume the pending request only when the current ride permits it.
    pub(crate) fn qualify<'a>(pending: &mut Option<Self>, app: &'a App) -> Option<Ready<'a>> {
        // A primary reply can transfer the bar to Refloat while this
        // request waits for the UART. Check before granting the sample.
        #[cfg(feature = "pixel-stream")]
        if app.lighting.stream.active() {
            return None;
        }
        // The display can retain the last riding sample after a missed poll.
        if app.telemetry.is_riding()
            && app.store.prefs.enable_status_leds()
            && app.store.prefs.animation(AnimSlot::Ride) != Effect::Off
        {
            pending.take().map(|_| Ready(PhantomData))
        } else {
            None
        }
    }
}

impl Ready<'_> {
    pub(crate) fn begin(
        self,
        port: &mut impl UartPort,
        now_ms: u8,
        window: Window<'_>,
    ) -> InFlight {
        window
            .uart
            .begin(port, Exchange::Poll(PollRequest::Imu), now_ms);
        InFlight(window.deadline)
    }
}

/// Time reserved before the next normal exchange. No request can be started
/// without both this window and a fresh ride grant.
pub struct Window<'uart> {
    uart: &'uart mut UartSession<PollKind, Exchange>,
    deadline: u8,
}

impl<'uart> Window<'uart> {
    pub(crate) fn reserve(
        uart: &'uart mut UartSession<PollKind, Exchange>,
        spare: u8,
    ) -> Option<Self> {
        const REPLY_MS: u8 = 8;
        const MARGIN_MS: u8 = 2;
        if uart.is_idle() && spare >= REPLY_MS + MARGIN_MS {
            Some(Self {
                uart,
                deadline: spare - REPLY_MS,
            })
        } else {
            None
        }
    }
}

pub struct InFlight(u8);

pub enum Probe {
    Idle,
    Awaiting(InFlight),
    Disabled,
}

impl InFlight {
    /// Consume exactly one supplemental reply without advancing the regular
    /// orientation, battery, shutdown or button trackers.
    pub(crate) fn finish(self, app: &mut App, spare: u8, payload: Option<&[u8]>) -> Probe {
        // The primary countdown holds at zero while UART is busy.
        if spare >= self.0
            && let Some(sample) = payload.and_then(lcm_core::imu::decode_imu)
        {
            #[cfg(feature = "mercury")]
            app.lighting.mercury.observe(sample);
            #[cfg(not(feature = "mercury"))]
            let _ = (app, sample);
            Probe::Idle
        } else {
            #[cfg(feature = "mercury")]
            app.lighting.mercury.clear();
            Probe::Disabled
        }
    }
}
