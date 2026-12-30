//! Single-flight remote settings request/response session for [`super::BridgeState`].

use core::num::NonZeroU8;

use lcm_protocol::settings::{
    self, SettingsAction, SettingsRequest, SettingsResponse, SettingsSnapshot, SettingsStatus,
};
use vesc_protocol::wire_enum;

use crate::protocol::MAX_TX_CHUNK;

/// Active app polls observed after TX before concluding old/unsupported LCM firmware.
const UNSUPPORTED_POLL_THRESHOLD: u8 = 6;
/// Active app polls observed after TX before timing out a previously responsive LCM.
const TIMEOUT_POLL_THRESHOLD: u8 = 12;
/// Worker 5 ms steps (`600 * 5 ms = 3 s`) before timing out an unanswered request.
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
pub(crate) struct SettingsPollSnapshot {
    pub(crate) phase: SettingsPhase,
    pub(crate) seq: u8,
    pub(crate) op: u8,
    pub(crate) has_snapshot: bool,
    pub(crate) status: SettingsStatus,
    pub(crate) snapshot: SettingsSnapshot,
}

/// Single owner for remote settings state inside [`super::BridgeState`].
pub(super) struct SettingsSession {
    phase: SettingsPhase,
    seq: u8,
    op: u8,
    value: u8,
    has_snapshot: bool,
    last_status: SettingsStatus,
    snapshot: SettingsSnapshot,
    polls_after_tx: u8,
    ticks_waited: u16,
    get_retries_left: u8,
}

impl SettingsSession {
    pub(super) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            phase: SettingsPhase::Idle,
            seq: 0,
            op: 0,
            value: 0,
            has_snapshot: false,
            last_status: SettingsStatus::Ok,
            snapshot: SettingsSnapshot::default(),
            polls_after_tx: 0,
            ticks_waited: 0,
            get_retries_left: 0,
        })
    }

    #[cfg(test)]
    pub(super) const fn new() -> Self {
        Self {
            phase: SettingsPhase::Idle,
            seq: 0,
            op: 0,
            value: 0,
            has_snapshot: false,
            last_status: SettingsStatus::Ok,
            snapshot: SettingsSnapshot {
                guard_flags: 0,
                pref_flags: 0,
                headlight_preset: 0,
                headlight_brightness: 0,
                idle_effect: 0,
                ride_effect: 0,
                duty_alert_pct: settings::DUTY_ALARM_MIN,
                personal_color_hue: 0,
            },
            polls_after_tx: 0,
            ticks_waited: 0,
            get_retries_left: 0,
        }
    }

    pub(super) const fn is_in_flight(&self) -> bool {
        match self.phase {
            SettingsPhase::Queued | SettingsPhase::WaitingReply => true,
            SettingsPhase::Idle
            | SettingsPhase::Done
            | SettingsPhase::Timeout
            | SettingsPhase::Unsupported => false,
        }
    }

    pub(super) const fn has_snapshot(&self) -> bool {
        self.has_snapshot
    }

    fn next_seq(&mut self) -> u8 {
        let next = self.seq.wrapping_add(1);
        self.seq = if next == 0 { 1 } else { next };
        self.seq
    }

    pub(super) fn queue(&mut self, action: SettingsAction) -> u8 {
        let seq = self.next_seq();
        let (op, value) = action.to_raw();
        self.op = op.id();
        self.value = value;
        self.phase = SettingsPhase::Queued;
        self.polls_after_tx = 0;
        self.ticks_waited = 0;
        self.get_retries_left = u8::from(action == SettingsAction::Get && !self.has_snapshot);
        seq
    }

    pub(super) fn cancel(&mut self) {
        let _ = self.next_seq();
        self.phase = SettingsPhase::Idle;
        self.polls_after_tx = 0;
        self.ticks_waited = 0;
        self.get_retries_left = 0;
    }

    pub(super) fn take_tx_into(&self, out: &mut [u8; MAX_TX_CHUNK]) -> Option<(u8, NonZeroU8)> {
        if self.phase != SettingsPhase::Queued {
            return None;
        }
        let action = SettingsAction::from_raw(self.op, self.value)?;
        let (frame, _) = out.split_first_chunk_mut::<{ settings::REQUEST_FRAME_LEN }>()?;
        if !settings::encode_request_into(
            SettingsRequest {
                seq: self.seq,
                action,
            },
            frame,
        ) {
            return None;
        }
        let len = u8::try_from(settings::REQUEST_FRAME_LEN)
            .ok()
            .and_then(NonZeroU8::new)?;
        Some((self.seq, len))
    }

    pub(super) fn record_tx_sent(&mut self, seq: u8, written: usize) {
        if self.phase == SettingsPhase::Queued
            && self.seq == seq
            && written == settings::REQUEST_FRAME_LEN
        {
            self.phase = SettingsPhase::WaitingReply;
            self.polls_after_tx = 0;
            self.ticks_waited = 0;
        }
    }

    pub(super) fn note_app_poll(&mut self) {
        if self.phase != SettingsPhase::WaitingReply {
            return;
        }
        self.polls_after_tx = self.polls_after_tx.saturating_add(1);
        if !self.has_snapshot && self.polls_after_tx >= UNSUPPORTED_POLL_THRESHOLD {
            if self.get_retries_left > 0 {
                self.get_retries_left = self.get_retries_left.saturating_sub(1);
                self.polls_after_tx = 0;
                self.ticks_waited = 0;
                self.phase = SettingsPhase::Queued;
            } else {
                self.phase = SettingsPhase::Unsupported;
            }
        } else if self.has_snapshot && self.polls_after_tx >= TIMEOUT_POLL_THRESHOLD {
            self.phase = SettingsPhase::Timeout;
        }
    }

    pub(super) fn tick(&mut self) {
        if !self.is_in_flight() {
            return;
        }
        self.ticks_waited = self.ticks_waited.saturating_add(1);
        if self.ticks_waited >= TIMEOUT_STEP_TICKS {
            self.phase = SettingsPhase::Timeout;
        }
    }

    pub(super) fn handle_response(&mut self, response: SettingsResponse) -> bool {
        if self.phase != SettingsPhase::WaitingReply || response.seq != self.seq {
            return false;
        }
        self.snapshot = response.snapshot;
        self.has_snapshot = true;
        self.last_status = response.status;
        self.phase = SettingsPhase::Done;
        self.polls_after_tx = 0;
        self.ticks_waited = 0;
        self.get_retries_left = 0;
        true
    }

    pub(super) const fn poll_snapshot(&self) -> SettingsPollSnapshot {
        SettingsPollSnapshot {
            phase: self.phase,
            seq: self.seq,
            op: self.op,
            has_snapshot: self.has_snapshot,
            status: self.last_status,
            snapshot: self.snapshot,
        }
    }
}
