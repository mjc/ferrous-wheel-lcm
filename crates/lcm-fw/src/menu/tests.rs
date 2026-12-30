use super::*;
use lcm_core::{anim::Effect, prefs::AnimSlot};

fn parked(dt_ms: u16) -> MenuInput {
    MenuInput {
        stationary_pads: Some(FootpadState::None),
        dt_ms,
        ..MenuInput::default()
    }
}

fn open_menu(m: &mut SettingsMenu, p: &mut Preferences) -> MenuOutcome {
    let _ = m.open(FootpadState::None);
    m.update(p, parked(20))
}

fn step_to(m: &mut SettingsMenu, p: &mut Preferences, target: MenuCategory) -> MenuOutcome {
    for _ in 0..MenuCategory::COUNT {
        let out = m.update(
            p,
            MenuInput {
                next_category: true,
                ..parked(20)
            },
        );
        if let MenuStatus::Open { category, .. } = out.status
            && category == target
        {
            return out;
        }
    }
    panic!("did not reach category {target:?}");
}

#[test]
fn requires_parked_and_opens_with_enter_feedback_and_flash() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    assert_eq!(
        m.update(
            &mut p,
            MenuInput {
                next_category: true,
                dt_ms: 20,
                ..MenuInput::default()
            }
        )
        .status,
        MenuStatus::Closed
    );

    let out = open_menu(&mut m, &mut p);
    assert_eq!(out.feedback, Some(MenuFeedback::Enter));
    assert_eq!(
        out.status,
        MenuStatus::Open {
            category: MenuCategory::HeadlightBrightness,
            preview: MenuPreview::CategoryFlash {
                category: MenuCategory::HeadlightBrightness,
            },
        }
    );

    // Explicit open() also returns Enter and preserves it for the first update().
    let mut m2 = SettingsMenu::new();
    assert_eq!(m2.open(FootpadState::None), MenuFeedback::Enter);
    let first = m2.update(&mut p, parked(20));
    assert_eq!(first.feedback, Some(MenuFeedback::Enter));
    assert_eq!(
        first.status,
        MenuStatus::Open {
            category: MenuCategory::HeadlightBrightness,
            preview: MenuPreview::CategoryFlash {
                category: MenuCategory::HeadlightBrightness,
            },
        }
    );
    let second = m2.update(&mut p, parked(20));
    assert_eq!(second.feedback, None);
}

#[test]
fn all_12_categories_wrap_forward_and_backward() {
    let mut cat = MenuCategory::HeadlightBrightness;
    let expected = [
        MenuCategory::HeadlightBrightness,
        MenuCategory::StatusBrightness,
        MenuCategory::BootAnim,
        MenuCategory::IdleAnim,
        MenuCategory::RideAnim,
        MenuCategory::DozeAnim,
        MenuCategory::ShutdownAnim,
        MenuCategory::PersonalColor,
        MenuCategory::DutyAlerts,
        MenuCategory::IdleTimeout,
        MenuCategory::EnableBeep,
        MenuCategory::EnableStatusLeds,
    ];
    assert_eq!(expected.len(), usize::from(MenuCategory::COUNT));

    for (idx, exp) in expected.iter().enumerate() {
        assert_eq!(cat, *exp);
        assert_eq!(usize::from(cat.index()), idx);
        assert_eq!(cat.next().prev(), cat);
        assert_eq!(cat.prev().next(), cat);
        cat = cat.next();
    }
    assert_eq!(cat, MenuCategory::HeadlightBrightness);

    // Verify backwards button-only navigation through the menu.
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = open_menu(&mut m, &mut p);
    let prev_out = m.update(
        &mut p,
        MenuInput {
            prev_category: true,
            ..parked(20)
        },
    );
    assert_eq!(prev_out.feedback, Some(MenuFeedback::Confirm));
    assert_eq!(
        prev_out.status,
        MenuStatus::Open {
            category: MenuCategory::EnableStatusLeds,
            preview: MenuPreview::CategoryFlash {
                category: MenuCategory::EnableStatusLeds,
            },
        }
    );
}

