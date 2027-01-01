//! Latest complete Refloat frame. A stalled producer cannot hold the bar
//! indefinitely by repeating the same sequence number.

use lcm_core::anim::{BAR_PIXELS, scale_u8};

/// `state` encodes sequence validity and remaining hold time in one byte:
/// - `0`: no sequence seen (cleared by invalid/non-RGB frames or boot)
/// - `1`: prior sequence held in `seq`, hold timer expired
/// - `2..=121`: prior sequence held in `seq`, `remaining_ms = state - 1`
#[derive(Default)]
pub(in crate::app) struct PixelStream {
    state: u8,
    seq: u8,
    rgb: [u8; BAR_PIXELS * 3],
}

impl PixelStream {
    const HOLD_MS: u8 = 120;

    pub(in crate::app) fn clear(&mut self) {
        self.state = 0;
    }

    pub(in crate::app) fn observe(&mut self, body: Option<&[u8]>) {
        let Some((seq, rgb)) = body.and_then(lcm_core::decode_rgb_relay) else {
            self.clear();
            return;
        };
        if self.state == 0 || self.seq != seq {
            self.seq = seq;
            self.state = Self::HOLD_MS + 1;
            self.rgb = *rgb;
        }
    }

    pub(in crate::app) fn elapse(&mut self, ms: u8) {
        if self.state > 1 {
            self.state = self.state.saturating_sub(ms).max(1);
        }
    }

    pub(in crate::app) const fn active(&self) -> bool {
        self.state > 1
    }

    pub(super) fn paint(&self, intensity: u8, pixels: &mut [[u8; 3]; BAR_PIXELS]) {
        for (dst, &src) in pixels.as_flattened_mut().iter_mut().zip(&self.rgb) {
            *dst = scale_u8(src, intensity);
        }
    }
}
