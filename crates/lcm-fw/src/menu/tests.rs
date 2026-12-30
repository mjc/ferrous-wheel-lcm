use super::*;
use lcm_core::prefs::{DutyAlertThreshold, HeadlightPreset};

#[test]
fn open_step_next_and_beep_counts_cover_all_four_slots() {
    let mut e = SlotEditor::new();
    assert!(!e.is_active());
    assert_eq!(e.open(SettingSlot::Brightness, FootpadState::None), 2);
    assert_eq!(e.active_slot(), Some(SettingSlot::Brightness));
    assert_eq!(e.step_next(FootpadState::None), Some(3));
    assert_eq!(e.active_slot(), Some(SettingSlot::BarLook));
    assert_eq!(e.step_next(FootpadState::None), Some(4));
    assert_eq!(e.active_slot(), Some(SettingSlot::DutyAlarm));
    assert_eq!(e.step_next(FootpadState::None), Some(5));
    assert_eq!(e.active_slot(), Some(SettingSlot::IdleTimeout));
    assert_eq!(e.step_next(FootpadState::None), None);
    assert!(!e.is_active());
}

#[test]
fn brightness_slot_steps_clamped_and_returns_pips_or_limit() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::Brightness, FootpadState::None);

    // Already at Full (100%): Right hits limit.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 20),
        (false, SlotCue::LIMIT)
    );
    assert_eq!(p.headlight_preset, HeadlightPreset::Full);

    // Step down Full -> Bright -> Medium -> Dim -> Limit.
    for (preset, pips) in [
        (HeadlightPreset::Bright, SlotCue::pips(3)),
        (HeadlightPreset::Medium, SlotCue::pips(2)),
        (HeadlightPreset::Dim, SlotCue::pips(1)),
    ] {
        assert_eq!(e.update(&mut p, Some(FootpadState::Left), 20), (true, pips));
        assert_eq!(p.headlight_preset, preset);
        assert_eq!(p.headlight_brightness, preset.percent());
        // Edge-triggered: holding Left does not auto-repeat brightness.
        assert_eq!(
            e.update(&mut p, Some(FootpadState::Left), 500),
            (false, SlotCue::NONE)
        );
        assert_eq!(
            e.update(&mut p, Some(FootpadState::None), 20),
            (false, SlotCue::NONE)
        );
    }
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 20),
        (false, SlotCue::LIMIT)
    );
}

#[test]
fn bar_look_slot_cycles_idle_and_ride_and_repeats_on_hold() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::None);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 20),
        (true, SlotCue::TICK)
    );
    let next = p.animation(AnimSlot::Idle);
    assert_eq!(next, Effect::Battery.next());
    assert_eq!(p.animation(AnimSlot::Ride), next);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 1),
        (true, SlotCue::TICK)
    );
    assert_eq!(p.animation(AnimSlot::Idle), next.next());

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 20),
        (true, SlotCue::TICK)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), BAR_LOOK_REPEAT_MS),
        (true, SlotCue::CONFIRM)
    );
    assert_eq!(p.animation(AnimSlot::Idle), Effect::Battery);
    assert_eq!(p.animation(AnimSlot::Ride), Effect::Rainbow);
}

#[test]
fn duty_alarm_slot_steps_70_80_90_95_and_never_disables() {
    let mut p = Preferences::defaults();
    assert_eq!(p.duty_alert_pct, DutyAlertThreshold::DEFAULT);
    assert_eq!(p.duty_alert_pct.get(), 70);

    let mut e = SlotEditor::new();
    e.open(SettingSlot::DutyAlarm, FootpadState::None);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 20),
        (false, SlotCue::LIMIT)
    );
    for (pct, pips) in [
        (80, SlotCue::pips(2)),
        (90, SlotCue::pips(3)),
        (95, SlotCue::pips(4)),
    ] {
        assert_eq!(
            e.update(&mut p, Some(FootpadState::Right), 20),
            (true, pips)
        );
        assert_eq!(p.duty_alert_pct.get(), pct);
        assert!(p.enable_duty_alerts());
        let _ = e.update(&mut p, Some(FootpadState::None), 20);
    }
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 20),
        (false, SlotCue::LIMIT)
    );
}

#[test]
fn idle_timeout_slot_is_explicit_left_off_right_on() {
    let mut p = Preferences::defaults();
    assert!(p.idle_timeout_enabled());
    let mut e = SlotEditor::new();
    e.open(SettingSlot::IdleTimeout, FootpadState::None);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 20),
        (false, SlotCue::LIMIT)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 20),
        (true, SlotCue::TICK)
    );
    assert!(!p.idle_timeout_enabled());
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 20),
        (true, SlotCue::CONFIRM)
    );
    assert!(p.idle_timeout_enabled());
}

#[test]
fn both_pads_unsafe_telemetry_and_timeout_close_immediately() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();

    e.open(SettingSlot::Brightness, FootpadState::None);
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Both), 20),
        (false, SlotCue::EXIT)
    );
    assert!(!e.is_active());

    e.open(SettingSlot::BarLook, FootpadState::None);
    assert_eq!(e.update(&mut p, None, 20), (false, SlotCue::EXIT));
    assert!(!e.is_active());

    e.open(SettingSlot::DutyAlarm, FootpadState::None);
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), SLOT_TIMEOUT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert!(e.is_active());
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), 1),
        (false, SlotCue::EXIT)
    );
    assert!(!e.is_active());
}
