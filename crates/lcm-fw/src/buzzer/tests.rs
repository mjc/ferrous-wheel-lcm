extern crate std;

use super::*;
use proptest::prelude::*;

fn tone_spec(id: ToneId) -> (u16, u8, bool) {
    match id {
        ToneId::Ack => (0xC000, 16, false),
        ToneId::Nack => (0xFC00, 16, false),
        ToneId::MuteOn => (0xF000, 16, false),
        ToneId::MuteOff => (0x8F00, 16, false),
        ToneId::LockInhibited => (0xAA00, 16, false),
        ToneId::MenuTick => (0x8000, 4, false),
        ToneId::MenuConfirm => (0xCC00, 8, false),
        ToneId::Fault => (0xAAAF, 16, true),
        ToneId::Shutdown => (0xF0F0, 16, true),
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

#[derive(Clone, Copy, Debug)]
enum ModelMode {
    Idle,
    Preset { remaining: u8, tick: u8 },
    Tone { id: ToneId, tick: u8 },
    FaultLoop { tick: u8 },
}

impl ModelMode {
    fn is_critical(self) -> bool {
        match self {
            Self::Idle | Self::Preset { .. } => false,
            Self::Tone { id, .. } => tone_spec(id).2,
            Self::FaultLoop { .. } => true,
        }
    }
}

struct BuzzerModel {
    mode: ModelMode,
    duty_phase: u8,
}

impl BuzzerModel {
    fn new() -> Self {
        Self {
            mode: ModelMode::Idle,
            duty_phase: 0,
        }
    }

    fn trigger_preset_beeps(&mut self, count: u8) {
        if count == 0 || self.mode.is_critical() {
            return;
        }
        self.mode = ModelMode::Preset {
            remaining: count,
            tick: 0,
        };
    }

    fn step_10ms(&mut self, input: BuzzerInput) -> (bool, bool) {
        if input.fault_active {
            if !matches!(self.mode, ModelMode::FaultLoop { .. }) {
                self.mode = ModelMode::FaultLoop { tick: 0 };
            }
        } else {
            if matches!(self.mode, ModelMode::FaultLoop { .. }) {
                self.mode = ModelMode::Idle;
            }
            if let Some(id) = input.trigger {
                self.mode = ModelMode::Tone { id, tick: 0 };
            }
        }

        let (active_on, active_critical) = match self.mode {
            ModelMode::Idle => (false, false),
            ModelMode::Preset { remaining, tick } => {
                let on = tick < 5;
                if tick + 1 >= 20 {
                    if remaining <= 1 {
                        self.mode = ModelMode::Idle;
                    } else {
                        self.mode = ModelMode::Preset {
                            remaining: remaining - 1,
                            tick: 0,
                        };
                    }
                } else {
                    self.mode = ModelMode::Preset {
                        remaining,
                        tick: tick + 1,
                    };
                }
                (on, false)
            }
            ModelMode::Tone { id, tick } => {
                let (bits, len_bits, critical) = tone_spec(id);
                let bit_pos = usize::from(tick / 2);
                let on = (bits & (1_u16 << (15 - bit_pos))) != 0;
                if tick + 1 >= len_bits * 2 {
                    self.mode = ModelMode::Idle;
                } else {
                    self.mode = ModelMode::Tone { id, tick: tick + 1 };
                }
                (on, critical)
            }
            ModelMode::FaultLoop { tick } => {
                let (bits, len_bits, _) = tone_spec(ToneId::Fault);
                let bit_pos = usize::from(tick / 2);
                let on = (bits & (1_u16 << (15 - bit_pos))) != 0;
                self.mode = ModelMode::FaultLoop {
                    tick: if tick + 1 >= len_bits * 2 {
                        0
                    } else {
                        tick + 1
                    },
                };
                (on, true)
            }
        };

        let duty_on = if !input.flywheel_active && input.duty >= input.duty_alert_pct.get() {
            if input.duty >= 98 {
                self.duty_phase = 0;
                true
            } else {
                let period = 8 + (98 - input.duty).min(28);
                let on_ticks = period / 4;
                let phase = if self.duty_phase >= period {
                    0
                } else {
                    self.duty_phase
                };
                self.duty_phase = if phase + 1 >= period { 0 } else { phase + 1 };
                phase < on_ticks
            }
        } else {
            self.duty_phase = 0;
            false
        };

        let out = input.lock_alarm_active
            || (active_critical && active_on)
            || (!active_critical && duty_on)
            || (active_on && (input.force_unmuted || !input.muted));
        (out, active_critical)
    }
}

fn tone_strategy() -> impl Strategy<Value = ToneId> {
    prop_oneof![
        Just(ToneId::Ack),
        Just(ToneId::Nack),
        Just(ToneId::MuteOn),
        Just(ToneId::MuteOff),
        Just(ToneId::LockInhibited),
        Just(ToneId::MenuTick),
        Just(ToneId::MenuConfirm),
        Just(ToneId::Fault),
        Just(ToneId::Shutdown),
    ]
}

fn threshold_strategy() -> impl Strategy<Value = DutyAlertThreshold> {
    (70u8..=95).prop_map(|v| DutyAlertThreshold::try_new(v).unwrap())
}

fn duty_strategy() -> impl Strategy<Value = u8> {
    prop_oneof![
        2 => 0u8..70,
        4 => 70u8..=100,
        1 => 101u8..=u8::MAX,
    ]
}

fn buzzer_input_strategy() -> impl Strategy<Value = BuzzerInput> {
    (
        duty_strategy(),
        threshold_strategy(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        prop::option::weighted(0.25, tone_strategy()),
    )
        .prop_map(
            |(
                duty,
                duty_alert_pct,
                flywheel_active,
                fault_active,
                lock_alarm_active,
                force_unmuted,
                muted,
                trigger,
            )| BuzzerInput {
                duty,
                duty_alert_pct,
                flywheel_active,
                fault_active,
                lock_alarm_active,
                force_unmuted,
                muted,
                trigger,
            },
        )
}

#[derive(Clone, Copy, Debug)]
enum BuzzerOp {
    TriggerPreset(u8),
    Step(BuzzerInput),
}

fn buzzer_op_strategy() -> impl Strategy<Value = BuzzerOp> {
    prop_oneof![
        1 => prop_oneof![
            1 => Just(0u8),
            4 => 1u8..=4,
            1 => Just(u8::MAX),
            1 => any::<u8>(),
        ].prop_map(BuzzerOp::TriggerPreset),
        5 => buzzer_input_strategy().prop_map(BuzzerOp::Step),
    ]
}

fn count_rising_edges(duty: u8, threshold: DutyAlertThreshold, ticks: usize) -> usize {
    let mut b = BuzzerEngine::new();
    let mut prev = false;
    let mut edges = 0usize;
    for _ in 0..ticks {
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
}

#[test]
fn tick_constant_is_10ms() {
    assert_eq!(BUZZER_TICK_MS, 10);
}

#[test]
fn all_tone_patterns_match_alcm_at_20ms_per_bit() {
    for id in [
        ToneId::Ack,
        ToneId::Nack,
        ToneId::MuteOn,
        ToneId::MuteOff,
        ToneId::LockInhibited,
        ToneId::MenuTick,
        ToneId::MenuConfirm,
        ToneId::Fault,
        ToneId::Shutdown,
    ] {
        let (bits, len_bits, critical) = tone_spec(id);
        let expected = expand_pattern(bits, usize::from(len_bits));
        assert_eq!(
            capture_tone(id, usize::from(len_bits), false, false),
            expected,
            "unmuted mismatch for {id:?}"
        );
        let muted_actual = capture_tone(id, usize::from(len_bits), true, false);
        assert_eq!(
            muted_actual,
            if critical { expected } else { [false; 32] },
            "mute handling failed for {id:?}"
        );
        assert_eq!(
            capture_tone(id, usize::from(len_bits), true, true),
            expected,
            "force_unmuted failed for {id:?}"
        );
    }
}

#[test]
fn nack_has_expected_pulses() {
    let nack = capture_tone(ToneId::Nack, 16, false, false);
    assert_eq!(&nack[0..12], [true; 12].as_slice());
    assert_eq!(&nack[12..32], [false; 20].as_slice());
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
fn duty_ramp_exact_reference_stops() {
    let threshold = DutyAlertThreshold::try_new(70).unwrap();
    for (duty, period, on_ticks) in [
        (70_u8, 36_usize, 9_usize),
        (85, 21, 5),
        (90, 16, 4),
        (95, 11, 2),
        (97, 9, 2),
    ] {
        let mut b = BuzzerEngine::new();
        for t in 0..period {
            let on = b.step_10ms(BuzzerInput {
                duty,
                duty_alert_pct: threshold,
                ..BuzzerInput::default()
            });
            assert_eq!(on, t < on_ticks, "duty={duty} tick={t}");
        }
        assert!(b.step_10ms(BuzzerInput {
            duty,
            duty_alert_pct: threshold,
            ..BuzzerInput::default()
        }));
    }
    assert_eq!(count_rising_edges(69, threshold, 200), 0);
    assert!(count_rising_edges(97, threshold, 200) > count_rising_edges(95, threshold, 200));
    assert!(count_rising_edges(95, threshold, 200) > count_rising_edges(90, threshold, 200));
    assert!(count_rising_edges(90, threshold, 200) > count_rising_edges(85, threshold, 200));
    assert!(count_rising_edges(85, threshold, 200) > count_rising_edges(70, threshold, 200));
    assert!(count_rising_edges(70, threshold, 200) > 0);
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

proptest! {
    #[test]
    fn persistent_fault_repeats_over_duty_and_mute(
        cycles in 2..=8usize,
        mut input in buzzer_input_strategy(),
    ) {
        let mut engine = BuzzerEngine::new();
        input.fault_active = true;
        input.lock_alarm_active = false;
        input.muted = true;
        input.duty = 100;
        let expected = expand_pattern(0xAAAF, 16);
        for _ in 0..cycles {
            let cycle: [bool; 32] = core::array::from_fn(|_| engine.step_10ms(input));
            prop_assert_eq!(cycle, expected);
        }
    }

    #[test]
    fn buzzer_engine_matches_reference_model(
        ops in prop::collection::vec(buzzer_op_strategy(), 0..=80),
    ) {
        let mut engine = BuzzerEngine::new();
        let mut model = BuzzerModel::new();

        for op in ops {
            match op {
                BuzzerOp::TriggerPreset(count) => {
                    engine.trigger_preset_beeps(count);
                    model.trigger_preset_beeps(count);
                }
                BuzzerOp::Step(inp) => {
                    let actual = engine.step_10ms(inp);
                    let (expected, active_critical) = model.step_10ms(inp);
                    prop_assert_eq!(actual, expected);

                    // Key safety invariants.
                    if inp.lock_alarm_active {
                        prop_assert!(actual);
                    }
                    if !inp.flywheel_active && inp.duty >= 98 && !active_critical {
                        prop_assert!(actual);
                    }
                }
            }
        }
    }

    #[test]
    fn preset_beeps_exact_cadence_and_mute_semantics(
        count in prop_oneof![
            5 => 1u8..=8,
            1 => Just(u8::MAX),
            2 => 9u8..=64,
        ],
        muted in any::<bool>(),
        force_unmuted in any::<bool>(),
    ) {
        let mut b = BuzzerEngine::new();
        b.trigger_preset_beeps(count);
        let audible = !muted || force_unmuted;
        for beep in 0..count {
            for t in 0..20 {
                let on = b.step_10ms(BuzzerInput {
                    muted,
                    force_unmuted,
                    ..BuzzerInput::default()
                });
                prop_assert_eq!(on, audible && t < 5, "beep={} tick={}", beep, t);
            }
        }
        // Returns to idle immediately after the finite sequence completes.
        let tail_on = b.step_10ms(BuzzerInput {
            muted,
            force_unmuted,
            ..BuzzerInput::default()
        });
        prop_assert!(!tail_on);
    }

    #[test]
    fn preset_beeps_zero_is_noop_for_any_state(
        prefix in prop::collection::vec(buzzer_op_strategy(), 0..=30),
        suffix in prop::collection::vec(buzzer_input_strategy(), 1..=20),
    ) {
        let mut untouched = BuzzerEngine::new();
        let mut with_zero = BuzzerEngine::new();
        for op in prefix {
            match op {
                BuzzerOp::TriggerPreset(c) => {
                    untouched.trigger_preset_beeps(c);
                    with_zero.trigger_preset_beeps(c);
                }
                BuzzerOp::Step(inp) => {
                    let _ = untouched.step_10ms(inp);
                    let _ = with_zero.step_10ms(inp);
                }
            }
        }
        with_zero.trigger_preset_beeps(0);
        for inp in suffix {
            prop_assert_eq!(with_zero.step_10ms(inp), untouched.step_10ms(inp));
        }
    }

    #[test]
    fn duty_ramp_period_monotonic_and_threshold_reset(
        threshold in threshold_strategy(),
        below_offset in 1u8..=70,
        d1 in 70u8..=97,
        d2 in 70u8..=97,
        muted in any::<bool>(),
        force_unmuted in any::<bool>(),
        solid_duty in 98u8..=u8::MAX,
    ) {
        let (low, high) = if d1 <= d2 { (d1, d2) } else { (d2, d1) };
        let th = threshold.get();

        // Below threshold is silent even with force_unmuted.
        let below = th.saturating_sub(below_offset);
        let mut b_below = BuzzerEngine::new();
        for _ in 0..40 {
            let on = b_below.step_10ms(BuzzerInput {
                duty: below,
                duty_alert_pct: threshold,
                muted,
                force_unmuted,
                ..BuzzerInput::default()
            });
            prop_assert!(!on);
        }

        // Flywheel suppresses duty alert completely even for solid duty and force_unmuted.
        let mut b_fly = BuzzerEngine::new();
        for _ in 0..40 {
            let on = b_fly.step_10ms(BuzzerInput {
                duty: solid_duty,
                duty_alert_pct: threshold,
                flywheel_active: true,
                muted,
                force_unmuted: true,
                ..BuzzerInput::default()
            });
            prop_assert!(!on);
        }

        // Solid duty (>= 98) bypasses UI mute.
        let mut b_solid = BuzzerEngine::new();
        for _ in 0..20 {
            let on = b_solid.step_10ms(BuzzerInput {
                duty: solid_duty,
                duty_alert_pct: threshold,
                muted: true,
                force_unmuted: false,
                ..BuzzerInput::default()
            });
            prop_assert!(on);
        }

        // For any duty in [threshold, 97], verify exact pulse shape and phase reset on drop.
        if high >= th {
            let period = 8 + (98 - high).min(28);
            let on_ticks = period / 4;
            let mut b = BuzzerEngine::new();
            for cycle in 0..2 {
                for t in 0..period {
                    let on = b.step_10ms(BuzzerInput {
                        duty: high,
                        duty_alert_pct: threshold,
                        muted,
                        force_unmuted,
                        ..BuzzerInput::default()
                    });
                    prop_assert_eq!(on, t < on_ticks, "cycle={} duty={} tick={}", cycle, high, t);
                }
            }
            // Drop below threshold after advancing into the off window, then re-enter at tick 0.
            for _ in 0..on_ticks {
                let _ = b.step_10ms(BuzzerInput {
                    duty: high,
                    duty_alert_pct: threshold,
                    ..BuzzerInput::default()
                });
            }
            let dropped = b.step_10ms(BuzzerInput {
                duty: th - 1,
                duty_alert_pct: threshold,
                ..BuzzerInput::default()
            });
            prop_assert!(!dropped);
            let reentered = b.step_10ms(BuzzerInput {
                duty: high,
                duty_alert_pct: threshold,
                ..BuzzerInput::default()
            });
            prop_assert!(reentered);
        }

        // Monotonic pulse rate as duty increases.
        let low_edges = count_rising_edges(low, threshold, 200);
        let high_edges = count_rising_edges(high, threshold, 200);
        prop_assert!(high_edges >= low_edges);
    }

    #[test]
    fn legacy_step_wrapper_matches_step_10ms(
        steps in prop::collection::vec(
            (
                duty_strategy(),
                threshold_strategy(),
                any::<bool>(),
                any::<bool>(),
                prop::option::weighted(0.25, tone_strategy()),
            ),
            0..=64,
        ),
    ) {
        let mut legacy = BuzzerEngine::new();
        let mut modern = BuzzerEngine::new();
        for (duty, threshold, fault_active, muted, trigger) in steps {
            let l = legacy.step(duty, threshold, fault_active, muted, trigger);
            let m = modern.step_10ms(BuzzerInput {
                duty,
                duty_alert_pct: threshold,
                flywheel_active: false,
                fault_active,
                lock_alarm_active: false,
                force_unmuted: false,
                muted,
                trigger,
            });
            prop_assert_eq!(l, m);
        }
    }
}
