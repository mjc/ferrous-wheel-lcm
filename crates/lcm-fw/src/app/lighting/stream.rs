//! Latest complete Refloat frame. A stalled producer cannot hold the bar
//! indefinitely by repeating the same sequence number.

use core::num::NonZeroU8;

use lcm_core::anim::{BAR_PIXELS, scale_u8};

/// Remaining hold time for an observed sequence number.
///
/// `EXPIRED` (`1`) keeps the last sequence suppressed after timeout, while
/// `2..=HOLD_MS + 1` represents `1..=HOLD_MS` remaining milliseconds. Because
/// the inner value is [`NonZeroU8`], `Option<Seen>` encodes the unseen state as
/// `0` with no extra discriminant byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hold(NonZeroU8);

impl Hold {
    const EXPIRED: Self = Self(NonZeroU8::MIN);

    #[inline(always)]
    const fn fresh(hold_ms: u8) -> Self {
        Self(NonZeroU8::MIN.saturating_add(hold_ms))
    }

    #[inline(always)]
    const fn is_active(self) -> bool {
        self.0.get() > Self::EXPIRED.0.get()
    }

    #[inline(always)]
    const fn elapse(self, ms: u8) -> Self {
        if self.is_active() {
            match NonZeroU8::new(self.0.get().saturating_sub(ms)) {
                Some(remaining) => Self(remaining),
                None => Self::EXPIRED,
            }
        } else {
            self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    hold: Hold,
    seq: u8,
}

impl Seen {
    #[inline(always)]
    const fn fresh(seq: u8, hold_ms: u8) -> Self {
        Self {
            hold: Hold::fresh(hold_ms),
            seq,
        }
    }

    #[inline(always)]
    const fn is_repeat(self, seq: u8) -> bool {
        self.seq == seq
    }
}

#[derive(Default)]
pub(in crate::app) struct PixelStream {
    seen: Option<Seen>,
    rgb: [u8; BAR_PIXELS * 3],
}

const _: () = assert!(core::mem::size_of::<PixelStream>() == 32);
const _: () = {
    assert!(core::mem::size_of::<Hold>() == 1);
    assert!(core::mem::size_of::<Option<Seen>>() == 2);
    assert!(PixelStream::HOLD_MS > 0 && PixelStream::HOLD_MS < u8::MAX);
};

impl PixelStream {
    const HOLD_MS: u8 = 120;

    pub(in crate::app) fn clear(&mut self) {
        self.seen = None;
    }

    pub(in crate::app) fn observe(&mut self, body: Option<&[u8]>) {
        self.observe_relay(body.and_then(lcm_core::RgbRelay::decode));
    }

    #[inline(never)]
    pub(in crate::app) fn observe_relay(&mut self, relay: Option<lcm_core::RgbRelay<'_>>) {
        let Some(relay) = relay else {
            self.clear();
            return;
        };
        let (seq, rgb) = relay.parts();
        if self.seen.is_none_or(|seen| !seen.is_repeat(seq)) {
            self.seen = Some(Seen::fresh(seq, Self::HOLD_MS));
            self.rgb = *rgb;
        }
    }

    pub(in crate::app) fn elapse(&mut self, ms: u8) {
        if let Some(seen) = &mut self.seen {
            seen.hold = seen.hold.elapse(ms);
        }
    }

    pub(in crate::app) const fn active(&self) -> bool {
        match self.seen {
            Some(seen) => seen.hold.is_active(),
            None => false,
        }
    }

    pub(super) fn paint(&self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        for (dst, &src) in pixels.as_flattened_mut().iter_mut().zip(&self.rgb) {
            *dst = scale_u8(src, intensity);
        }
    }
}

#[cfg(test)]
mod tests {
    use lcm_core::{Decivolts, FootpadState, LcmBrightness, Percent, RefloatFlags, RefloatState};
    use refloat_protocol::{LcmExtension, LcmPollReply, LcmSample, Relay, encode_lcm_poll_reply};

    use super::*;

    fn solid_rgb(color: [u8; 3]) -> [u8; BAR_PIXELS * 3] {
        let mut rgb = [0u8; BAR_PIXELS * 3];
        for chunk in rgb.as_chunks_mut::<3>().0 {
            chunk.copy_from_slice(&color);
        }
        rgb
    }

    fn relay_body(seq: u8, color: [u8; 3]) -> [u8; 50] {
        let mut relay = [0u8; 5 + BAR_PIXELS * 3];
        relay[..5].copy_from_slice(&[b'R', b'G', b'B', 1, seq]);
        relay[5..].copy_from_slice(&solid_rgb(color));
        let sample = LcmSample::try_new(
            RefloatFlags {
                state: RefloatState::FaultStartup,
                footpad: FootpadState::None,
                handtest: false,
            },
            0,
            0,
            0,
            0,
            Decivolts::try_new(600).unwrap(),
            LcmExtension::Lighting {
                brightness: LcmBrightness::new(Percent::MAX, Percent::MAX, Percent::MAX),
                relay: Relay::try_new(&relay).unwrap(),
            },
        )
        .unwrap();
        let mut body = [0u8; 50];
        let len = encode_lcm_poll_reply(&LcmPollReply::Active(sample), &mut body).unwrap();
        assert_eq!(len, body.len());
        body
    }

    fn painted(stream: &PixelStream) -> [[u8; 3]; BAR_PIXELS] {
        let mut pixels = [[0; 3]; BAR_PIXELS];
        stream.paint(u8::MAX, &mut pixels);
        pixels
    }

    #[test]
    fn unseen_accepts_seq_zero_and_distinguishes_from_expired() {
        let mut stream = PixelStream::default();
        assert!(!stream.active());

        let first = relay_body(0, [10, 20, 30]);
        stream.observe(Some(&first));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[10, 20, 30]; BAR_PIXELS]);

        stream.elapse(PixelStream::HOLD_MS - 1);
        assert!(stream.active());
        stream.elapse(1);
        assert!(!stream.active());

        // After expiry, the same sequence number must remain suppressed.
        let repeat = relay_body(0, [40, 50, 60]);
        stream.observe(Some(&repeat));
        assert!(!stream.active());

        // Large elapse from live must saturate to expired, never back to unseen.
        let next = relay_body(1, [70, 80, 90]);
        stream.observe(Some(&next));
        assert!(stream.active());
        stream.elapse(u8::MAX);
        assert!(!stream.active());
        stream.observe(Some(&next));
        assert!(!stream.active());
    }

