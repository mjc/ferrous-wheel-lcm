//! Automatic idle shutdown requires fresh parked telemetry. A deliberate button hold accepts
//! parked or missing non-unsafe evidence and is cancelled by unsafe evidence; an active fault
//! allows an immediate kill after a fresh button press.

#![forbid(unsafe_code)]

use core::num::{NonZeroU8, NonZeroU16};
use core::time::Duration;

/// Target foreground period, including time spent waiting for UART replies.
const FRAME: Duration = Duration::from_millis(76);
/// Nominal foreground period in milliseconds for the board clock.
pub const IDLE_TICK_MS: u32 = {
    assert!(FRAME.as_secs() == 0 && FRAME.subsec_millis() > 0);
    FRAME.subsec_millis()
};
const _: () = assert!(IDLE_TICK_MS == 76);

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

    pub(crate) const fn at_least(duration: Duration) -> Self {
        Self::checked(duration.as_nanos().div_ceil(FRAME.as_nanos()))
    }

    pub(crate) const fn count(self) -> u16 {
        self.0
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

/// Cache the idle mode when the 76 ms counter changes so the 1 kHz loop only reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdleTimer {
    ticks: u16,
    mode: IdleMode,
}

impl IdleTimer {
    /// Create a fresh idle timer in [`IdleMode::Active`].
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ticks: 0,
            mode: IdleMode::Active,
        }
    }

    /// Return the current [`IdleMode`] derived from the elapsed parked tick count.
    #[must_use]
    pub const fn mode(self) -> IdleMode {
        self.mode
    }

    #[inline(never)]
    fn set_ticks(&mut self, ticks: u16) {
        self.ticks = ticks;
        self.mode = self.classify();
    }

    const fn classify(&self) -> IdleMode {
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
        *self = Self::new();
    }

    /// Hold in [`IdleMode::Dozing`] without entering [`IdleMode::ShuttingDown`].
    #[inline(always)]
    pub fn hold_dozing(&mut self) {
        if self.ticks >= IDLE_SHUTDOWN_AT {
            self.set_ticks(IDLE_SHUTDOWN_AT - 1);
        }
    }

    /// Reset an active dozing countdown back to the start of [`IdleMode::Dozing`]
    /// (for example after a charger top-up pulse) without waking back to `Active`.
    #[inline(always)]
    pub fn reset_dozing(&mut self) {
        if self.ticks > IDLE_DOZING_AT {
            self.set_ticks(IDLE_DOZING_AT);
        }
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
        self.set_ticks((self.ticks + 1).min(limit));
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
            *self = Self::new();
        } else {
            match evidence {
                ShutdownEvidence::Unsafe => *self = Self::new(),
                ShutdownEvidence::Parked if self.ticks < IDLE_OFF_AT => {
                    self.set_ticks(self.ticks + 1)
                }
                ShutdownEvidence::Parked => {}
                ShutdownEvidence::Missing if self.ticks >= IDLE_SHUTDOWN_AT => {
                    self.set_ticks(IDLE_SHUTDOWN_AT - 1);
                }
                ShutdownEvidence::Missing => {}
            }
        }
        self.mode()
    }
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
///
/// Compact 1-byte encoding: `0` = disarmed (button not yet released since boot/cancel),
/// `1..=SHUTDOWN_HOLD_SAMPLES` = armed with `state - 1` consecutive parked-and-pressed samples.
#[derive(Default)]
pub struct Shutdown {
    state: Option<NonZeroU8>,
}

const _: () = assert!(core::mem::size_of::<Shutdown>() == 1);

impl Shutdown {
    /// Return the current parked hold step (`0` when not holding, `1..=30` while holding).
    #[inline(always)]
    #[must_use]
    pub const fn hold_step(&self) -> u8 {
        match self.state {
            Some(state) => state.get().saturating_sub(1),
            None => 0,
        }
    }

    /// Process button state on a scheduled non-telemetry tick (e.g. IMU poll):
    /// releasing the button immediately cancels any in-progress hold, while
    /// keeping the button pressed pauses without advancing toward shutdown.
    pub fn observe_button_without_poll(&mut self, pressed: bool) {
        self.arm_on_release(pressed);
    }

    /// Require a released button followed by 31 non-unsafe samples.
    ///
    /// Both [`ShutdownEvidence::Parked`] and [`ShutdownEvidence::Missing`]
    /// (no Refloat/FOB telemetry, or stationary generic VESC fallback with no
    /// active riding guard) qualify for deliberate manual shutdown.
    pub fn update(&mut self, pressed: bool, evidence: ShutdownEvidence) -> bool {
        if self.arm_on_release(pressed) {
            return false;
        }
        if evidence == ShutdownEvidence::Unsafe {
            self.state = None;
            return false;
        }
        match self.state {
            None => false,
            Some(state) if state.get() >= SHUTDOWN_HOLD_SAMPLES => true,
            Some(state) => {
                self.state = NonZeroU8::new(state.get() + 1);
                false
            }
        }
    }

    /// Allow an immediate shutdown on a fresh button press while a fault is active.
    ///
    /// A button that has not been observed released since boot (or since the hold was
    /// disarmed) never triggers an immediate kill.
    pub fn immediate_fault_kill(&mut self, pressed: bool, fault_active: bool) -> bool {
        if self.arm_on_release(pressed) {
            return false;
        }
        fault_active && self.state.is_some()
    }

    #[inline(always)]
    fn arm_on_release(&mut self, pressed: bool) -> bool {
        if pressed {
            false
        } else {
            self.state = NonZeroU8::new(1);
            true
        }
    }
}