#[test]
fn button_only_adjust_sweeps_brightness_and_hue_and_toggles_new_flags() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = open_menu(&mut m, &mut p);

    // HeadlightBrightness: starts at 100%, step Down by 5% with button hold.
    let _ = step_to(&mut m, &mut p, MenuCategory::HeadlightBrightness);
    let down = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Down,
            ..parked(20)
        },
    );
    assert!(down.dirty);
    assert_eq!(down.feedback, Some(MenuFeedback::Tick));
    assert_eq!(p.headlight_brightness.get(), 95);
    assert_eq!(
        down.status,
        MenuStatus::Open {
            category: MenuCategory::HeadlightBrightness,
            preview: MenuPreview::HeadlightLevel(Percent::try_new(95).unwrap()),
        }
    );

    // Holding Down for 100 ms repeats another 5% step (works across 20 ms ticks).
    let mut repeat_dirty = 0u8;
    for _ in 0..5 {
        if m.update(
            &mut p,
            MenuInput {
                button_adjust: AdjustDir::Down,
                ..parked(20)
            },
        )
        .dirty
        {
            repeat_dirty += 1;
        }
    }
    assert_eq!(repeat_dirty, 1);
    assert_eq!(p.headlight_brightness.get(), 90);

    // Clamping at 100% does not mark dirty.
    p.headlight_brightness = Percent::MAX;
    let _ = m.update(&mut p, parked(20)); // release
    let clamped = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Up,
            ..parked(20)
        },
    );
    assert!(!clamped.dirty);
    assert_eq!(p.headlight_brightness.get(), 100);

    // StatusBrightness: starts at 20%, Up -> 25% -> 30% with 100 ms repeat.
    let _ = step_to(&mut m, &mut p, MenuCategory::StatusBrightness);
    let sb = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Up,
            ..parked(1)
        },
    );
    assert_eq!(p.status_brightness.get(), 25);
    assert_eq!(
        sb.status,
        MenuStatus::Open {
            category: MenuCategory::StatusBrightness,
            preview: MenuPreview::StatusBrightness(Percent::try_new(25).unwrap()),
        }
    );
    for _ in 0..CONTINUOUS_REPEAT_MS {
        let _ = m.update(
            &mut p,
            MenuInput {
                button_adjust: AdjustDir::Up,
                ..parked(1)
            },
        );
    }
    assert_eq!(p.status_brightness.get(), 30);

    // PersonalColor sweeps by +8 / -8 with wrap-around.
    let _ = step_to(&mut m, &mut p, MenuCategory::PersonalColor);
    let _ = m.update(&mut p, parked(20)); // release
    let hue_up = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Up,
            ..parked(20)
        },
    );
    assert_eq!(p.personal_color_hue, 8);
    assert_eq!(
        hue_up.status,
        MenuStatus::Open {
            category: MenuCategory::PersonalColor,
            preview: MenuPreview::PersonalColor(8),
        }
    );
    let _ = m.update(&mut p, parked(20));
    let _ = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Down,
            ..parked(20)
        },
    );
    assert_eq!(p.personal_color_hue, 0);
    let _ = m.update(&mut p, parked(20));
    let _ = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Down,
            ..parked(20)
        },
    );
    assert_eq!(p.personal_color_hue, 248);

    // EnableBeep and EnableStatusLeds toggle cleanly with Toggle preview.
    let _ = step_to(&mut m, &mut p, MenuCategory::EnableBeep);
    let _ = m.update(&mut p, parked(20));
    let beep = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Up,
            ..parked(20)
        },
    );
    assert!(!p.enable_beep());
    assert_eq!(
        beep.status,
        MenuStatus::Open {
            category: MenuCategory::EnableBeep,
            preview: MenuPreview::Toggle(false),
        }
    );

    let _ = step_to(&mut m, &mut p, MenuCategory::EnableStatusLeds);
    let _ = m.update(&mut p, parked(20));
    let leds = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Down,
            ..parked(20)
        },
    );
    assert!(!p.enable_status_leds());
    assert_eq!(
        leds.status,
        MenuStatus::Open {
            category: MenuCategory::EnableStatusLeds,
            preview: MenuPreview::Toggle(false),
        }
    );
}

