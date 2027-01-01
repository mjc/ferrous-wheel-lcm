use super::{ChargeState, ChargeTracker};

#[test]
fn charge_tracker_full_dwell_exact_boundary() {
    let mut tracker = ChargeTracker::new();
    for _ in 0..99 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Charging);
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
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
    for _ in 0..99 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Charging);
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    let ticks_per_hour = u32::from(super::FULL_CHARGE_REMINDER_SECS) * 50;
    for _ in 0..ticks_per_hour - 1 {
        assert_eq!(tracker.update_20ms(None, true, false), ChargeState::Full);
        assert!(!tracker.take_full_reminder());
    }
    assert!(!tracker.take_full_reminder());
    assert_eq!(tracker.update_20ms(None, true, false), ChargeState::Full);
    assert!(tracker.take_full_reminder());

    assert_eq!(tracker.update_20ms(None, false, true), ChargeState::None);
    for _ in 0..99 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Charging);
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    for _ in 0..ticks_per_hour - 1 {
        assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
        assert!(!tracker.take_full_reminder());
    }
    assert_eq!(tracker.update_20ms(None, true, true), ChargeState::Full);
    assert!(tracker.take_full_reminder());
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
