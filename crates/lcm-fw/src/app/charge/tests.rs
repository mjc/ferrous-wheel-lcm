use super::{ChargeState, ChargeTracker, FULL_CHARGE_DWELL_MS};
use crate::tests::strategies::arb_refloat_state;
use lcm_core::{Decivolts, FootpadState, Motion, RefloatState, Source, Telemetry};
use proptest::prelude::*;

fn telemetry_with(source: Source, decivolts: u16) -> Telemetry {
    Telemetry {
        source,
        motion: Motion::Parked { pitch: 0 },
        pads: FootpadState::None,
        fault: None,
        erpm: 0,
        input_current: lcm_core::CentiampCurrent::ZERO,
        decivolts: Decivolts::try_new(decivolts).unwrap(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn charge_tracker_tracks_refloat_and_hw_charge_full_dwell_and_resets(
        steps in prop::collection::vec(
            (
                prop::option::of(prop_oneof![Just(None), arb_refloat_state().prop_map(Some)]),
                any::<bool>(),
                any::<bool>(),
                0u16..=4_000u16,
            ),
            1..=50,
        ),
    ) {
        let mut tracker = ChargeTracker::new();
        let mut model_dwell = 0u16;
        let mut model_state = ChargeState::None;

        for (tel_kind, charger_present, is_full_soc, dt_ms) in steps {
            let tel = tel_kind.map(|src| {
                let source = match src {
                    None => Source::Vesc,
                    Some(state) => Source::Refloat {
                        state,
                        handtest: false,
                        brightness: None,
                    },
                };
                telemetry_with(source, 600).display_sample()
            });
            let refloat_charging = matches!(
                tel_kind,
                Some(Some(RefloatState::Charging))
            );
            let out = tracker.update(tel.as_ref(), charger_present, is_full_soc, dt_ms);

            if !refloat_charging && !charger_present {
                model_dwell = 0;
                model_state = ChargeState::None;
            } else {
                if is_full_soc {
                    if model_dwell < FULL_CHARGE_DWELL_MS {
                        model_dwell = model_dwell.saturating_add(dt_ms);
                    }
                    if model_dwell >= FULL_CHARGE_DWELL_MS {
                        model_state = ChargeState::Full;
                    } else if model_state != ChargeState::Full {
                        model_state = ChargeState::Charging;
                    }
                } else {
                    model_dwell = 0;
                    if model_state != ChargeState::Full {
                        model_state = ChargeState::Charging;
                    }
                }
            }
            prop_assert_eq!(out, model_state);
            prop_assert_eq!(tracker.state(), model_state);
        }
    }
}

#[test]
fn charge_tracker_full_dwell_exact_boundary() {
    let mut tracker = ChargeTracker::new();
    assert_eq!(
        tracker.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(tracker.update(None, true, true, 999), ChargeState::Charging);
    assert_eq!(tracker.update(None, true, true, 1), ChargeState::Full);
}

#[test]
fn voltage_drop_watch_ratchets_up_while_dozing_and_triggers_after_unplug() {
    let mut watch = super::VoltageDropWatch::new();
    // Settle at 58.0 V and enter Dozing.
    watch.observe(580, false);
    watch.observe(580, true);
    assert!(!watch.has_dropped());

    // Plug in and charge up to 63.0 V while remaining in Dozing.
    for _ in 0..400 {
        watch.observe(630, true);
        assert!(!watch.has_dropped());
    }

    // Unplug: settling 0.4 V below the charged 63.0 V peak must trip has_dropped()
    // even though 62.6 V is still 4.6 V above the original 58.0 V doze entry voltage.
    for _ in 0..400 {
        watch.observe(626, true);
    }
    assert!(watch.has_dropped());
}

/// Live 10 Hz PintV full-charger trace (`62.5..=63.0 V` with ~1 s top-up pulses every 5.0 s).
const LIVE_PINTV_FULL_CHARGER_TRACE_DV: [u16; 150] = [
    629, 629, 629, 630, 628, 627, 626, 626, 626, 626, 626, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 626, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 625, 629, 629, 629, 629, 629, 629, 630, 630, 629, 627, 627, 626, 626, 626,
    626, 625, 625, 626, 626, 626, 626, 626, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 625, 625, 625, 625, 625, 627, 628, 629, 629, 629, 630, 630, 630, 630, 628,
    627, 626, 626, 626, 626, 626, 626, 626, 626, 626, 626, 626, 626, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625, 625,
    625, 625, 625, 625, 628, 629, 629, 629, 630, 630, 630, 630, 630, 628, 627, 626, 626,
];

#[test]
fn voltage_drop_watch_survives_live_pintv_cv_to_pulse_transition_all_phases() {
    for phase in 0..LIVE_PINTV_FULL_CHARGER_TRACE_DV.len() {
        let mut watch = super::VoltageDropWatch::new();
        // Finish CV charging at 63.0 V while already dozing.
        for _ in 0..100 {
            watch.observe(630, true);
            assert!(!watch.has_dropped());
        }
        // Transition into the live 5 s top-up pulse trace at every phase.
        let mut charger_rises = 0u32;
        for round in 0..4 {
            for offset in 0..LIVE_PINTV_FULL_CHARGER_TRACE_DV.len() {
                let dv = LIVE_PINTV_FULL_CHARGER_TRACE_DV
                    [(phase + offset) % LIVE_PINTV_FULL_CHARGER_TRACE_DV.len()];
                if watch.observe(dv, true) {
                    charger_rises += 1;
                }
                assert!(
                    !watch.has_dropped(),
                    "live PintV CV->pulse trace tripped has_dropped() at phase={phase} round={round} offset={offset}"
                );
            }
        }
        assert!(
            charger_rises >= 10,
            "expected repeated charger-pulse detections at phase={phase}, got {charger_rises}"
        );
    }
}

#[test]
fn voltage_drop_watch_unplug_after_pulsing_and_single_glitch_rejection() {
    let mut watch = super::VoltageDropWatch::new();
    for &dv in LIVE_PINTV_FULL_CHARGER_TRACE_DV
        .iter()
        .cycle()
        .take(LIVE_PINTV_FULL_CHARGER_TRACE_DV.len() * 2)
    {
        let _ = watch.observe(dv, true);
        assert!(!watch.has_dropped());
    }

    // Unplugging stops the 5 s pulses; steady drain below the re-anchored ~62.6 V
    // average must confirm drop even if a single-sample +0.4 V ADC glitch occurs.
    for step in 0..220 {
        let dv = if step == 100 { 629 } else { 622 };
        assert!(
            !watch.observe(dv, true),
            "single-sample ADC glitch must not register as a charger pulse"
        );
    }
    assert!(watch.has_dropped());
}

#[test]
fn full_charge_latches_through_soc_dips_but_unplug_resets_both_timers() {
    let mut tracker = ChargeTracker::new();
    assert_eq!(tracker.update(None, true, true, 2_000), ChargeState::Full);
    for _ in 0..59 {
        assert_eq!(tracker.update(None, true, false, 60_000), ChargeState::Full);
    }
    assert!(!tracker.take_full_reminder());
    assert_eq!(tracker.update(None, true, false, 60_000), ChargeState::Full);
    assert!(tracker.take_full_reminder());

    assert_eq!(tracker.update(None, true, true, 60_000), ChargeState::Full);
    assert_eq!(tracker.update(None, false, true, 20), ChargeState::None);
    assert_eq!(
        tracker.update(None, true, true, 1_999),
        ChargeState::Charging
    );
    assert_eq!(tracker.update(None, true, true, 1), ChargeState::Full);
    for _ in 0..59 {
        assert_eq!(tracker.update(None, true, true, 60_000), ChargeState::Full);
    }
    assert!(!tracker.take_full_reminder());
}

#[test]
fn charge_tracker_20ms_path_reminds_exactly_at_one_hour() {
    let mut tracker = ChargeTracker::new();
    for _ in 0..99 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Charging);
        assert!(!tracker.take_full_reminder());
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    assert!(!tracker.take_full_reminder());

    let ticks_per_hour = u32::from(super::FULL_CHARGE_REMINDER_SECS) * 50;
    for _ in 0..ticks_per_hour - 1 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
        assert!(!tracker.take_full_reminder());
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    assert!(tracker.take_full_reminder());
    assert!(!tracker.take_full_reminder());
}

#[test]
fn charge_tracker_host_update_handles_large_dt_ms_without_dropping_or_overflowing() {
    // dt_ms = 2_000 must credit 2 seconds per tick (1,800 ticks = 3,600 s).
    let mut two_sec = ChargeTracker::new();
    assert_eq!(
        two_sec.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(two_sec.update(None, true, true, 2_000), ChargeState::Full);
    for _ in 0..1_799 {
        assert_eq!(two_sec.update(None, true, true, 2_000), ChargeState::Full);
        assert!(!two_sec.take_full_reminder());
    }
    assert_eq!(two_sec.update(None, true, true, 2_000), ChargeState::Full);
    assert!(two_sec.take_full_reminder());
    assert!(!two_sec.take_full_reminder());

    // dt_ms = u16::MAX must neither wrap full_dwell_ms nor overflow full_remind_sub_ms.
    let mut max_dt = ChargeTracker::new();
    assert_eq!(
        max_dt.update(None, true, true, 1_000),
        ChargeState::Charging
    );
    assert_eq!(max_dt.update(None, true, true, u16::MAX), ChargeState::Full);
    // 55 * 65_535 = 3_604_425 ms >= 3_600_000 ms (first reminder fires on call 55).
    for _ in 0..54 {
        assert_eq!(max_dt.update(None, true, true, u16::MAX), ChargeState::Full);
        assert!(!max_dt.take_full_reminder());
    }
    assert_eq!(max_dt.update(None, true, true, u16::MAX), ChargeState::Full);
    assert!(max_dt.take_full_reminder());
}
