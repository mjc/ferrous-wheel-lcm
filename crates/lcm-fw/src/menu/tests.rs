use super::*;
use lcm_core::{anim::Effect, prefs::HeadlightPreset};
fn parked() -> MenuInput {
    MenuInput {
        stationary_pads: Some(FootpadState::None),
        ..MenuInput::default()
    }
}
#[test]
fn requires_parked_and_opens_on_click() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    assert_eq!(
        m.update(
            &mut p,
            MenuInput {
                click: true,
                ..MenuInput::default()
            }
        )
        .status,
        MenuStatus::Closed
    );
    let out = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    assert_eq!(out.feedback, Some(MenuFeedback::Enter));
    assert_eq!(
        out.status,
        MenuStatus::Open {
            category: MenuCategory::HeadlightPreset,
            value: Percent::try_new(0).unwrap()
        }
    );
}
#[test]
fn click_advances_and_right_pad_edits() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    let out = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    assert_eq!(
        out.status,
        MenuStatus::Open {
            category: MenuCategory::StatusBrightness,
            value: Percent::try_new(20).unwrap()
        }
    );
    let _ = m.update(
        &mut p,
        MenuInput {
            stationary_pads: Some(FootpadState::Right),
            ..parked()
        },
    );
    assert_eq!(p.status_brightness.get(), 40);
}
#[test]
fn preset_and_effect_cycles_are_validated() {
    let mut p = Preferences::defaults();
    p.headlight_preset = HeadlightPreset::Dim;
    assert!(adjust(&mut p, MenuCategory::HeadlightPreset, true));
    assert_eq!(p.headlight_preset, HeadlightPreset::Full);
    p.set_animation(AnimSlot::Shutdown, Effect::Classic);
    assert!(adjust(&mut p, MenuCategory::ShutdownAnim, true));
    assert_eq!(p.animation(AnimSlot::Shutdown), Effect::Off);
}
#[test]
fn unsafe_motion_exits_and_timeout_exits() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    assert_eq!(
        m.update(&mut p, MenuInput::default()).feedback,
        Some(MenuFeedback::Exit)
    );
    let _ = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    let mut out = MenuOutcome::default();
    for _ in 0..MENU_TIMEOUT_TICKS {
        out = m.update(&mut p, parked());
    }
    assert_eq!(out.status, MenuStatus::Closed);
    assert_eq!(out.feedback, Some(MenuFeedback::Exit));
}
#[test]
fn both_pads_do_not_change_setting() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    let out = m.update(
        &mut p,
        MenuInput {
            stationary_pads: Some(FootpadState::Both),
            ..parked()
        },
    );
    assert!(!out.dirty);
}

#[test]
fn held_pad_does_not_spam_boolean_toggles_and_rate_limits_continuous_values() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    // Open menu -> HeadlightPreset (discrete, edge-only).
    let _ = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    // Holding right pad across 12 ticks must only change HeadlightPreset ONCE (on rising edge).
    let mut dirty_count = 0u8;
    for _ in 0..12 {
        if m.update(
            &mut p,
            MenuInput {
                stationary_pads: Some(FootpadState::Right),
                ..parked()
            },
        )
        .dirty
        {
            dirty_count += 1;
        }
    }
    assert_eq!(dirty_count, 1);

    // Advance to StatusBrightness (continuous, repeats every PAD_REPEAT_TICKS).
    let _ = m.update(
        &mut p,
        MenuInput {
            click: true,
            ..parked()
        },
    );
    let initial = p.status_brightness.get();
    let mut cont_dirty = 0u8;
    for _ in 0..(PAD_REPEAT_TICKS + 1) {
        if m.update(
            &mut p,
            MenuInput {
                stationary_pads: Some(FootpadState::Right),
                ..parked()
            },
        )
        .dirty
        {
            cont_dirty += 1;
        }
    }
    // 1 initial edge + 1 repeat after PAD_REPEAT_TICKS ticks.
    assert_eq!(cont_dirty, 2);
    assert_eq!(p.status_brightness.get(), initial + 40);
}

#[test]
fn exact_menu_thresholds_are_preserved() {
    assert_eq!(MENU_TIMEOUT_TICKS, 197);
    assert_eq!(PAD_REPEAT_TICKS, 8);
}
