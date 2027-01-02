extern crate std;

use super::*;
#[test]
fn open_step_next_and_beep_counts_cover_all_four_slots() {
    let mut e = SlotEditor::new();
    assert!(!e.is_active());
    assert_eq!(e.open(SettingSlot::Brightness, FootpadState::None), 1);
    assert_eq!(e.active_slot(), Some(SettingSlot::Brightness));
    assert_eq!(e.step_next(FootpadState::None), Some(2));
    assert_eq!(e.active_slot(), Some(SettingSlot::BarLook));
    assert_eq!(e.step_next(FootpadState::None), Some(3));
    assert_eq!(e.active_slot(), Some(SettingSlot::DutyAlarm));
    assert_eq!(e.step_next(FootpadState::None), Some(4));
    assert_eq!(e.active_slot(), Some(SettingSlot::IdleTimeout));
    assert_eq!(e.step_next(FootpadState::None), None);
    assert!(!e.is_active());
}

#[test]
fn brightness_slot_changes_the_saved_preset_and_stops_at_both_ends() {
    let mut prefs = Preferences::defaults();
    prefs.apply_headlight_preset(lcm_core::prefs::HeadlightPreset::Dim);
    let mut editor = SlotEditor::new();
    editor.open(SettingSlot::Brightness, FootpadState::None);

    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Right), 1),
        (true, SlotCue::Pips(2))
    );
    assert_eq!(
        prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Medium
    );
    assert_eq!(prefs.headlight_brightness.get(), 40);

    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Left), 1),
        (true, SlotCue::Pips(1))
    );
    assert_eq!(
        prefs.headlight_preset,
        lcm_core::prefs::HeadlightPreset::Dim
    );
    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::None), 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Left), 1),
        (false, SlotCue::Limit)
    );
}

#[test]
fn duty_alarm_slot_enables_alerts_and_clamps_threshold() {
    let mut prefs = Preferences::defaults();
    prefs.apply_duty_alerts_enabled(false);
    let mut editor = SlotEditor::new();
    editor.open(SettingSlot::DutyAlarm, FootpadState::None);

    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Right), 1),
        (true, SlotCue::Pips(2))
    );
    assert_eq!(prefs.duty_alert_pct.get(), 80);
    assert!(prefs.enable_duty_alerts());

    editor.close();
    prefs.duty_alert_pct = lcm_core::prefs::DutyAlertThreshold::try_new(95).unwrap();
    editor.open(SettingSlot::DutyAlarm, FootpadState::None);
    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Right), 1),
        (false, SlotCue::Limit)
    );
}

#[test]
fn idle_timeout_slot_toggles_and_rejects_repeated_choice() {
    let mut prefs = Preferences::defaults();
    let mut editor = SlotEditor::new();
    editor.open(SettingSlot::IdleTimeout, FootpadState::None);

    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Left), 1),
        (true, SlotCue::Tick)
    );
    assert!(!prefs.idle_timeout_enabled());
    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::None), 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Left), 1),
        (false, SlotCue::Limit)
    );
    assert_eq!(
        editor.update(&mut prefs, Some(FootpadState::Right), 1),
        (true, SlotCue::Confirm)
    );
    assert!(prefs.idle_timeout_enabled());
}

#[test]
fn bar_look_home_effect_splits_ride_rainbow_and_repeats_on_hold() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::None);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 20),
        (true, SlotCue::Tick)
    );
    let next = p.animation(AnimSlot::Idle);
    assert_eq!(next, Effect::Battery.next());
    assert_eq!(p.animation(AnimSlot::Ride), next);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 1),
        (true, SlotCue::Tick)
    );
    assert_eq!(p.animation(AnimSlot::Idle), next.next());

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 20),
        (true, SlotCue::Tick)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), BAR_LOOK_REPEAT_MS),
        (true, SlotCue::Confirm)
    );
    assert_eq!(p.animation(AnimSlot::Idle), Effect::Battery);
    assert_eq!(p.animation(AnimSlot::Ride), Effect::Rainbow);
}

#[test]
fn shared_elapsed_time_resets_at_idle_and_hold_transitions() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::None);

    // Idle time before a press must not make a later release time out early.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), SLOT_TIMEOUT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 0),
        (true, SlotCue::Tick)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), 500),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 0),
        (true, SlotCue::Tick)
    );

    // Held time from before release must not advance the new repeat interval.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 1),
        (true, SlotCue::Tick)
    );

    // The release starts a fresh idle interval, measured from that transition.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), SLOT_TIMEOUT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert!(e.is_active());
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), 1),
        (false, SlotCue::Exit)
    );
}

#[test]
fn bar_look_direction_change_at_zero_dt_edits_and_restarts_repeat_cadence() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::None);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 200),
        (true, SlotCue::Tick)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 200),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 0),
        (true, SlotCue::Confirm)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 1),
        (true, SlotCue::Tick)
    );
}

#[test]
fn opening_bar_look_with_held_pad_preserves_repeat_cadence_without_initial_edit() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::Right);
    let initial = p.animation(AnimSlot::Idle);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 0),
        (false, SlotCue::Silent)
    );
    assert_eq!(p.animation(AnimSlot::Idle), initial);
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 1),
        (true, SlotCue::Tick)
    );
}

#[test]
fn both_pads_unsafe_telemetry_and_timeout_close_immediately() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();

    e.open(SettingSlot::Brightness, FootpadState::None);
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Both), 20),
        (false, SlotCue::Exit)
    );
    assert!(!e.is_active());

    e.open(SettingSlot::BarLook, FootpadState::None);
    assert_eq!(e.update(&mut p, None, 20), (false, SlotCue::Exit));
    assert!(!e.is_active());

    e.open(SettingSlot::DutyAlarm, FootpadState::None);
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), SLOT_TIMEOUT_MS - 1),
        (false, SlotCue::Silent)
    );
    assert!(e.is_active());
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), 1),
        (false, SlotCue::Exit)
    );
    assert!(!e.is_active());
}