#[test]
fn footpad_editing_and_both_pads_behavior() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = open_menu(&mut m, &mut p);
    let _ = step_to(&mut m, &mut p, MenuCategory::StatusBrightness);

    let right = m.update(
        &mut p,
        MenuInput {
            stationary_pads: Some(FootpadState::Right),
            dt_ms: 20,
            ..MenuInput::default()
        },
    );
    assert!(right.dirty);
    assert_eq!(p.status_brightness.get(), 25);

    let both = m.update(
        &mut p,
        MenuInput {
            stationary_pads: Some(FootpadState::Both),
            dt_ms: 20,
            ..MenuInput::default()
        },
    );
    assert!(!both.dirty);
    assert_eq!(p.status_brightness.get(), 25);

    let left = m.update(
        &mut p,
        MenuInput {
            stationary_pads: Some(FootpadState::Left),
            dt_ms: 20,
            ..MenuInput::default()
        },
    );
    assert!(left.dirty);
    assert_eq!(p.status_brightness.get(), 20);
}

#[test]
fn preview_flash_expires_after_400_ms() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = open_menu(&mut m, &mut p);
    let _ = step_to(&mut m, &mut p, MenuCategory::BootAnim);

    let during = m.update(&mut p, parked(CATEGORY_FLASH_MS - 1));
    assert_eq!(
        during.status,
        MenuStatus::Open {
            category: MenuCategory::BootAnim,
            preview: MenuPreview::CategoryFlash {
                category: MenuCategory::BootAnim,
            },
        }
    );

    let after = m.update(&mut p, parked(1));
    assert_eq!(
        after.status,
        MenuStatus::Open {
            category: MenuCategory::BootAnim,
            preview: MenuPreview::Animation(Effect::Battery),
        }
    );
}

#[test]
fn anim_repeats_every_600_ms_and_booleans_never_spam_toggle() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();
    let _ = open_menu(&mut m, &mut p);

    // DutyAlerts (boolean): holding must only toggle once.
    let _ = step_to(&mut m, &mut p, MenuCategory::DutyAlerts);
    let mut dirty_count = 0u8;
    for _ in 0..20 {
        if m.update(
            &mut p,
            MenuInput {
                stationary_pads: Some(FootpadState::Right),
                dt_ms: 76,
                ..MenuInput::default()
            },
        )
        .dirty
        {
            dirty_count += 1;
        }
    }
    assert_eq!(dirty_count, 1);

    // ShutdownAnim (animation): repeats every 600 ms while held.
    let _ = m.update(&mut p, parked(20)); // release
    let _ = step_to(&mut m, &mut p, MenuCategory::ShutdownAnim);
    p.set_animation(AnimSlot::Shutdown, Effect::Off);
    let _ = m.update(
        &mut p,
        MenuInput {
            button_adjust: AdjustDir::Up,
            ..parked(76)
        },
    );
    assert_eq!(p.animation(AnimSlot::Shutdown), Effect::Solid);

    let mut anim_dirty = 0u8;
    // 8 ticks * 76 ms = 608 ms >= 600 ms -> 1 repeat.
    for _ in 0..8 {
        if m.update(
            &mut p,
            MenuInput {
                button_adjust: AdjustDir::Up,
                ..parked(76)
            },
        )
        .dirty
        {
            anim_dirty += 1;
        }
    }
    assert_eq!(anim_dirty, 1);
    assert_eq!(p.animation(AnimSlot::Shutdown), Effect::Battery);
}

#[test]
fn exit_request_unsafe_motion_and_15s_timeout_close_menu() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();

    // Explicit exit request.
    let _ = open_menu(&mut m, &mut p);
    let exit = m.update(
        &mut p,
        MenuInput {
            exit_requested: true,
            ..parked(20)
        },
    );
    assert_eq!(exit.status, MenuStatus::Closed);
    assert_eq!(exit.feedback, Some(MenuFeedback::Exit));

    // Unsafe motion / missing stationary pads.
    let _ = open_menu(&mut m, &mut p);
    let unsafe_out = m.update(
        &mut p,
        MenuInput {
            stationary_pads: None,
            dt_ms: 20,
            ..MenuInput::default()
        },
    );
    assert_eq!(unsafe_out.status, MenuStatus::Closed);
    assert_eq!(unsafe_out.feedback, Some(MenuFeedback::Exit));

    // 15 s inactivity timeout across 76 ms frames.
    let _ = open_menu(&mut m, &mut p);
    let mut out = MenuOutcome::default();
    let mut elapsed = 0u16;
    while elapsed < MENU_TIMEOUT_MS {
        out = m.update(&mut p, parked(76));
        elapsed = elapsed.saturating_add(76);
        if out.status == MenuStatus::Closed {
            break;
        }
    }
    assert_eq!(out.status, MenuStatus::Closed);
    assert_eq!(out.feedback, Some(MenuFeedback::Exit));
    assert!(elapsed >= MENU_TIMEOUT_MS);
}