    #[test]
    fn repeat_sequence_is_suppressed_while_live_and_after_expiry() {
        let mut stream = PixelStream::default();
        let frame_a = relay_body(7, [1, 2, 3]);
        let frame_b = relay_body(7, [4, 5, 6]);
        let frame_c = relay_body(8, [7, 8, 9]);

        stream.observe(Some(&frame_a));
        assert!(stream.active());

        stream.elapse(100);
        assert!(stream.active());

        // Repeating the same sequence while live must not refresh hold or pixels.
        stream.observe(Some(&frame_b));
        assert_eq!(painted(&stream), [[1, 2, 3]; BAR_PIXELS]);

        stream.elapse(19);
        assert!(stream.active());
        stream.elapse(1);
        assert!(!stream.active());

        // Repeating after expiry must remain suppressed.
        stream.observe(Some(&frame_b));
        assert!(!stream.active());

        // A new sequence resumes the stream with the new pixels.
        stream.observe(Some(&frame_c));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[7, 8, 9]; BAR_PIXELS]);
    }

    #[test]
    fn sequence_wraparound_255_to_0_accepts_and_refreshes() {
        let mut stream = PixelStream::default();
        let last = relay_body(u8::MAX, [100, 110, 120]);
        let wrapped = relay_body(0, [200, 210, 220]);

        stream.observe(Some(&last));
        stream.elapse(PixelStream::HOLD_MS - 1);
        assert!(stream.active());

        // Stalled producer repeating 255 does not refresh.
        stream.observe(Some(&last));

        // Wrapping 255 -> 0 is treated as a new sequence with a full hold window.
        stream.observe(Some(&wrapped));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[200, 210, 220]; BAR_PIXELS]);

        stream.elapse(PixelStream::HOLD_MS - 1);
        assert!(stream.active());
        stream.elapse(1);
        assert!(!stream.active());

        // Wrapped sequence 0 stays suppressed after expiry until sequence 1 arrives.
        stream.observe(Some(&wrapped));
        assert!(!stream.active());
        let after_wrap = relay_body(1, [11, 22, 33]);
        stream.observe(Some(&after_wrap));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[11, 22, 33]; BAR_PIXELS]);
    }

    #[test]
    fn invalidation_clears_sequence_so_same_seq_is_accepted_again() {
        let mut stream = PixelStream::default();
        let frame_a = relay_body(42, [10, 0, 0]);
        let frame_b = relay_body(42, [0, 20, 0]);
        let frame_c = relay_body(42, [0, 0, 30]);
        let frame_d = relay_body(42, [15, 25, 35]);

        stream.observe(Some(&frame_a));
        assert!(stream.active());

        // Missing payload deactivates and returns to unseen.
        stream.observe(None);
        assert!(!stream.active());
        stream.observe(Some(&frame_b));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[0, 20, 0]; BAR_PIXELS]);

        // Expire first, then invalidate with malformed and truncated frames.
        stream.elapse(PixelStream::HOLD_MS);
        assert!(!stream.active());
        stream.observe(Some(&frame_c));
        assert!(!stream.active());

        stream.observe(Some(&[0u8; 50]));
        assert!(!stream.active());
        stream.observe(Some(&frame_c));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[0, 0, 30]; BAR_PIXELS]);

        stream.observe(Some(&frame_c[..15]));
        assert!(!stream.active());
        stream.observe(Some(&frame_d));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[15, 25, 35]; BAR_PIXELS]);

        // Explicit clear also returns to unseen.
        stream.clear();
        assert!(!stream.active());
        stream.observe(Some(&frame_a));
        assert!(stream.active());
        assert_eq!(painted(&stream), [[10, 0, 0]; BAR_PIXELS]);
    }

    #[test]
    fn zero_elapse_does_not_expire_or_alter_state() {
        let mut stream = PixelStream::default();

        // Zero elapse while unseen leaves stream unseen.
        stream.elapse(0);
        assert!(!stream.active());

        let frame = relay_body(5, [55, 66, 77]);
        stream.observe(Some(&frame));
        assert!(stream.active());

        // Repeated zero-elapse ticks preserve the full hold budget.
        for _ in 0..5 {
            stream.elapse(0);
            assert!(stream.active());
        }

        // With 1 ms remaining, zero elapse must not prematurely expire.
        stream.elapse(PixelStream::HOLD_MS - 1);
        assert!(stream.active());
        for _ in 0..5 {
            stream.elapse(0);
            assert!(stream.active());
        }

        // Final 1 ms expires the stream; zero elapse while expired keeps it suppressed.
        stream.elapse(1);
        assert!(!stream.active());
        stream.elapse(0);
        assert!(!stream.active());
        stream.observe(Some(&frame));
        assert!(!stream.active());
    }
}
