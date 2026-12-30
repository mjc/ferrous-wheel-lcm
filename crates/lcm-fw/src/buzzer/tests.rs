use super::*;

fn input(trigger: Option<ToneId>) -> BuzzerInput {
    BuzzerInput {
        trigger,
        ..BuzzerInput::default()
    }
}

fn expand_pattern(bits: u16, len_bits: usize) -> [bool; 32] {
    let mut out = [false; 32];
    for (tick, slot) in out.iter_mut().enumerate().take(len_bits * 2) {
        let bit_idx = tick / 2;
        let shift = 15 - bit_idx;
        *slot = (bits & (1_u16 << shift)) != 0;
    }
    out
}

fn capture_tone(id: ToneId, len_bits: usize, muted: bool, force_unmuted: bool) -> [bool; 32] {
    let mut b = BuzzerEngine::new();
    let mut out = [false; 32];
    for (i, slot) in out.iter_mut().enumerate().take(len_bits * 2) {
        *slot = b.step_10ms(BuzzerInput {
            muted,
            force_unmuted,
            trigger: if i == 0 { Some(id) } else { None },
            ..BuzzerInput::default()
        });
    }
    // Engine must return to idle immediately after pattern completes.
    assert!(!b.step_10ms(BuzzerInput {
        muted,
        force_unmuted,
        ..BuzzerInput::default()
    }));
    out
}

#[test]
fn tick_constant_is_10ms() {
    assert_eq!(BUZZER_TICK_MS, 10);
}

#[test]
fn all_tone_patterns_match_alcm_at_20ms_per_bit() {
    let cases = [
        (ToneId::Ack, 0xC000, 16, false),
        (ToneId::Nack, 0xCC00, 16, false),
        (ToneId::MuteOn, 0xF000, 16, false),
        (ToneId::MuteOff, 0x8F00, 16, false),
        (ToneId::LockInhibited, 0xAA00, 16, false),
        (ToneId::MenuTick, 0x8000, 4, false),
        (ToneId::MenuConfirm, 0xCC00, 8, false),
        (ToneId::Fault, 0xAAAF, 16, true),
        (ToneId::Shutdown, 0xF0F0, 16, true),
    ];
    for (id, bits, len_bits, critical) in cases {
        let expected = expand_pattern(bits, len_bits);
        let actual = capture_tone(id, len_bits, false, false);
        assert_eq!(actual, expected, "unmuted mismatch for {id:?}");

        let muted_actual = capture_tone(id, len_bits, true, false);
        if critical {
            assert_eq!(
                muted_actual, expected,
                "critical mute override failed for {id:?}"
            );
        } else {
            assert_eq!(muted_actual, [false; 32], "mute failed for {id:?}");
        }
    }
}

#[test]
fn nack_has_expected_pulses() {
    let nack = capture_tone(ToneId::Nack, 16, false, false);
    assert_eq!(&nack[0..4], [true; 4].as_slice());
    assert_eq!(&nack[4..8], [false; 4].as_slice());
    assert_eq!(&nack[8..12], [true; 4].as_slice());
    assert_eq!(&nack[12..32], [false; 20].as_slice());
}

#[test]
fn preset_beeps_play_one_to_four_with_50ms_on_and_150ms_gap() {
    for count in 1..=4_u8 {
        let mut b = BuzzerEngine::new();
        b.trigger_preset_beeps(count);
        for _beep in 0..count {
            for t in 0..20 {
                let on = b.step_10ms(input(None));
                assert_eq!(on, t < 5, "count={count} tick={t}");
            }
        }
        assert!(
            !b.step_10ms(input(None)),
            "count={count} should finish idle"
        );
    }
}

#[test]
fn preset_beeps_zero_is_noop_and_respects_mute_and_force_unmuted() {
    let mut b = BuzzerEngine::new();
    assert!(b.step_10ms(input(Some(ToneId::Ack))));
    b.trigger_preset_beeps(0);
    // Ack bit 15 stays high for its second 10 ms tick.
    assert!(b.step_10ms(input(None)));

    let mut muted = BuzzerEngine::new();
    muted.trigger_preset_beeps(2);
    for _ in 0..40 {
        assert!(!muted.step_10ms(BuzzerInput {
            muted: true,
            ..BuzzerInput::default()
        }));
    }

    let mut forced = BuzzerEngine::new();
    forced.trigger_preset_beeps(1);
    for t in 0..20 {
        let on = forced.step_10ms(BuzzerInput {
            muted: true,
            force_unmuted: true,
            ..BuzzerInput::default()
        });
        assert_eq!(on, t < 5);
    }
}

