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

    /// Reset and cancel any running idle countdown while the settings menu is open.
    #[inline(always)]
    pub fn pause_for_config(&mut self) {
        self.ticks = 0;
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
    /// - A button press or [`ShutdownEvidence::Unsafe`] (riding, charging, active
    ///   footpads, handtest, or motion) immediately resets to [`IdleMode::Active`].
    /// - [`ShutdownEvidence::Parked`] advances through all tiers to [`IdleMode::Off`].
    /// - [`ShutdownEvidence::Missing`] (including stationary VESC fallback) never
    ///   advances and clamps below [`IdleMode::ShuttingDown`] so unconfirmed or
    ///   non-Refloat telemetry can never finish an automatic shutdown.
    pub fn update(&mut self, pressed: bool, evidence: ShutdownEvidence) -> IdleMode {
        if pressed {
            self.ticks = 0;
        } else {
            match evidence {
                ShutdownEvidence::Unsafe => self.ticks = 0,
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
    /// Fresh telemetry that does not qualify (riding, charging, pads, handtest, or motion/load),
    /// or missing telemetry while the sticky riding guard is blocked.
    Unsafe,
    /// No confirmed Refloat/FOB parked telemetry (missed poll, disabled header, or stationary
    /// generic VESC fallback) when no recent unsafe telemetry blocks manual shutdown.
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

    /// Require a released button followed by 31 non-unsafe samples.
    ///
    /// Both [`ShutdownEvidence::Parked`] and [`ShutdownEvidence::Missing`]
    /// (no Refloat/FOB telemetry, or stationary generic VESC fallback with no
    /// active riding guard) qualify for deliberate manual shutdown.
    pub fn update(&mut self, pressed: bool, evidence: ShutdownEvidence) -> bool {
        let qualifies = match evidence {
            ShutdownEvidence::Parked | ShutdownEvidence::Missing => true,
            ShutdownEvidence::Unsafe => false,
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

    /// Allow an immediate shutdown on a fresh button press while a fault is active.
    ///
    /// A button that has not been observed released since boot (or since the hold was
    /// disarmed) never triggers an immediate kill.
    pub fn immediate_fault_kill(&mut self, pressed: bool, fault_active: bool) -> bool {
        if !pressed {
            self.hold = ShutdownHold::Armed { held_samples: 0 };
            return false;
        }
        if !fault_active {
            return false;
        }
        match self.hold {
            ShutdownHold::Armed { .. } => true,
            ShutdownHold::Disarmed => false,
        }
    }
}

/// BMS-wait window after an ADV2 external shutdown request (`LCM_COMMAND_ID = 202`).
pub const EXTERNAL_SHUTDOWN_WAIT_MS: u16 = 4_000;

/// State of the ADV2 external shutdown animation/recovery window (`Power_Flag = 5`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExternalShutdown {
    /// Normal running state.
    #[default]
    Idle,
    /// Waiting up to [`EXTERNAL_SHUTDOWN_WAIT_MS`] for the BMS to cut power without dropping `PA2`.
    Waiting {
        /// Elapsed milliseconds since entering the BMS-wait window.
        elapsed_ms: u16,
    },
}

impl ExternalShutdown {
    /// Create a fresh tracker in [`ExternalShutdown::Idle`].
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self::Idle
    }

    /// Enter the BMS-wait shutdown window when ADV2 receives `[36, 202, 0, 1]`.
    ///
    /// Idempotent while already waiting so repeated frames cannot prevent recovery.
    pub fn trigger(&mut self) {
        if let Self::Idle = self {
            *self = Self::Waiting { elapsed_ms: 0 };
        }
    }

    /// Whether the external shutdown animation/chirp window is active.
    #[inline(always)]
    #[must_use]
    pub const fn is_active(self) -> bool {
        match self {
            Self::Idle => false,
            Self::Waiting { .. } => true,
        }
    }

    /// Elapsed milliseconds in the current BMS-wait window, or `0` when idle.
    #[inline(always)]
    #[must_use]
    pub const fn elapsed_ms(self) -> u16 {
        match self {
            Self::Idle => 0,
            Self::Waiting { elapsed_ms } => elapsed_ms,
        }
    }

    /// Cancel an active wait window immediately and return to [`ExternalShutdown::Idle`].
    #[inline(always)]
    pub fn cancel(&mut self) {
        *self = Self::Idle;
    }

    /// Advance the BMS-wait window by `dt_ms` without dropping `PA2`.
    ///
    /// Returns `true` while still waiting (render shutdown animation/chirp), or `false`
    /// when idle or after recovering back to normal running state at [`EXTERNAL_SHUTDOWN_WAIT_MS`].
    pub fn tick_ms(&mut self, dt_ms: u16) -> bool {
        match *self {
            Self::Idle => false,
            Self::Waiting { elapsed_ms } => {
                let next = elapsed_ms.saturating_add(dt_ms);
                if next >= EXTERNAL_SHUTDOWN_WAIT_MS {
                    *self = Self::Idle;
                    false
                } else {
                    *self = Self::Waiting { elapsed_ms: next };
                    true
                }
            }
        }
    }
}

/// Consecutive missed polls after the VESC has been alive before raising a comm-timeout fault.
pub const COMM_TIMEOUT_MISSES: u8 = 5;

/// Tracks VESC communication health for ALCM comm-timeout faults and dead-VESC boot silence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommHealth {
    vesc_ever_alive: bool,
    consecutive_misses: u8,
    silent_since_boot_ms: u32,
}

impl CommHealth {
    /// Create a fresh tracker before any valid VESC reply has been received.
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            vesc_ever_alive: false,
            consecutive_misses: 0,
            silent_since_boot_ms: 0,
        }
    }

    /// Record a valid VESC reply, marking the VESC alive and clearing any comm-timeout fault.
    #[inline(always)]
    pub fn record_reply(&mut self) {
        self.vesc_ever_alive = true;
        self.consecutive_misses = 0;
    }

    /// Record a missed VESC poll, saturating at `u8::MAX`.
    #[inline(always)]
    pub fn record_miss(&mut self) {
        self.consecutive_misses = self.consecutive_misses.saturating_add(1);
    }

    /// Advance boot-silence time by `dt_ms` while no valid VESC reply has ever arrived.
    #[inline(always)]
    pub fn tick_ms(&mut self, dt_ms: u32) {
        if !self.vesc_ever_alive {
            self.silent_since_boot_ms = self.silent_since_boot_ms.saturating_add(dt_ms);
        }
    }

    /// Whether at least one valid VESC reply has been observed since boot.
    #[inline(always)]
    #[must_use]
    pub const fn vesc_ever_alive(self) -> bool {
        self.vesc_ever_alive
    }

    /// Consecutive missed polls since the last valid reply (or boot).
    #[inline(always)]
    #[must_use]
    pub const fn consecutive_misses(self) -> u8 {
        self.consecutive_misses
    }

    /// Milliseconds elapsed since boot with no valid VESC reply (freezes once alive).
    #[inline(always)]
    #[must_use]
    pub const fn silent_since_boot_ms(self) -> u32 {
        self.silent_since_boot_ms
    }

    /// Whether a VESC comm-timeout fault is active (`vesc_ever_alive` and `>= 5` misses).
    #[inline(always)]
    #[must_use]
    pub const fn comm_timeout_fault(self) -> bool {
        self.vesc_ever_alive && self.consecutive_misses >= COMM_TIMEOUT_MISSES
    }
}

#[cfg(test)]
mod tests;
