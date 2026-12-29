//! Only a new, deliberate hold while continuously parked can drop PA2.

#![forbid(unsafe_code)]

use core::time::Duration;

use lcm_core::Telemetry;

/// Target foreground period, including time spent waiting for UART replies.
const FRAME: Duration = Duration::from_millis(76);
/// Nominal foreground period in milliseconds for the board clock.
pub const IDLE_TICK_MS: u32 = {
    assert!(FRAME.as_secs() == 0 && FRAME.subsec_millis() > 0);
    FRAME.subsec_millis()
};

/// Convert physical durations at compile time. Missed polls count samples separately.
pub(crate) struct Frames(u16);

impl Frames {
    const fn checked(count: u128) -> Self {
        assert!(count <= 65_535, "frame count exceeds u16");
        let [lo, hi, ..] = count.to_le_bytes();
        Self(u16::from_le_bytes([lo, hi]))
    }

    pub(crate) const fn nearest(duration: Duration) -> Self {
        Self::checked((duration.as_nanos() + FRAME.as_nanos() / 2) / FRAME.as_nanos())
    }

    const fn at_least(duration: Duration) -> Self {
        Self::checked(duration.as_nanos().div_ceil(FRAME.as_nanos()))
    }

    pub(crate) const fn count(self) -> u16 {
        self.0
    }

    pub(crate) const fn short(self) -> u8 {
        let [lo, hi] = self.0.to_le_bytes();
        assert!(hi == 0, "frame count exceeds u8");
        lo
    }
}

/// Number of consecutive fresh parked samples required after button release.
const SHUTDOWN_HOLD_SAMPLES: u8 = 31;
/// Time in Active before entering Parked.
pub const IDLE_ACTIVE_TICKS: u16 = Frames::nearest(Duration::from_secs(4)).count();
/// Time in Parked before entering Dozing.
pub const IDLE_PARKED_TICKS: u16 = Frames::nearest(Duration::from_secs(120)).count();
/// Time in Dozing before the shutdown warning.
pub const IDLE_DOZING_TICKS: u16 = IDLE_SHUTDOWN_AT - IDLE_DOZING_AT;
/// Give the rider at least a second to abort shutdown.
pub const IDLE_SHUTDOWN_WARN_TICKS: u16 = Frames::at_least(Duration::from_secs(1)).count();

/// Cumulative tick threshold entering [`IdleMode::Parked`].
pub const IDLE_PARKED_AT: u16 = IDLE_ACTIVE_TICKS;
/// Cumulative tick threshold entering [`IdleMode::Dozing`] (`51 << 5`, Thumb-1 immediate).
pub const IDLE_DOZING_AT: u16 = IDLE_PARKED_AT + IDLE_PARKED_TICKS;
/// Cumulative tick threshold entering [`IdleMode::ShuttingDown`] (`248 << 5`, Thumb-1 immediate).
// Round down to a 32-frame boundary to retain the Thumb-1 shifted immediate.
pub const IDLE_SHUTDOWN_AT: u16 =
    (IDLE_DOZING_AT + Frames::nearest(Duration::from_secs(8 * 60)).count()) & !31;
/// Cumulative tick threshold entering [`IdleMode::Off`].
pub const IDLE_OFF_AT: u16 = IDLE_SHUTDOWN_AT + IDLE_SHUTDOWN_WARN_TICKS;

const _: () = {
    assert!(IDLE_DOZING_AT == 51 << 5);
    assert!(IDLE_SHUTDOWN_AT == 248 << 5);
};

/// Tiered idle auto-shutdown mode (`Active -> Parked -> Dozing -> ShuttingDown -> Off`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum IdleMode {
    /// Recently active or riding; full lighting and status bar.
    #[default]
    Active,
    /// Parked past 4 s; normal idle lighting.
    Parked,
    /// Parked past 2 min 4 s; dimmed headlights and status bar.
    Dozing,
    /// Parked past 10 min 4 s; ~1 s abortable warning chirp and flash.
    ShuttingDown,
    /// Warning elapsed while continuously parked; drop `PA2` power latch.
    Off,
}

/// Pure host-testable tiered idle auto-shutdown timer backed by a single `u16` tick counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdleTimer {
    ticks: u16,
}

