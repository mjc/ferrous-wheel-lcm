//! Bridge state machine for loader-backed one-boot A/B slot selection.

use lcm_protocol::recovery::{BOOT_SLOT_SET_LEN, BootSlotAck, BootSlotSet, BootSlotStatus, SlotId};
use vesc_protocol::wire_enum;
use vescpkg_rs::SystemInstant;

const UNSET_SLOT: u8 = 0xff;
const UNSET_STATUS: u8 = 0xff;
/// Maximum `BOOT_SLOT_SET` transmissions on consecutive fresh loader polls
/// before concluding the loader does not support boot-slot selection.
const MAX_BOOT_SLOT_ATTEMPTS: u8 = 3;
/// Maximum lifetime of an armed or in-flight boot-slot request on the bridge (seconds).
pub(crate) const BOOT_SLOT_TTL_SECS: f32 = 15.0;

wire_enum! {
    /// State of the bridge's one-boot slot selection request.
    pub enum BootSlotState {
        /// No boot-slot request active.
        Idle = 0,
        /// Armed; waiting for a fresh `lcm-loader` `REQUEST` poll.
        Armed = 1,
        /// Sent `BOOT_SLOT_SET` on UART; waiting for matching `BOOT_SLOT_ACK`.
        Sent = 2,
        /// Loader confirmed EEPROM write and readback (`BootSlotStatus::Ok`).
        Confirmed = 3,
        /// Loader rejected the request (`InvalidSlot`, `WriteProtected`, or `WriteFailed`).
        Rejected = 4,
        /// Loader sent multiple `REQUEST` polls after `BOOT_SLOT_SET` with no ack.
        Unsupported = 5,
    }
}

impl BootSlotState {
    /// Return the wire state byte for `CMD_BOOT_SLOT_STATUS`.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.id()
    }

    /// Return `true` while waiting for a loader poll or acknowledgement.
    #[must_use]
    pub const fn is_active(self) -> bool {
        match self {
            Self::Armed | Self::Sent => true,
            Self::Idle | Self::Confirmed | Self::Rejected | Self::Unsupported => false,
        }
    }
}

/// Compact mutable phase for one-boot slot selection.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum BootSlotPhase {
    Idle,
    Armed {
        slot: SlotId,
        seq: u8,
        armed_at: SystemInstant,
    },
    Sent {
        slot: SlotId,
        seq: u8,
        attempts: u8,
        armed_at: SystemInstant,
    },
    Confirmed {
        slot: SlotId,
        seq: u8,
        valid_mask: u8,
    },
    Rejected {
        slot: SlotId,
        seq: u8,
        status: BootSlotStatus,
        valid_mask: u8,
    },
    Unsupported {
        slot: SlotId,
        seq: u8,
    },
}

/// Read-only snapshot serialized by `CMD_BOOT_SLOT_STATUS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BootSlotSnapshot {
    pub(crate) state: BootSlotState,
    pub(crate) slot: u8,
    pub(crate) seq: u8,
    pub(crate) ack_status: u8,
    pub(crate) valid_mask: u8,
}

/// Loader-backed one-boot slot request controller.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) struct BootSlotRequest {
    phase: BootSlotPhase,
    next_seq: u8,
}

