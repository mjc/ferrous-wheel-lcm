//! Single-flight remote settings request/response session for [`super::BridgeState`].

use lcm_protocol::settings::{
    self, SettingsAction, SettingsRequest, SettingsResponse, SettingsSnapshot, SettingsStatus,
};
use vesc_protocol::wire_enum;

use crate::protocol::MAX_TX_CHUNK;

const UNSUPPORTED_POLL_THRESHOLD: u8 = 6;
const TIMEOUT_POLL_THRESHOLD: u8 = 12;
const TIMEOUT_STEP_TICKS: u16 = 600;

wire_enum! {
    /// Phase reported by `CMD_SETTINGS_POLL`.
    pub enum SettingsPhase {
        /// No request in flight and no unconsumed result.
        Idle = 0,
        /// Waiting for the next LCM app poll slot to transmit the request.
        Queued = 1,
        /// Request transmitted; awaiting a matching `seq` response from the LCM.
        WaitingReply = 2,
        /// Matching response received and stored in `snapshot`.
        Done = 3,
        /// Timed out waiting for the LCM to respond.
        Timeout = 4,
        /// Active LCM app polls continued with no settings response (old firmware).
        Unsupported = 5,
    }
}

/// Read-only snapshot encoded into `CMD_SETTINGS_POLL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsPollSnapshot<'a> {
    pub(crate) phase: SettingsPhase,
    pub(crate) seq: u8,
    pub(crate) op: u8,
    pub(crate) has_snapshot: bool,
    pub(crate) status: SettingsStatus,
    pub(crate) snapshot: &'a SettingsSnapshot,
}

#[derive(Clone, Copy)]
struct CachedSnapshot {
    status: SettingsStatus,
    snapshot: SettingsSnapshot,
}

enum Flight {
    Idle,
    Queued {
        action: SettingsAction,
        ticks_waited: u16,
        retries_left: u8,
    },
    WaitingReply {
        action: SettingsAction,
        polls_after_tx: u8,
        ticks_waited: u16,
        retries_left: u8,
    },
    Done,
    Timeout,
    Unsupported,
}

/// Single owner for remote settings state inside [`super::BridgeState`].
pub(super) struct SettingsSession {
    cached: Option<CachedSnapshot>,
    flight: Flight,
    last_seq: u8,
    last_op: u8,
}

