//! Freshness-tracked running-app identity observed over the LCM UART.

use core::num::NonZeroU8;

use lcm_protocol::recovery::{APP_ID_QUERY_FRAME, APP_ID_QUERY_LEN, AppIdentity, RESPONSE_LEN};
use vescpkg_rs::SystemInstant;

const UNSET_SLOT: u8 = 0xff;
/// Maximum age (seconds) of an observed running-app identity before clearing it.
pub(crate) const APP_ID_FRESH_SECS: f32 = 10.0;

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct ObservedAppId {
    identity: AppIdentity,
    seq: u8,
    seen_at: SystemInstant,
}

/// Read-only snapshot serialized by `CMD_APP_ID_STATUS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AppIdSnapshot {
    pub(crate) valid: bool,
    pub(crate) slot: u8,
    pub(crate) seq: u8,
    pub(crate) version: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
enum Query {
    Idle,
    WaitingForPoll,
    WaitingForReply,
}

/// Tracks a read-only identity query and the most recently verified app reply.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) struct AppIdState {
    observed: Option<ObservedAppId>,
    next_seq: u8,
    query: Query,
}

impl AppIdState {
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            observed: None,
            next_seq: 0,
            query: Query::Idle,
        }
    }

    pub(crate) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            observed: None,
            next_seq: 0,
            query: Query::Idle,
        })
    }

    /// Return the timestamp of the currently cached identity, if any.
    #[must_use]
    pub(crate) const fn seen_at(&self) -> Option<SystemInstant> {
        match self.observed {
            Some(obs) => Some(obs.seen_at),
            None => None,
        }
    }

    /// Expire the cached identity once its age reaches [`APP_ID_FRESH_SECS`].
    pub(crate) fn expire_if_stale(&mut self, age_secs: f32) {
        if self.observed.is_some() && age_secs >= APP_ID_FRESH_SECS {
            self.observed = None;
        }
    }

    /// Clear any cached identity and pending query while keeping `next_seq` monotonic.
    pub(crate) fn clear(&mut self) {
        self.observed = None;
        self.query = Query::Idle;
    }

    /// Record a freshly decoded, validated running-app identity reply.
    pub(crate) fn record(&mut self, identity: AppIdentity, seen_at: SystemInstant) {
        if self.query != Query::WaitingForReply {
            return;
        }
        self.query = Query::Idle;
        let mut seq = self.next_seq.wrapping_add(1);
        if seq == 0 {
            seq = 1;
        }
        self.next_seq = seq;
        self.observed = Some(ObservedAppId {
            identity,
            seq,
            seen_at,
        });
    }

    /// Queue a single read-only `APP_ID_QUERY_FRAME`. Returns `false` if already pending.
    pub(crate) fn request_query(&mut self) -> bool {
        if self.query == Query::WaitingForPoll {
            return false;
        }
        self.observed = None;
        self.query = Query::WaitingForPoll;
        true
    }

    /// Take the queued query frame into `out`, returning its length.
    pub(crate) fn take_query_into(&mut self, out: &mut [u8; RESPONSE_LEN]) -> Option<NonZeroU8> {
        if self.query != Query::WaitingForPoll {
            return None;
        }
        self.query = Query::WaitingForReply;
        let (dst, _) = out.split_first_chunk_mut::<APP_ID_QUERY_LEN>()?;
        dst.copy_from_slice(&APP_ID_QUERY_FRAME);
        u8::try_from(APP_ID_QUERY_LEN).ok().and_then(NonZeroU8::new)
    }

    /// Build a wire snapshot for `CMD_APP_ID_STATUS`.
    #[must_use]
    pub(crate) const fn snapshot(&self) -> AppIdSnapshot {
        match self.observed {
            Some(obs) => AppIdSnapshot {
                valid: true,
                slot: obs.identity.slot.as_u8(),
                seq: obs.seq,
                version: obs.identity.version.get(),
            },
            None => AppIdSnapshot {
                valid: false,
                slot: UNSET_SLOT,
                seq: 0,
                version: 0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcm_protocol::recovery::{ImageVersion, SlotId};

    #[test]
    fn records_expires_clears_and_queues_one_shot_query() {
        let mut st = AppIdState::new();
        assert!(!st.snapshot().valid);
        assert!(st.request_query());
        assert!(!st.request_query());

        let mut tx = [0_u8; RESPONSE_LEN];
        assert_eq!(st.take_query_into(&mut tx).map(NonZeroU8::get), Some(10));
        assert_eq!(&tx[..APP_ID_QUERY_LEN], &APP_ID_QUERY_FRAME);
        assert_eq!(st.take_query_into(&mut tx), None);

        let now = SystemInstant::from_ticks(42);
        st.record(
            AppIdentity {
                slot: SlotId::B,
                version: ImageVersion::try_new(7).unwrap(),
            },
            now,
        );
        let snap = st.snapshot();
        assert!(snap.valid);
        assert_eq!(snap.slot, 1);
        assert_eq!(snap.version, 7);
        assert_eq!(snap.seq, 1);
        assert_eq!(st.seen_at(), Some(now));

        st.expire_if_stale(APP_ID_FRESH_SECS - 0.1);
        assert!(st.snapshot().valid);
        st.expire_if_stale(APP_ID_FRESH_SECS);
        assert!(!st.snapshot().valid);
        assert_eq!(st.snapshot().slot, UNSET_SLOT);
        assert_eq!(st.snapshot().version, 0);

        assert!(st.request_query());
        assert!(st.take_query_into(&mut tx).is_some());
        st.record(
            AppIdentity {
                slot: SlotId::A,
                version: ImageVersion::try_new(8).unwrap(),
            },
            now,
        );
        assert_eq!(st.snapshot().seq, 2);
        st.clear();
        assert!(!st.snapshot().valid);
    }
}