impl IdleTimer {
    /// Create a fresh idle timer in [`IdleMode::Active`].
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self { ticks: 0 }
    }

    /// Return the current [`IdleMode`] derived from the elapsed parked tick count.
    #[inline(always)]
    #[must_use]
    pub const fn mode(self) -> IdleMode {
        if self.ticks < IDLE_PARKED_AT {
            IdleMode::Active
        } else if self.ticks < IDLE_DOZING_AT {
            IdleMode::Parked
        } else if self.ticks < IDLE_SHUTDOWN_AT {
            IdleMode::Dozing
        } else if self.ticks < IDLE_OFF_AT {
            IdleMode::ShuttingDown
        } else {
            IdleMode::Off
        }
    }

    /// Return the elapsed parked tick count.
    #[inline(always)]
    #[must_use]
    pub const fn ticks(self) -> u16 {
        self.ticks
    }

    /// Advance the idle timer on a scheduled non-telemetry slot (e.g. IMU poll)
    /// using button state and whether the last telemetry poll was fresh and parked.
    ///
    /// - A button press immediately resets to [`IdleMode::Active`].
    /// - With `last_fresh_parked == true`, elapsed time advances by one slot so
    ///   7-poll + 1-IMU cadences track real 76 ms intervals, while never starting
    ///   a new [`IdleMode::ShuttingDown`] warning (holds at `IDLE_SHUTDOWN_AT - 1`)
    ///   and never finishing automatic shutdown or returning [`IdleMode::Off`]
    ///   (holds/clamps at `IDLE_OFF_AT - 1`).
    /// - With `last_fresh_parked == false` (missing, stale, unsafe, or non-parked
    ///   control/telemetry), time never advances and any warning/shutdown state
    ///   clamps back below [`IdleMode::ShuttingDown`].
    pub fn observe_imu_slot(&mut self, pressed: bool, last_fresh_parked: bool) -> IdleMode {
        if !last_fresh_parked || pressed {
            return self.update(pressed, ShutdownEvidence::Missing);
        }
        let limit = if self.ticks < IDLE_SHUTDOWN_AT {
            IDLE_SHUTDOWN_AT - 1
        } else {
            IDLE_OFF_AT - 1
        };
        self.ticks = (self.ticks + 1).min(limit);
        self.mode()
    }

    /// Advance the idle timer for one foreground tick.
    ///
    /// - A button press, [`ShutdownEvidence::Unsafe`], or [`ShutdownEvidence::VescParked`]
    ///   (no Refloat/FOB balance/footpad state) immediately resets to [`IdleMode::Active`].
    /// - [`ShutdownEvidence::Parked`] advances through all tiers to [`IdleMode::Off`].
    /// - [`ShutdownEvidence::Missing`] never advances and clamps below
    ///   [`IdleMode::ShuttingDown`] so lost telemetry can never finish an automatic shutdown.
    pub fn update(&mut self, pressed: bool, evidence: ShutdownEvidence) -> IdleMode {
        if pressed {
            self.ticks = 0;
        } else {
            match evidence {
                ShutdownEvidence::Unsafe | ShutdownEvidence::VescParked => self.ticks = 0,
                ShutdownEvidence::Parked if self.ticks < IDLE_OFF_AT => self.ticks += 1,
                ShutdownEvidence::Parked => {}
                ShutdownEvidence::Missing if self.ticks >= IDLE_SHUTDOWN_AT => {
                    self.ticks = IDLE_SHUTDOWN_AT - 1;
                }
                ShutdownEvidence::Missing => {}
            }
        }
        self.mode()
    }
}

/// Armed/disarmed state of the guarded shutdown hold counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ShutdownHold {
    /// Hold canceled or not yet armed by observing a released button.
    #[default]
    Disarmed,
    /// Released button observed; counting consecutive parked-and-pressed samples.
    Armed { held_samples: u8 },
}

/// Classification of the current tick's telemetry for guarded shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownEvidence {
    /// Fresh, idle Refloat/FOB telemetry qualifying for guarded and automatic idle shutdown.
    Parked,
    /// Fresh, stationary generic VESC `GET_VALUES` fallback (no Refloat/FOB present).
    /// Allows deliberate manual button-hold shutdown only.
    VescParked,
    /// Fresh telemetry that does not qualify (riding, charging, pads, handtest, or motion/load).
    Unsafe,
    /// No telemetry received this tick (missed poll, decode error, or disabled Refloat module).
    Missing,
}

/// Sample at intervals of at least 50 ms. Unsafe telemetry always cancels the hold.
#[derive(Default)]
pub struct Shutdown {
    hold: ShutdownHold,
}

impl Shutdown {
    /// Process button state on a scheduled non-telemetry tick (e.g. IMU poll):
    /// releasing the button immediately cancels any in-progress hold, while
    /// keeping the button pressed pauses without advancing toward shutdown.
    pub fn observe_button_without_poll(&mut self, pressed: bool) {
        if !pressed {
            self.hold = ShutdownHold::Armed { held_samples: 0 };
        }
    }

    /// Require a released button followed by 31 qualifying samples.
    ///
    /// Both [`ShutdownEvidence::Parked`] and stationary generic VESC fallback
    /// ([`ShutdownEvidence::VescParked`]) qualify for manual shutdown.
    /// [`ShutdownEvidence::Missing`] qualifies only when `allow_missing` is
    /// `true` (no recent unsafe riding/motion telemetry).
    pub fn update(
        &mut self,
        pressed: bool,
        evidence: ShutdownEvidence,
        allow_missing: bool,
    ) -> bool {
        let qualifies = match evidence {
            ShutdownEvidence::Parked | ShutdownEvidence::VescParked => true,
            ShutdownEvidence::Unsafe => false,
            ShutdownEvidence::Missing => allow_missing,
        };
        self.sample_parked(pressed, qualifies)
    }

    /// Require a released button followed by 31 fresh parked samples.
    pub fn sample_parked(&mut self, pressed: bool, parked: bool) -> bool {
        match (self.hold, pressed, parked) {
            (_, false, _) => {
                self.hold = ShutdownHold::Armed { held_samples: 0 };
                false
            }
            (_, true, false) => {
                self.hold = ShutdownHold::Disarmed;
                false
            }
            (ShutdownHold::Disarmed, true, true) => false,
            (ShutdownHold::Armed { held_samples }, true, true) => {
                let next = held_samples + 1;
                if next >= SHUTDOWN_HOLD_SAMPLES {
                    true
                } else {
                    self.hold = ShutdownHold::Armed { held_samples: next };
                    false
                }
            }
        }
    }

    /// Require a released button followed by 31 fresh parked samples.
    pub fn sample(&mut self, pressed: bool, t: Option<&Telemetry>) -> bool {
        self.sample_parked(
            pressed,
            t.is_some_and(Telemetry::is_safe_parked_for_shutdown),
        )
    }
}

#[cfg(test)]
mod tests;
