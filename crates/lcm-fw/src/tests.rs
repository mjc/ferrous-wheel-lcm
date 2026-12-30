pub(crate) mod strategies;

extern crate std;

use super::*;
use lcm_core::{Board, Link};
use proptest::prelude::*;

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
                guard.update(false, power::ShutdownEvidence::Missing);
                for _ in 0..30 {
                    assert!(!guard.update(true, power::ShutdownEvidence::Parked));
                }
                let expected = full.receive(&frame).map(|reply| {
                    let ev = if reply
                        .as_ref()
                        .is_some_and(lcm_core::Telemetry::is_safe_parked_for_shutdown)
                    {
                        power::ShutdownEvidence::Parked
                    } else {
                        power::ShutdownEvidence::Unsafe
                    };
                    guard.update(true, ev)
                });
                assert_eq!(
                    compact.receive_parked(&frame),
                    expected,
                    "flags={flags:#x} rpm={rpm} amps={amps}"
                );
            }
        }
    }
}

proptest! {
    #[test]
    fn receive_parked_agrees_with_full_telemetry_on_arbitrary_fields(
        flags in any::<u8>(),
        pitch in any::<i8>(),
        duty in any::<u8>(),
        rpm in any::<i16>(),
        amps in any::<i16>(),
        voltage in any::<u16>(),
        b14 in any::<u8>(),
        b15 in any::<u8>(),
        b16 in any::<u8>(),
        crc_mask in any::<u16>(),
    ) {
        let mut frame = RUN;
        frame[5] = flags;
        frame[6] = pitch.to_be_bytes()[0];
        frame[7] = duty;
        frame[8..10].copy_from_slice(&rpm.to_be_bytes());
        frame[10..12].copy_from_slice(&amps.to_be_bytes());
        frame[12..14].copy_from_slice(&voltage.to_be_bytes());
        frame[14] = b14;
        frame[15] = b15;
        frame[16] = b16;
        let crc = lcm_core::crc(&frame[2..17]) ^ crc_mask;
        frame[17..19].copy_from_slice(&crc.to_be_bytes());

        let mut full = Link::default();
        let mut compact = Link::default();
        full.request(BOARD);
        compact.request(BOARD);
        let mut guard = power::Shutdown::default();
        guard.update(false, power::ShutdownEvidence::Missing);
        for _ in 0..30 {
            prop_assert!(!guard.update(true, power::ShutdownEvidence::Parked));
        }
        let expected = full.receive(&frame).map(|reply| {
            let ev = if reply
                .as_ref()
                .is_some_and(lcm_core::Telemetry::is_safe_parked_for_shutdown)
            {
                power::ShutdownEvidence::Parked
            } else {
                power::ShutdownEvidence::Unsafe
            };
            guard.update(true, ev)
        });
        prop_assert_eq!(compact.receive_parked(&frame), expected);
    }
}
