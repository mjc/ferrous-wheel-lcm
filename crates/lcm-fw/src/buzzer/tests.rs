use super::*;
#[test]
fn patterns_play_msb_first_and_finish() {
    let mut b = BuzzerEngine::new();
    assert!(b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        false,
        Some(ToneId::MuteOn)
    ));
    assert!(b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        false,
        None
    ));
    assert!(b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        false,
        None
    ));
    assert!(b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        false,
        None
    ));
    for _ in 0..5 {
        let _ = b.step(
            0,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            false,
            None,
        );
    }
    assert!(!b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        false,
        None
    ));
}
#[test]
fn noncritical_tones_obey_mute_but_fault_overrides_it() {
    let mut b = BuzzerEngine::new();
    assert!(!b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        true,
        Some(ToneId::Ack)
    ));
    b.stop();
    assert!(b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        true,
        true,
        None
    ));
}
#[test]
fn duty_alert_gets_faster_as_duty_rises() {
    let count = |duty| {
        let mut b = BuzzerEngine::new();
        (0..8)
            .filter(|_| {
                b.step(
                    duty,
                    DutyAlertThreshold::try_new(85).unwrap(),
                    false,
                    false,
                    None,
                )
            })
            .count()
    };
    assert!(count(98) > count(95));
    assert!(count(95) > count(88));
    assert_eq!(count(84), 0);
}
#[test]
fn critical_factory_reset_is_audible_while_muted() {
    let mut b = BuzzerEngine::new();
    assert!(b.step(
        0,
        DutyAlertThreshold::try_new(85).unwrap(),
        false,
        true,
        Some(ToneId::FactoryReset)
    ));
}

#[test]
fn duty_warning_obeys_user_mute() {
    let mut b = BuzzerEngine::new();
    for _ in 0..16 {
        assert!(!b.step(
            100,
            DutyAlertThreshold::try_new(85).unwrap(),
            false,
            true,
            None
        ));
    }
}

#[test]
fn persistent_fault_advances_pattern_and_overrides_muted_max_duty() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    let seq: [bool; 8] = core::array::from_fn(|_| b.step(100, threshold, true, true, None));
    // Fault pattern 0b1111_0000_1111_0000 must alternate high/low rather than sticking high.
    assert_eq!(seq, [true, true, true, true, false, false, false, false]);
}

#[test]
fn cleared_transient_fault_does_not_suppress_high_duty_alert() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    // Trigger fault for 4 ticks (high portion), then clear fault during low portion with 99% duty.
    for _ in 0..4 {
        assert!(b.step(99, threshold, true, false, None));
    }
    // Fault cleared: high duty must immediately buzz rather than being silenced by Fault's 0-bits.
    assert!(b.step(99, threshold, false, false, None));
}