#[test]
fn preset_beeps_are_blocked_by_and_interrupted_by_critical_alerts() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::DEFAULT;
    // Start Shutdown (critical) and ensure preset beeps cannot override it.
    assert!(b.step_10ms(BuzzerInput {
        muted: true,
        trigger: Some(ToneId::Shutdown),
        ..BuzzerInput::default()
    }));
    b.trigger_preset_beeps(3);
    // Shutdown bit 15..12 is 1111 (8 ticks true), then 0000 (8 ticks false).
    for _ in 0..7 {
        assert!(b.step_10ms(BuzzerInput {
            muted: true,
            duty_alert_pct: threshold,
            ..BuzzerInput::default()
        }));
    }
    assert!(!b.step_10ms(BuzzerInput {
        muted: true,
        duty_alert_pct: threshold,
        ..BuzzerInput::default()
    }));

    // Active preset beeps are interrupted immediately by fault_active.
    let mut b2 = BuzzerEngine::new();
    b2.trigger_preset_beeps(4);
    assert!(b2.step_10ms(BuzzerInput {
        muted: true,
        fault_active: true,
        ..BuzzerInput::default()
    }));

    // One-shot critical Fault (fault_active=false) also blocks preset beeps,
    // stays critical on its final tick (tick 31), and returns to idle after it.
    let mut b3 = BuzzerEngine::new();
    assert!(b3.step_10ms(BuzzerInput {
        muted: true,
        trigger: Some(ToneId::Fault),
        ..BuzzerInput::default()
    }));
    b3.trigger_preset_beeps(2);
    for _ in 1..31 {
        let _ = b3.step_10ms(BuzzerInput {
            muted: true,
            ..BuzzerInput::default()
        });
    }
    assert!(b3.step_10ms(BuzzerInput {
        muted: true,
        duty: 99,
        ..BuzzerInput::default()
    }));
    assert!(!b3.step_10ms(BuzzerInput {
        muted: true,
        ..BuzzerInput::default()
    }));
}

#[test]
fn preset_beeps_max_count_is_finite_not_fault_loop() {
    let mut b = BuzzerEngine::new();
    b.trigger_preset_beeps(u8::MAX);
    for beep in 0..u8::MAX {
        for t in 0..20 {
            let on = b.step_10ms(input(None));
            assert_eq!(on, t < 5, "beep={beep} tick={t}");
        }
    }
    assert!(!b.step_10ms(input(None)));
}

#[test]
fn lock_alarm_sounds_continuously_while_held_even_when_muted_or_in_flywheel() {
    let mut b = BuzzerEngine::new();
    for _ in 0..40 {
        assert!(b.step_10ms(BuzzerInput {
            duty: 100,
            flywheel_active: true,
            lock_alarm_active: true,
            muted: true,
            ..BuzzerInput::default()
        }));
    }
    // Also overrides 0-bits of fault while held.
    for _ in 0..16 {
        assert!(b.step_10ms(BuzzerInput {
            fault_active: true,
            lock_alarm_active: true,
            muted: true,
            ..BuzzerInput::default()
        }));
    }
    // Stops immediately once released.
    assert!(!b.step_10ms(BuzzerInput {
        muted: true,
        ..BuzzerInput::default()
    }));
}

#[test]
fn flywheel_suppresses_duty_buzzer_even_when_force_unmuted() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(70).unwrap();
    for duty in [70_u8, 85, 95, 98, 100] {
        for _ in 0..40 {
            assert!(!b.step_10ms(BuzzerInput {
                duty,
                duty_alert_pct: threshold,
                flywheel_active: true,
                force_unmuted: true,
                muted: true,
                ..BuzzerInput::default()
            }));
        }
    }
    // Non-duty tones still play during flywheel mode.
    assert!(b.step_10ms(BuzzerInput {
        duty: 100,
        duty_alert_pct: threshold,
        flywheel_active: true,
        trigger: Some(ToneId::Ack),
        ..BuzzerInput::default()
    }));
}

#[test]
fn force_unmuted_overrides_mute_for_tones_and_duty_in_config_mode() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    assert!(b.step_10ms(BuzzerInput {
        muted: true,
        force_unmuted: true,
        trigger: Some(ToneId::MenuTick),
        ..BuzzerInput::default()
    }));

    let mut b2 = BuzzerEngine::new();
    assert!(b2.step_10ms(BuzzerInput {
        duty: 99,
        duty_alert_pct: threshold,
        muted: true,
        force_unmuted: true,
        ..BuzzerInput::default()
    }));
}

