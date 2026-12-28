//! Single-owner UART and lighting state for community LCM boards.
#![no_std]
#![forbid(unsafe_code)]

use lcm_core::{Board, Display, Error, Lights, Link, MAX_FRAME};

/// Persistent state for one board. Call from a single foreground driver.
pub struct Module {
    link: Link,
    display: Display,
    rx: [u8; MAX_FRAME],
    used: usize,
    lights: Lights,
}

impl Default for Module {
    fn default() -> Self {
        Self {
            link: Link::default(),
            display: Display::default(),
            rx: [0; MAX_FRAME],
            used: 0,
            lights: Lights::default(),
        }
    }
}

impl Module {
    /// Begin a new poll after completion or timeout, discarding partial data.
    pub fn request(&mut self, board: Board) -> &[u8] {
        self.used = 0;
        self.link.request(board)
    }

    /// Feed one byte. Complete, validated telemetry produces a new target.
    pub fn push(&mut self, board: Board, byte: u8) -> Result<Option<&Lights>, Error> {
        if self.used == 0 && byte != 2 {
            return Ok(None);
        }
        if self.used == 1 && (byte == 0 || usize::from(byte) > MAX_FRAME - 5) {
            self.used = 0;
            return Err(Error::Frame);
        }
        self.rx[self.used] = byte;
        self.used += 1;
        if self.used < 2 || self.used < usize::from(self.rx[1]) + 5 {
            return Ok(None);
        }
        let len = core::mem::take(&mut self.used);
        let Some(sample) = self.link.receive(&self.rx[..len])? else {
            return Ok(None);
        };
        self.lights = self.display.render(board, &sample);
        Ok(Some(&self.lights))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RUN: [u8; 20] = [
        2, 15, 36, 101, 24, 177, 0, 91, 251, 46, 255, 249, 2, 88, 90, 15, 50, 100, 15, 3,
    ];
    const BOARD: Board = Board::PintV;

    #[test]
    fn final_hold_sample_agrees_with_full_telemetry() {
        // A single unsafe reply on the last poll must still cancel shutdown.
        for flags in 0..=u8::MAX {
            for rpm in [i16::MIN, -11, -10, 0, 10, 11, i16::MAX] {
                for amps in [i16::MIN, -2, -1, 0, 1, 2, i16::MAX] {
                    let mut frame = RUN;
                    frame[5] = flags;
                    frame[8..10].copy_from_slice(&rpm.to_be_bytes());
                    frame[10..12].copy_from_slice(&amps.to_be_bytes());
                    let crc = lcm_core::crc(&frame[2..17]);
                    frame[17..19].copy_from_slice(&crc.to_be_bytes());

                    let mut full = Link::default();
                    let mut compact = Link::default();
                    full.request(BOARD);
                    compact.request(BOARD);
                    let mut guard = power::Shutdown::default();
                    guard.sample(false, None);
                    for _ in 0..30 {
                        assert!(!guard.sample_parked(true, true));
                    }
                    let expected = full
                        .receive(&frame)
                        .map(|reply| guard.sample(true, reply.as_ref()));
                    assert_eq!(
                        compact.receive_parked(&frame),
                        expected,
                        "flags={flags:#x} rpm={rpm} amps={amps}"
                    );
                }
            }
        }
    }

    #[test]
    fn timeout_discards_partial_packet() {
        let mut m = Module::default();
        m.request(BOARD);
        for &byte in &RUN[..12] {
            assert_eq!(m.push(BOARD, byte), Ok(None));
        }
        m.request(BOARD);
        for &byte in &RUN[..19] {
            assert_eq!(m.push(BOARD, byte), Ok(None));
        }
        assert_eq!(m.push(BOARD, 3).unwrap().unwrap().headlight, -90);
    }

    #[test]
    fn bad_lengths_and_crc_do_not_consume_the_slot() {
        let mut m = Module::default();
        m.request(BOARD);
        for len in [0, 80, 255] {
            assert_eq!(m.push(BOARD, 2), Ok(None));
            assert_eq!(m.push(BOARD, len), Err(Error::Frame));
        }
        let mut broken = RUN;
        broken[18] ^= 1;
        for frame in [broken, RUN] {
            for &byte in &frame[..19] {
                assert_eq!(m.push(BOARD, byte), Ok(None));
            }
            if frame == broken {
                assert_eq!(m.push(BOARD, 3), Err(Error::Frame));
            } else {
                assert!(m.push(BOARD, 3).unwrap().unwrap().alarm);
            }
        }
    }
}

/// LCM recovery protocol and boot selection.
pub mod recovery;

/// Conservative power-off policy for the minimal bench application.
pub mod power;