impl BootSlotRequest {
    /// Create an idle controller.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            phase: BootSlotPhase::Idle,
            next_seq: 0,
        }
    }

    /// Initialize directly in place (zero-cost).
    pub(crate) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            phase: BootSlotPhase::Idle,
            next_seq: 0,
        })
    }

    /// Return `true` while actively waiting for a loader poll or ack.
    #[must_use]
    pub(crate) const fn is_active(&self) -> bool {
        match self.phase {
            BootSlotPhase::Armed { .. } | BootSlotPhase::Sent { .. } => true,
            BootSlotPhase::Idle
            | BootSlotPhase::Confirmed { .. }
            | BootSlotPhase::Rejected { .. }
            | BootSlotPhase::Unsupported { .. } => false,
        }
    }

    /// Return the arming timestamp when a request is actively waiting or in flight.
    #[must_use]
    pub(crate) const fn armed_at(&self) -> Option<SystemInstant> {
        match self.phase {
            BootSlotPhase::Armed { armed_at, .. } | BootSlotPhase::Sent { armed_at, .. } => {
                Some(armed_at)
            }
            BootSlotPhase::Idle
            | BootSlotPhase::Confirmed { .. }
            | BootSlotPhase::Rejected { .. }
            | BootSlotPhase::Unsupported { .. } => None,
        }
    }

    /// Clear an active request if its age has reached [`BOOT_SLOT_TTL_SECS`].
    pub(crate) fn expire_if_stale(&mut self, age_secs: f32) {
        if self.is_active() && age_secs >= BOOT_SLOT_TTL_SECS {
            self.phase = BootSlotPhase::Idle;
        }
    }

    /// Clear any active request while preserving monotonic sequence progression.
    pub(crate) fn clear(&mut self) {
        self.phase = BootSlotPhase::Idle;
    }

    /// Arm a new one-boot slot selection request, returning its nonzero sequence byte.
    pub(crate) fn arm(&mut self, slot: SlotId, armed_at: SystemInstant) -> u8 {
        let mut seq = self.next_seq.wrapping_add(1);
        if seq == 0 {
            seq = 1;
        }
        self.next_seq = seq;
        self.phase = BootSlotPhase::Armed {
            slot,
            seq,
            armed_at,
        };
        seq
    }

    /// Return a wire snapshot for `CMD_BOOT_SLOT_STATUS`.
    #[must_use]
    pub(crate) const fn snapshot(&self) -> BootSlotSnapshot {
        match self.phase {
            BootSlotPhase::Idle => BootSlotSnapshot {
                state: BootSlotState::Idle,
                slot: UNSET_SLOT,
                seq: 0,
                ack_status: UNSET_STATUS,
                valid_mask: 0,
            },
            BootSlotPhase::Armed { slot, seq, .. } => BootSlotSnapshot {
                state: BootSlotState::Armed,
                slot: slot.as_u8(),
                seq,
                ack_status: UNSET_STATUS,
                valid_mask: 0,
            },
            BootSlotPhase::Sent { slot, seq, .. } => BootSlotSnapshot {
                state: BootSlotState::Sent,
                slot: slot.as_u8(),
                seq,
                ack_status: UNSET_STATUS,
                valid_mask: 0,
            },
            BootSlotPhase::Confirmed {
                slot,
                seq,
                valid_mask,
            } => BootSlotSnapshot {
                state: BootSlotState::Confirmed,
                slot: slot.as_u8(),
                seq,
                ack_status: BootSlotStatus::Ok.as_u8(),
                valid_mask,
            },
            BootSlotPhase::Rejected {
                slot,
                seq,
                status,
                valid_mask,
            } => BootSlotSnapshot {
                state: BootSlotState::Rejected,
                slot: slot.as_u8(),
                seq,
                ack_status: status.as_u8(),
                valid_mask,
            },
            BootSlotPhase::Unsupported { slot, seq } => BootSlotSnapshot {
                state: BootSlotState::Unsupported,
                slot: slot.as_u8(),
                seq,
                ack_status: UNSET_STATUS,
                valid_mask: 0,
            },
        }
    }

    /// Called on a freshly decoded `lcm-loader` `REQUEST` poll when no OTA is active.
    ///
    /// Encodes a 12-byte `BOOT_SLOT_SET` frame into `tx_buf` and returns its `seq`
    /// for deferred transmission accounting, or marks the loader `Unsupported` after
    /// [`MAX_BOOT_SLOT_ATTEMPTS`] unanswered polls.
    pub(crate) fn on_loader_request(&mut self, tx_buf: &mut [u8]) -> Option<u8> {
        let (slot, seq) = match self.phase {
            BootSlotPhase::Armed { slot, seq, .. } => (slot, seq),
            BootSlotPhase::Sent {
                slot,
                seq,
                attempts,
                ..
            } => {
                if attempts >= MAX_BOOT_SLOT_ATTEMPTS {
                    self.phase = BootSlotPhase::Unsupported { slot, seq };
                    return None;
                }
                (slot, seq)
            }
            BootSlotPhase::Idle
            | BootSlotPhase::Confirmed { .. }
            | BootSlotPhase::Rejected { .. }
            | BootSlotPhase::Unsupported { .. } => return None,
        };
        let (frame, _) = tx_buf.split_first_chunk_mut::<BOOT_SLOT_SET_LEN>()?;
        BootSlotSet {
            slot: slot.as_u8(),
            seq,
        }
        .encode_into(frame);
        Some(seq)
    }

    /// Record a completed UART write of `BOOT_SLOT_SET` for `seq`.
    /// Stale completions are ignored.
    pub(crate) fn record_sent(&mut self, seq: u8, written: usize) {
        if written != BOOT_SLOT_SET_LEN {
            return;
        }
        self.phase = match self.phase {
            BootSlotPhase::Armed {
                slot,
                seq: cur,
                armed_at,
            } if cur == seq => BootSlotPhase::Sent {
                slot,
                seq: cur,
                attempts: 1,
                armed_at,
            },
            BootSlotPhase::Sent {
                slot,
                seq: cur,
                attempts,
                armed_at,
            } if cur == seq => BootSlotPhase::Sent {
                slot,
                seq: cur,
                attempts: attempts.saturating_add(1),
                armed_at,
            },
            other => other,
        };
    }

    /// Process a freshly decoded `BOOT_SLOT_ACK` frame from `lcm-loader`.
    pub(crate) fn on_ack(&mut self, ack: BootSlotAck) {
        let (slot, seq) = match self.phase {
            BootSlotPhase::Sent { slot, seq, .. } => (slot, seq),
            BootSlotPhase::Idle
            | BootSlotPhase::Armed { .. }
            | BootSlotPhase::Confirmed { .. }
            | BootSlotPhase::Rejected { .. }
            | BootSlotPhase::Unsupported { .. } => return,
        };
        if ack.seq != seq || ack.slot != slot.as_u8() {
            return;
        }
        self.phase = match ack.status {
            BootSlotStatus::Ok => BootSlotPhase::Confirmed {
                slot,
                seq,
                valid_mask: ack.valid_mask,
            },
            status => BootSlotPhase::Rejected {
                slot,
                seq,
                status,
                valid_mask: ack.valid_mask,
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcm_protocol::recovery::{RESPONSE_LEN, decode_boot_slot_set};

    #[test]
    fn arms_retries_and_marks_unresponsive_loader_unsupported() {
        let now = SystemInstant::from_ticks(10);
        let mut req = BootSlotRequest::new();
        let seq = req.arm(SlotId::B, now);
        assert_eq!(seq, 1);
        assert_eq!(req.armed_at(), Some(now));
        assert_eq!(req.snapshot().state, BootSlotState::Armed);

        let mut tx = [0_u8; RESPONSE_LEN];
        for expected_attempt in 1..=MAX_BOOT_SLOT_ATTEMPTS {
            let out_seq = req.on_loader_request(&mut tx).expect("should transmit");
            assert_eq!(out_seq, seq);
            let frame: &[u8; BOOT_SLOT_SET_LEN] = tx[..BOOT_SLOT_SET_LEN].try_into().unwrap();
            let decoded = decode_boot_slot_set(frame).expect("valid BOOT_SLOT_SET");
            assert_eq!(decoded.slot, 1);
            assert_eq!(decoded.seq, seq);
            req.record_sent(out_seq, BOOT_SLOT_SET_LEN);
            assert_eq!(req.snapshot().state, BootSlotState::Sent);
            assert!(matches!(
                req.phase,
                BootSlotPhase::Sent { attempts, .. } if attempts == expected_attempt
            ));
        }

        // Next fresh loader poll with no ack concludes loader is unsupported.
        assert_eq!(req.on_loader_request(&mut tx), None);
        assert_eq!(req.snapshot().state, BootSlotState::Unsupported);
    }

    #[test]
    fn expires_stale_armed_and_sent_requests_without_sending() {
        let now = SystemInstant::from_ticks(100);
        let mut req = BootSlotRequest::new();
        let seq = req.arm(SlotId::B, now);
        req.expire_if_stale(BOOT_SLOT_TTL_SECS - 0.1);
        assert_eq!(req.snapshot().state, BootSlotState::Armed);
        req.expire_if_stale(BOOT_SLOT_TTL_SECS);
        assert_eq!(req.snapshot().state, BootSlotState::Idle);
        let mut tx = [0_u8; RESPONSE_LEN];
        assert_eq!(req.on_loader_request(&mut tx), None);

        // Next request after expiry uses a fresh sequence number.
        let seq2 = req.arm(SlotId::A, now);
        assert_eq!(seq2, seq + 1);
        assert_eq!(req.on_loader_request(&mut tx), Some(seq2));
        req.record_sent(seq2, BOOT_SLOT_SET_LEN);
        req.expire_if_stale(BOOT_SLOT_TTL_SECS + 1.0);
        assert_eq!(req.snapshot().state, BootSlotState::Idle);
    }

    #[test]
    fn ignores_stale_seq_and_records_confirmed_and_rejected_acks() {
        let mut req = BootSlotRequest::new();
        let seq1 = req.arm(SlotId::A, SystemInstant::from_ticks(0));
        let mut tx = [0_u8; RESPONSE_LEN];
        req.on_ack(BootSlotAck {
            slot: 0,
            seq: seq1,
            status: BootSlotStatus::Ok,
            valid_mask: 0b11,
        });
        assert_eq!(req.snapshot().state, BootSlotState::Armed);
        assert_eq!(req.on_loader_request(&mut tx), Some(seq1));
        req.record_sent(seq1, BOOT_SLOT_SET_LEN);

        // Wrong seq or wrong slot is ignored.
        req.on_ack(BootSlotAck {
            slot: 0,
            seq: seq1.wrapping_add(1),
            status: BootSlotStatus::Ok,
            valid_mask: 0b11,
        });
        req.on_ack(BootSlotAck {
            slot: 1,
            seq: seq1,
            status: BootSlotStatus::Ok,
            valid_mask: 0b11,
        });
        assert_eq!(req.snapshot().state, BootSlotState::Sent);

        // Matching Ok confirms with valid_mask.
        req.on_ack(BootSlotAck {
            slot: 0,
            seq: seq1,
            status: BootSlotStatus::Ok,
            valid_mask: 0b11,
        });
        let snap = req.snapshot();
        assert_eq!(snap.state, BootSlotState::Confirmed);
        assert_eq!(snap.slot, 0);
        assert_eq!(snap.seq, seq1);
        assert_eq!(snap.ack_status, BootSlotStatus::Ok.as_u8());
        assert_eq!(snap.valid_mask, 0b11);

        // Next request increments seq and records rejection cleanly.
        let seq2 = req.arm(SlotId::B, SystemInstant::from_ticks(1));
        assert_ne!(seq2, seq1);
        assert_eq!(req.on_loader_request(&mut tx), Some(seq2));
        req.record_sent(seq2, BOOT_SLOT_SET_LEN);
        req.on_ack(BootSlotAck {
            slot: 1,
            seq: seq2,
            status: BootSlotStatus::InvalidSlot,
            valid_mask: 0b01,
        });
        let snap2 = req.snapshot();
        assert_eq!(snap2.state, BootSlotState::Rejected);
        assert_eq!(snap2.ack_status, BootSlotStatus::InvalidSlot.as_u8());
        assert_eq!(snap2.valid_mask, 0b01);
    }

    #[test]
    fn clear_preserves_monotonic_seq_and_failed_write_does_not_advance() {
        let mut req = BootSlotRequest::new();
        let seq1 = req.arm(SlotId::A, SystemInstant::from_ticks(0));
        let mut tx = [0_u8; RESPONSE_LEN];
        assert_eq!(req.on_loader_request(&mut tx), Some(seq1));
        req.record_sent(seq1, 0);
        assert_eq!(req.snapshot().state, BootSlotState::Armed);

        req.clear();
        assert_eq!(req.snapshot().state, BootSlotState::Idle);
        let seq2 = req.arm(SlotId::B, SystemInstant::from_ticks(1));
        assert_eq!(seq2, seq1 + 1);
    }
}