impl SettingsSession {
    pub(super) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            cached: None,
            flight: Flight::Idle,
            last_seq: 0,
            last_op: 0,
        })
    }

    #[cfg(test)]
    pub(super) const fn new() -> Self {
        Self {
            cached: None,
            flight: Flight::Idle,
            last_seq: 0,
            last_op: 0,
        }
    }

    const fn phase(&self) -> SettingsPhase {
        match &self.flight {
            Flight::Idle => SettingsPhase::Idle,
            Flight::Queued { .. } => SettingsPhase::Queued,
            Flight::WaitingReply { .. } => SettingsPhase::WaitingReply,
            Flight::Done => SettingsPhase::Done,
            Flight::Timeout => SettingsPhase::Timeout,
            Flight::Unsupported => SettingsPhase::Unsupported,
        }
    }

    pub(super) const fn is_in_flight(&self) -> bool {
        match &self.flight {
            Flight::Queued { .. } | Flight::WaitingReply { .. } => true,
            Flight::Idle | Flight::Done | Flight::Timeout | Flight::Unsupported => false,
        }
    }

    pub(super) const fn has_snapshot(&self) -> bool {
        self.cached.is_some()
    }

    fn next_seq(&mut self) -> u8 {
        let next = self.last_seq.wrapping_add(1);
        self.last_seq = if next == 0 { 1 } else { next };
        self.last_seq
    }

    pub(super) fn queue(&mut self, action: SettingsAction) -> u8 {
        let seq = self.next_seq();
        self.last_op = action.to_raw().0.id();
        self.flight = Flight::Queued {
            action,
            ticks_waited: 0,
            retries_left: u8::from(action == SettingsAction::Get && self.cached.is_none()),
        };
        seq
    }

    pub(super) fn cancel(&mut self) {
        let _ = self.next_seq();
        self.flight = Flight::Idle;
    }

    #[expect(
        clippy::expect_used,
        reason = "the fixed output array is larger than REQUEST_FRAME_LEN"
    )]
    pub(super) fn take_tx_into(&self, out: &mut [u8; MAX_TX_CHUNK]) -> Option<u8> {
        if self.phase() != SettingsPhase::Queued {
            return None;
        }
        let Flight::Queued { action, .. } = self.flight else {
            return None;
        };
        let frame = &mut out[..settings::REQUEST_FRAME_LEN];
        let _ = settings::encode_request_into(
            SettingsRequest {
                seq: self.last_seq,
                action,
            },
            frame.try_into().expect("fixed request frame slice"),
        );
        Some(self.last_seq)
    }

    pub(super) fn record_tx_sent(&mut self, seq: u8, written: u16) {
        if self.phase() == SettingsPhase::Queued
            && self.last_seq == seq
            && usize::from(written) == settings::REQUEST_FRAME_LEN
        {
            let (action, retries_left) = match self.flight {
                Flight::Queued {
                    action,
                    retries_left,
                    ..
                } => (action, retries_left),
                _ => (SettingsAction::Get, 0),
            };
            self.flight = Flight::WaitingReply {
                action,
                polls_after_tx: 0,
                ticks_waited: 0,
                retries_left,
            };
        }
    }

    pub(super) fn note_app_poll(&mut self) {
        let Flight::WaitingReply {
            action,
            polls_after_tx,
            retries_left,
            ..
        } = self.flight
        else {
            return;
        };
        let polls = polls_after_tx.saturating_add(1);
        if self.cached.is_none() && polls >= UNSUPPORTED_POLL_THRESHOLD {
            if retries_left > 0 {
                self.flight = Flight::Queued {
                    action,
                    ticks_waited: 0,
                    retries_left: retries_left.saturating_sub(1),
                };
            } else {
                self.flight = Flight::Unsupported;
            }
        } else if self.cached.is_some() && polls >= TIMEOUT_POLL_THRESHOLD {
            self.flight = Flight::Timeout;
        } else {
            self.flight = Flight::WaitingReply {
                action,
                polls_after_tx: polls,
                ticks_waited: match self.flight {
                    Flight::WaitingReply { ticks_waited, .. } => ticks_waited,
                    _ => 0,
                },
                retries_left,
            };
        }
    }

    pub(super) fn tick(&mut self) {
        match self.flight {
            Flight::Queued {
                action,
                ticks_waited,
                retries_left,
            } => {
                let ticks = ticks_waited.saturating_add(1);
                self.flight = if ticks >= TIMEOUT_STEP_TICKS {
                    Flight::Timeout
                } else {
                    Flight::Queued {
                        action,
                        ticks_waited: ticks,
                        retries_left,
                    }
                };
            }
            Flight::WaitingReply {
                action,
                polls_after_tx,
                ticks_waited,
                retries_left,
            } => {
                let ticks = ticks_waited.saturating_add(1);
                self.flight = if ticks >= TIMEOUT_STEP_TICKS {
                    Flight::Timeout
                } else {
                    Flight::WaitingReply {
                        action,
                        polls_after_tx,
                        ticks_waited: ticks,
                        retries_left,
                    }
                };
            }
            Flight::Idle | Flight::Done | Flight::Timeout | Flight::Unsupported => {}
        }
    }

    pub(super) fn handle_response(&mut self, response: SettingsResponse) -> bool {
        if self.phase() != SettingsPhase::WaitingReply || response.seq != self.last_seq {
            return false;
        }
        self.cached = Some(CachedSnapshot {
            status: response.status,
            snapshot: response.snapshot,
        });
        self.flight = Flight::Done;
        true
    }

    pub(super) const fn poll_snapshot(&self) -> SettingsPollSnapshot<'_> {
        let (status, snapshot) = match &self.cached {
            Some(cached) => (cached.status, &cached.snapshot),
            None => (SettingsStatus::Ok, &EMPTY_SNAPSHOT),
        };
        SettingsPollSnapshot {
            phase: self.phase(),
            seq: self.last_seq,
            op: self.last_op,
            has_snapshot: self.cached.is_some(),
            status,
            snapshot,
        }
    }
}

const EMPTY_SNAPSHOT: SettingsSnapshot = SettingsSnapshot::empty();