#[test]
fn effect_cycles_wrap_cleanly() {
    let mut p = Preferences::defaults();
    p.set_animation(AnimSlot::Shutdown, Effect::PersonalScan);
    assert!(adjust(&mut p, MenuCategory::ShutdownAnim, true));
    assert_eq!(p.animation(AnimSlot::Shutdown), Effect::Off);
    assert!(adjust(&mut p, MenuCategory::ShutdownAnim, false));
    assert_eq!(p.animation(AnimSlot::Shutdown), Effect::PersonalScan);
}

#[test]
fn status_matches_menu_lifecycle_and_update_outcome() {
    let mut m = SettingsMenu::new();
    let mut p = Preferences::defaults();

    assert_eq!(m.status(&p), MenuStatus::Closed);

    let _ = m.open(FootpadState::None);
    assert_eq!(
        m.status(&p),
        MenuStatus::Open {
            category: MenuCategory::HeadlightBrightness,
            preview: MenuPreview::CategoryFlash {
                category: MenuCategory::HeadlightBrightness,
            },
        }
    );

    let out = m.update(&mut p, parked(CATEGORY_FLASH_MS));
    assert_eq!(m.status(&p), out.status);

    m.close();
    assert_eq!(m.status(&p), MenuStatus::Closed);
}

#[test]
fn all_12_categories_preview_and_adjust_target_expected_fields() {
    let mut p = Preferences::defaults();
    p.headlight_brightness = Percent::try_new(80).unwrap();
    p.status_brightness = Percent::try_new(35).unwrap();
    p.animations = [
        Effect::Solid,
        Effect::Fire,
        Effect::Wave,
        Effect::Comet,
        Effect::Police,
    ];
    p.personal_color_hue = 40;
    p.set_flag(Preferences::FLAG_DUTY_ALERTS, true);
    p.set_flag(Preferences::FLAG_IDLE_TIMEOUT, false);
    p.set_flag(Preferences::FLAG_BEEP, true);
    p.set_flag(Preferences::FLAG_STATUS_LEDS, false);

    let expected_previews = [
        (
            MenuCategory::HeadlightBrightness,
            MenuPreview::HeadlightLevel(Percent::try_new(80).unwrap()),
        ),
        (
            MenuCategory::StatusBrightness,
            MenuPreview::StatusBrightness(Percent::try_new(35).unwrap()),
        ),
        (
            MenuCategory::BootAnim,
            MenuPreview::Animation(Effect::Solid),
        ),
        (MenuCategory::IdleAnim, MenuPreview::Animation(Effect::Fire)),
        (MenuCategory::RideAnim, MenuPreview::Animation(Effect::Wave)),
        (
            MenuCategory::DozeAnim,
            MenuPreview::Animation(Effect::Comet),
        ),
        (
            MenuCategory::ShutdownAnim,
            MenuPreview::Animation(Effect::Police),
        ),
        (MenuCategory::PersonalColor, MenuPreview::PersonalColor(40)),
        (MenuCategory::DutyAlerts, MenuPreview::Toggle(true)),
        (MenuCategory::IdleTimeout, MenuPreview::Toggle(false)),
        (MenuCategory::EnableBeep, MenuPreview::Toggle(true)),
        (MenuCategory::EnableStatusLeds, MenuPreview::Toggle(false)),
    ];

    for (category, expected) in expected_previews {
        assert_eq!(preview(&p, category, 0), expected);
        assert!(adjust(&mut p, category, true));
    }

    assert_eq!(p.headlight_brightness.get(), 85);
    assert_eq!(p.status_brightness.get(), 40);
    assert_eq!(
        p.animations,
        [
            Effect::Battery,
            Effect::Rainbow,
            Effect::Classic,
            Effect::Police,
            Effect::Wave,
        ]
    );
    assert_eq!(p.personal_color_hue, 48);
    assert!(!p.enable_duty_alerts());
    assert!(p.idle_timeout_enabled());
    assert!(!p.enable_beep());
    assert!(p.enable_status_leds());
}