/// BMS-wait window after an ADV2 external shutdown request (`LCM_COMMAND_ID = 202`).
pub const EXTERNAL_SHUTDOWN_WAIT_MS: u16 = 4_000;

const EXTERNAL_SHUTDOWN_WAIT: NonZeroU16 = match NonZeroU16::new(EXTERNAL_SHUTDOWN_WAIT_MS) {
    Some(v) => v,
    #[expect(
        clippy::unreachable,
        reason = "EXTERNAL_SHUTDOWN_WAIT_MS (4_000) is statically non-zero"
    )]
    None => unreachable!(),
};

/// State of the ADV2 external shutdown animation/recovery window (`Power_Flag = 5`),
/// niche-packed into 2 bytes via `Option<NonZeroU16>` countdown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExternalShutdown {
    remaining_ms: Option<NonZeroU16>,
}

const _: () = assert!(core::mem::size_of::<ExternalShutdown>() == 2);

impl ExternalShutdown {
    /// Create a fresh idle tracker.
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self { remaining_ms: None }
    }

    /// Enter the BMS-wait shutdown window when ADV2 receives `[36, 202, 0, 1]`.
    ///
    /// Idempotent while already waiting so repeated frames cannot prevent recovery.
    pub fn trigger(&mut self) {
        if self.remaining_ms.is_none() {
            self.remaining_ms = Some(EXTERNAL_SHUTDOWN_WAIT);
        }
    }

    /// Whether the external shutdown animation/chirp window is active.
    #[inline(always)]
    #[must_use]
    pub const fn is_active(self) -> bool {
        self.remaining_ms.is_some()
    }

    /// Advance the BMS-wait window by `dt_ms` without dropping `PA2`.
    ///
    /// Returns `true` while still waiting (render shutdown animation/chirp), or `false`
    /// when idle or after recovering back to normal running state at [`EXTERNAL_SHUTDOWN_WAIT_MS`].
    pub fn tick_ms(&mut self, dt_ms: u16) -> bool {
        let Some(rem) = self.remaining_ms else {
            return false;
        };
        self.remaining_ms = NonZeroU16::new(rem.get().saturating_sub(dt_ms));
        self.remaining_ms.is_some()
    }
}

/// Consecutive missed polls after the VESC has been alive before raising a comm-timeout fault.
pub const COMM_TIMEOUT_MISSES: u8 = 5;

/// Tracks VESC communication health for ALCM comm-timeout faults and dead-VESC boot silence.
///
/// Compact 1-byte encoding: bit 7 (`ALIVE_BIT`) records whether any valid VESC reply has
/// been observed since boot, and bits `0..=6` (`MISS_MASK`, `0..=127`) hold the saturating
/// consecutive missed-poll count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommHealth {
    state: u8,
}

impl CommHealth {
    const ALIVE_BIT: u8 = 0x80;
    const MISS_MASK: u8 = 0x7f;
    const MAX_MISSES: u8 = Self::MISS_MASK;
    const FAULT_STATE: u8 = Self::ALIVE_BIT | COMM_TIMEOUT_MISSES;

    /// Create a fresh tracker before any valid VESC reply has been received.
    #[inline(always)]
    #[must_use]
    pub const fn new() -> Self {
        Self { state: 0 }
    }

    /// Record a valid VESC reply, marking the VESC alive and clearing any comm-timeout fault.
    #[inline(always)]
    pub fn record_reply(&mut self) {
        self.state = Self::ALIVE_BIT;
    }

    /// Record a missed VESC poll, saturating at `127`.
    #[inline(always)]
    pub fn record_miss(&mut self) {
        let misses = self.state & Self::MISS_MASK;
        if misses < Self::MAX_MISSES {
            self.state = (self.state & Self::ALIVE_BIT) | (misses + 1);
        }
    }

    /// Whether at least one valid VESC reply has been observed since boot.
    #[cfg(test)]
    #[inline(always)]
    #[must_use]
    pub const fn vesc_ever_alive(self) -> bool {
        self.state & Self::ALIVE_BIT != 0
    }

    /// Consecutive missed polls since the last valid reply (or boot).
    #[cfg(test)]
    #[inline(always)]
    #[must_use]
    pub const fn consecutive_misses(self) -> u8 {
        self.state & Self::MISS_MASK
    }

    /// Whether a VESC comm-timeout fault is active (`vesc_ever_alive` and `>= 5` misses).
    #[inline(always)]
    #[must_use]
    pub const fn comm_timeout_fault(self) -> bool {
        // High bit is `ALIVE_BIT` and low 7 bits are consecutive misses, so
        // `state >= FAULT_STATE` holds iff alive and `misses >= COMM_TIMEOUT_MISSES`.
        self.state >= Self::FAULT_STATE
    }
}

const _: () = {
    assert!(core::mem::size_of::<CommHealth>() == 1);
    assert!(CommHealth::ALIVE_BIT & CommHealth::MISS_MASK == 0);
    assert!(CommHealth::ALIVE_BIT | CommHealth::MISS_MASK == u8::MAX);
    assert!(CommHealth::ALIVE_BIT > CommHealth::MISS_MASK);
    assert!(CommHealth::MAX_MISSES == CommHealth::MISS_MASK);
    assert!(COMM_TIMEOUT_MISSES > 0);
    assert!(COMM_TIMEOUT_MISSES <= CommHealth::MAX_MISSES);
    assert!(CommHealth::FAULT_STATE == CommHealth::ALIVE_BIT + COMM_TIMEOUT_MISSES);
    assert!(CommHealth::FAULT_STATE > CommHealth::ALIVE_BIT);
    assert!(CommHealth::FAULT_STATE > CommHealth::MAX_MISSES);
};

#[cfg(test)]
mod tests;
