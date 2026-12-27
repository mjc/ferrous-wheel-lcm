//! Only a new, deliberate hold while continuously parked can drop PA2.
use lcm_core::{Source, Telemetry};

/// Sample at intervals of at least 50 ms. Missing telemetry cancels the hold.
#[derive(Default)]
pub struct Shutdown {
    armed: bool,
    samples: u8,
}
impl Shutdown {
    /// Require a released button followed by 31 fresh parked samples.
    pub fn sample(&mut self, pressed: bool, t: Option<&Telemetry>) -> bool {
        if !pressed {
            self.armed = true;
            self.samples = 0;
            return false;
        }
        let parked = t.is_some_and(|s| {
            s.source == Source::Refloat
                && matches!(s.motion, lcm_core::Motion::Parked { .. })
                && matches!(s.state, Some(6..=13 | 15))
                && s.pads == 0
                && !s.handtest
                && s.erpm.unsigned_abs() <= 10
                && s.input_centiamps.unsigned_abs() <= 100
        });
        if !parked {
            self.armed = false;
            self.samples = 0;
        }
        if self.armed {
            self.samples = self.samples.saturating_add(1)
        }
        self.samples >= 31
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcm_core::Motion;
    const IDLE: Telemetry = Telemetry {
        source: Source::Refloat,
        motion: Motion::Parked { pitch: 0 },
        state: Some(11),
        pads: 0,
        handtest: false,
        fault: 0,
        erpm: 0,
        input_centiamps: 0,
        decivolts: 600,
        brightness: None,
    };

    #[test]
    fn requires_release_and_full_hold() {
        let mut guard = Shutdown::default();
        for _ in 0..40 {
            assert!(!guard.sample(true, Some(&IDLE)))
        }
        assert!(!guard.sample(false, Some(&IDLE)));
        for _ in 0..30 {
            assert!(!guard.sample(true, Some(&IDLE)))
        }
        assert!(guard.sample(true, Some(&IDLE)));
    }

    #[test]
    fn unsafe_or_missing_sample_cancels_until_released() {
        for bad in [
            None,
            Some(Telemetry {
                state: Some(1),
                ..IDLE
            }),
            Some(Telemetry {
                state: Some(14),
                ..IDLE
            }),
            Some(Telemetry {
                source: Source::Vesc,
                ..IDLE
            }),
            Some(Telemetry { erpm: -11, ..IDLE }),
            Some(Telemetry { pads: 1, ..IDLE }),
            Some(Telemetry {
                input_centiamps: -101,
                ..IDLE
            }),
            Some(Telemetry {
                handtest: true,
                ..IDLE
            }),
            Some(Telemetry {
                motion: Motion::Riding {
                    duty: 1,
                    inverted: false,
                },
                ..IDLE
            }),
        ] {
            let mut guard = Shutdown::default();
            guard.sample(false, None);
            for _ in 0..30 {
                assert!(!guard.sample(true, Some(&IDLE)))
            }
            assert!(!guard.sample(true, bad.as_ref()), "{bad:?}");
            for _ in 0..40 {
                assert!(!guard.sample(true, Some(&IDLE)))
            }
        }
    }
}
