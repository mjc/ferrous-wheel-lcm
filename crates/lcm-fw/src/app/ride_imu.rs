//! A sample may wait for the UART. Permission to send it lasts only until
//! the next mutation of the app, including a telemetry or settings change.

use core::marker::PhantomData;
use lcm_core::Motion;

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
    pub(crate) fn qualify(self, app: &App) -> Result<Ready<'_>, Self> {
        // The display can retain the last riding sample after a missed poll.
        if app.telemetry.is_fresh()
            && app.store.prefs.enable_status_leds()
            && let Some(sample) = app.telemetry.current_ref()
            && let Motion::Riding { .. } = sample.motion
        {
            Ok(Ready(PhantomData))
        } else {
            Err(self)
        }
    }
}

impl Ready<'_> {
    pub(crate) fn begin(
        self,
        uart: &mut UartSession<PollKind, Exchange>,
        port: &mut impl UartPort,
        now_ms: u8,
    ) {
        uart.begin(port, Exchange::Poll(PollRequest::Imu), now_ms);
    }
}