#[test]
fn duty_ramp_periods_and_monotonic_speedup() {
    let threshold = DutyAlertThreshold::try_new(70).unwrap();
    let expected_periods = [
        (70_u8, 36_usize, 9_usize),
        (85, 21, 5),
        (90, 16, 4),
        (95, 11, 2),
        (97, 9, 2),
    ];

    for (duty, period, on_ticks) in expected_periods {
        let mut b = BuzzerEngine::new();
        for t in 0..period {
            let on = b.step_10ms(BuzzerInput {
                duty,
                duty_alert_pct: threshold,
                ..BuzzerInput::default()
            });
            assert_eq!(on, t < on_ticks, "duty={duty} tick={t}");
        }
        // Next period begins immediately on the following tick.
        assert!(b.step_10ms(BuzzerInput {
            duty,
            duty_alert_pct: threshold,
            ..BuzzerInput::default()
        }));
    }

    let count_beeps = |duty: u8| {
        let mut b = BuzzerEngine::new();
        let mut prev = false;
        let mut edges = 0_usize;
        for _ in 0..200 {
            let on = b.step_10ms(BuzzerInput {
                duty,
                duty_alert_pct: threshold,
                ..BuzzerInput::default()
            });
            if on && !prev {
                edges += 1;
            }
            prev = on;
        }
        edges
    };

    assert_eq!(count_beeps(69), 0);
    assert!(count_beeps(97) > count_beeps(95));
    assert!(count_beeps(95) > count_beeps(90));
    assert!(count_beeps(90) > count_beeps(85));
    assert!(count_beeps(85) > count_beeps(70));
    assert!(count_beeps(70) > 0);

    // At 98% and above, output is a solid continuous tone.
    for duty in [98_u8, 99, 100] {
        let mut b = BuzzerEngine::new();
        for _ in 0..40 {
            assert!(b.step_10ms(BuzzerInput {
                duty,
                duty_alert_pct: threshold,
                ..BuzzerInput::default()
            }));
        }
    }
}

#[test]
fn duty_warning_bypasses_ui_mute_and_resets_phase_below_threshold() {
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    let mut b = BuzzerEngine::new();
    for _ in 0..40 {
        assert!(
            b.step_10ms(BuzzerInput {
                duty: 100,
                duty_alert_pct: threshold,
                muted: true,
                ..BuzzerInput::default()
            }),
            "safety-critical duty alarm must bypass UI mute"
        );
    }

    let mut b2 = BuzzerEngine::new();
    // Advance into the off portion of an 85% period (period 21, on 5).
    for _ in 0..7 {
        let _ = b2.step_10ms(BuzzerInput {
            duty: 85,
            duty_alert_pct: threshold,
            ..BuzzerInput::default()
        });
    }
    assert!(!b2.step_10ms(BuzzerInput {
        duty: 80,
        duty_alert_pct: threshold,
        ..BuzzerInput::default()
    }));
    // Crossing threshold again fires immediately on tick 0.
    assert!(b2.step_10ms(BuzzerInput {
        duty: 85,
        duty_alert_pct: threshold,
        ..BuzzerInput::default()
    }));
}

#[test]
fn persistent_fault_loops_and_overrides_muted_max_duty() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    let expected = expand_pattern(0xAAAF, 16);
    for cycle in 0..2 {
        let seq: [bool; 32] = core::array::from_fn(|_| {
            b.step_10ms(BuzzerInput {
                duty: 100,
                duty_alert_pct: threshold,
                fault_active: true,
                muted: true,
                ..BuzzerInput::default()
            })
        });
        assert_eq!(seq, expected, "fault loop cycle {cycle} mismatch");
    }
}

#[test]
fn cleared_transient_fault_does_not_suppress_high_duty_alert() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    // First two ticks of Fault (0xAAAF) are high.
    assert!(b.step_10ms(BuzzerInput {
        duty: 99,
        duty_alert_pct: threshold,
        fault_active: true,
        ..BuzzerInput::default()
    }));
    assert!(b.step_10ms(BuzzerInput {
        duty: 99,
        duty_alert_pct: threshold,
        fault_active: true,
        ..BuzzerInput::default()
    }));
    // Fault clears right as bit 14 would be low; 99% duty must stay high.
    assert!(b.step_10ms(BuzzerInput {
        duty: 99,
        duty_alert_pct: threshold,
        fault_active: false,
        ..BuzzerInput::default()
    }));
}

#[test]
fn legacy_step_wrapper_forwards_to_step_10ms() {
    let mut b = BuzzerEngine::new();
    let threshold = DutyAlertThreshold::try_new(85).unwrap();
    assert!(b.step(0, threshold, false, false, Some(ToneId::Ack)));
    assert!(!b.step(0, threshold, false, true, Some(ToneId::Ack)));
    assert!(b.step(0, threshold, true, true, None));
    assert!(b.step(100, threshold, false, true, None));
    assert!(b.step(99, threshold, false, false, None));
}
