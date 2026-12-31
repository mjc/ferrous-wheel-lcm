extern crate std;

use super::*;
use crate::tests::strategies::arb_footpad;
use lcm_core::prefs::{DutyAlertThreshold, HeadlightPreset};
use proptest::prelude::*;

fn adjacent(level: u8, right: bool) -> Option<u8> {
    if right {
        (level < 3).then_some(level + 1)
    } else {
        level.checked_sub(1)
    }
}

fn slot_strategy() -> impl Strategy<Value = SettingSlot> {
    prop_oneof![
        Just(SettingSlot::Brightness),
        Just(SettingSlot::BarLook),
        Just(SettingSlot::DutyAlarm),
        Just(SettingSlot::IdleTimeout),
    ]
}

fn dt_ms_strategy() -> impl Strategy<Value = u16> {
    prop_oneof![
        1 => Just(0u16),
        3 => 1u16..=50,
        2 => (BAR_LOOK_REPEAT_MS - 1)..=(BAR_LOOK_REPEAT_MS + 1),
        2 => (SLOT_TIMEOUT_MS - 1)..=(SLOT_TIMEOUT_MS + 1),
        1 => any::<u16>(),
    ]
}

fn prefs_strategy() -> impl Strategy<Value = Preferences> {
    (
        0u8..4,
        0u8..Effect::COUNT,
        0u8..Effect::COUNT,
        70u8..=95,
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(preset_id, idle_id, ride_id, duty_pct, idle_timeout, duty_alerts)| {
                let mut p = Preferences::defaults();
                let preset = HeadlightPreset::from_wire_id(preset_id).unwrap();
                p.apply_headlight_preset(preset);
                p.set_animation(AnimSlot::Idle, Effect::from_wire_id(idle_id).unwrap());
                p.set_animation(AnimSlot::Ride, Effect::from_wire_id(ride_id).unwrap());
                p.duty_alert_pct = DutyAlertThreshold::try_new(duty_pct).unwrap();
                p.set_flag(Preferences::FLAG_DUTY_ALERTS, duty_alerts);
                p.apply_idle_timeout(idle_timeout);
                p
            },
        )
}

#[derive(Clone, Copy, Debug)]
enum MenuOp {
    Open {
        slot: SettingSlot,
        pads: FootpadState,
    },
    StepNext {
        pads: FootpadState,
    },
    Close,
    Update {
        stationary_pads: Option<FootpadState>,
        dt_ms: u16,
    },
}

fn menu_op_strategy() -> impl Strategy<Value = MenuOp> {
    prop_oneof![
        2 => (slot_strategy(), arb_footpad())
            .prop_map(|(slot, pads)| MenuOp::Open { slot, pads }),
        2 => arb_footpad().prop_map(|pads| MenuOp::StepNext { pads }),
        1 => Just(MenuOp::Close),
        6 => (
            prop_oneof![
                1 => Just(None),
                5 => arb_footpad().prop_map(Some),
            ],
            dt_ms_strategy(),
        )
            .prop_map(|(stationary_pads, dt_ms)| MenuOp::Update {
                stationary_pads,
                dt_ms,
            }),
    ]
}

struct EditorModel {
    slot: Option<SettingSlot>,
    last_pad: FootpadState,
    idle_ms: u16,
    repeat_ms: u16,
    marker_ms: u16,
}

impl EditorModel {
    fn new() -> Self {
        Self {
            slot: None,
            last_pad: FootpadState::None,
            idle_ms: 0,
            repeat_ms: 0,
            marker_ms: 0,
        }
    }

    fn open(&mut self, slot: SettingSlot, pads: FootpadState) -> u8 {
        self.slot = Some(slot);
        self.last_pad = if pads == FootpadState::Both {
            FootpadState::None
        } else {
            pads
        };
        self.idle_ms = 0;
        self.repeat_ms = 0;
        self.marker_ms = 1_000;
        slot.number()
    }

    fn close(&mut self) {
        self.slot = None;
        self.marker_ms = 0;
    }

    fn step_next(&mut self, pads: FootpadState) -> Option<u8> {
        match self.slot.and_then(SettingSlot::next) {
            Some(next) => Some(self.open(next, pads)),
            None => {
                self.close();
                None
            }
        }
    }

    fn update(
        &mut self,
        prefs: &mut Preferences,
        stationary_pads: Option<FootpadState>,
        dt_ms: u16,
    ) -> (bool, SlotCue) {
        let Some(slot) = self.slot else {
            return (false, SlotCue::NONE);
        };
        let pads = match stationary_pads {
            None | Some(FootpadState::Both) => {
                self.close();
                return (false, SlotCue::EXIT);
            }
            Some(p) => p,
        };
        self.marker_ms = self.marker_ms.saturating_sub(dt_ms);
        let prev = self.last_pad;
        self.last_pad = pads;
        if pads == FootpadState::None {
            self.repeat_ms = 0;
            self.idle_ms = self.idle_ms.saturating_add(dt_ms);
            if self.idle_ms >= SLOT_TIMEOUT_MS {
                self.close();
                return (false, SlotCue::EXIT);
            }
            return (false, SlotCue::NONE);
        }
        self.idle_ms = 0;
        let trigger = if pads != prev {
            self.repeat_ms = 0;
            true
        } else if slot == SettingSlot::BarLook {
            self.repeat_ms = self.repeat_ms.saturating_add(dt_ms);
            if self.repeat_ms >= BAR_LOOK_REPEAT_MS {
                self.repeat_ms = 0;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !trigger {
            return (false, SlotCue::NONE);
        }
        self.marker_ms = 0;
        let right = pads == FootpadState::Right;
        match slot {
            SettingSlot::Brightness => {
                let level = 3 - prefs.headlight_preset.id();
                let Some(next) = adjacent(level, right) else {
                    return (false, SlotCue::LIMIT);
                };
                prefs.headlight_preset = HeadlightPreset::from_wire_id(3 - next).unwrap();
                prefs.headlight_brightness =
                    lcm_core::Percent::try_new([15, 40, 70, 100][usize::from(next)]).unwrap();
                (true, SlotCue::pips(next + 1))
            }
            SettingSlot::BarLook => {
                const HIDDEN: u32 = (1 << 3)
                    | (1 << 5)
                    | (1 << 8)
                    | (1 << 11)
                    | (1 << 14)
                    | (1 << 15)
                    | (1 << 18)
                    | (1 << 19);
                let mut next_id = prefs.animation(AnimSlot::Idle).id();
                let offset = if right { 1 } else { Effect::COUNT - 1 };
                loop {
                    next_id = (next_id + offset) % Effect::COUNT;
                    if HIDDEN & (1u32 << next_id) == 0 {
                        break;
                    }
                }
                let next = Effect::from_wire_id(next_id).unwrap();
                let (ride, cue) = if next == Effect::Battery {
                    (Effect::Rainbow, SlotCue::CONFIRM)
                } else {
                    (next, SlotCue::TICK)
                };
                prefs.set_animation(AnimSlot::Idle, next);
                prefs.set_animation(AnimSlot::Ride, ride);
                prefs.set_flag(Preferences::FLAG_STATUS_LEDS, next != Effect::Off);
                (true, cue)
            }
            SettingSlot::DutyAlarm => {
                let stops = [70, 80, 90, 95];
                let level = stops
                    .iter()
                    .rposition(|pct| *pct <= prefs.duty_alert_pct.get())
                    .unwrap();
                let Some(next) = adjacent(u8::try_from(level).unwrap(), right) else {
                    return (false, SlotCue::LIMIT);
                };
                prefs.duty_alert_pct =
                    DutyAlertThreshold::try_new(stops[usize::from(next)]).unwrap();
                prefs.set_flag(Preferences::FLAG_DUTY_ALERTS, true);
                (true, SlotCue::pips(next + 1))
            }
            SettingSlot::IdleTimeout => {
                if prefs.idle_timeout_enabled() == right {
                    (false, SlotCue::LIMIT)
                } else {
                    prefs.apply_idle_timeout(right);
                    (
                        true,
                        if right {
                            SlotCue::CONFIRM
                        } else {
                            SlotCue::TICK
                        },
                    )
                }
            }
        }
    }
}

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
fn bar_look_home_effect_splits_ride_rainbow_and_repeats_on_hold() {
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
fn shared_elapsed_time_resets_at_idle_and_hold_transitions() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::None);

    // Idle time before a press must not make a later release time out early.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), SLOT_TIMEOUT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 0),
        (true, SlotCue::TICK)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), 500),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 0),
        (true, SlotCue::TICK)
    );

    // Held time from before release must not advance the new repeat interval.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 1),
        (true, SlotCue::TICK)
    );

    // The release starts a fresh idle interval, measured from that transition.
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), SLOT_TIMEOUT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert!(e.is_active());
    assert_eq!(
        e.update(&mut p, Some(FootpadState::None), 1),
        (false, SlotCue::EXIT)
    );
}

#[test]
fn bar_look_direction_change_at_zero_dt_edits_and_restarts_repeat_cadence() {
    let mut p = Preferences::defaults();
    let mut e = SlotEditor::new();
    e.open(SettingSlot::BarLook, FootpadState::None);

    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 200),
        (true, SlotCue::TICK)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 200),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 0),
        (true, SlotCue::CONFIRM)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Left), 1),
        (true, SlotCue::TICK)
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
        (false, SlotCue::NONE)
    );
    assert_eq!(p.animation(AnimSlot::Idle), initial);
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), BAR_LOOK_REPEAT_MS - 1),
        (false, SlotCue::NONE)
    );
    assert_eq!(
        e.update(&mut p, Some(FootpadState::Right), 1),
        (true, SlotCue::TICK)
    );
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

proptest! {
    #[test]
    fn slot_editor_state_machine_matches_reference_model(
        initial_prefs in prefs_strategy(),
        ops in prop::collection::vec(menu_op_strategy(), 0..=64),
    ) {
        let mut dut = SlotEditor::new();
        let mut model = EditorModel::new();
        let mut dut_prefs = initial_prefs;
        let mut model_prefs = initial_prefs;

        for op in ops {
            match op {
                MenuOp::Open { slot, pads } => {
                    prop_assert_eq!(dut.open(slot, pads), model.open(slot, pads));
                    prop_assert!(dut.show_marker());
                }
                MenuOp::StepNext { pads } => {
                    prop_assert_eq!(dut.step_next(pads), model.step_next(pads));
                }
                MenuOp::Close => {
                    dut.close();
                    model.close();
                    prop_assert!(!dut.show_marker());
                }
                MenuOp::Update { stationary_pads, dt_ms } => {
                    let prefs_before = dut_prefs;
                    let slot_before = dut.active_slot();
                    let got = dut.update(&mut dut_prefs, stationary_pads, dt_ms);
                    let exp = model.update(&mut model_prefs, stationary_pads, dt_ms);
                    prop_assert_eq!(got, exp);
                    prop_assert_eq!(dut_prefs, model_prefs);

                    // Safety & contract invariants.
                    let (dirty, cue) = got;
                    if !dirty {
                        prop_assert_eq!(dut_prefs, prefs_before);
                    } else {
                        prop_assert_ne!(dut_prefs, prefs_before);
                        prop_assert!(!dut.show_marker());
                    }
                    if slot_before.is_none() {
                        prop_assert_eq!(got, (false, SlotCue::NONE));
                    } else if matches!(stationary_pads, None | Some(FootpadState::Both)) {
                        prop_assert_eq!(got, (false, SlotCue::EXIT));
                        prop_assert!(!dut.is_active());
                    }
                    if slot_before == Some(SettingSlot::DutyAlarm) && dirty {
                        prop_assert!(dut_prefs.enable_duty_alerts());
                    }
                    if slot_before == Some(SettingSlot::Brightness) && dirty {
                        prop_assert_eq!(
                            dut_prefs.headlight_brightness,
                            dut_prefs.headlight_preset.percent()
                        );
                    }
                    if slot_before == Some(SettingSlot::IdleTimeout) && dirty {
                        prop_assert_eq!(
                            dut_prefs.idle_timeout_enabled(),
                            stationary_pads == Some(FootpadState::Right)
                        );
                    }
                    if cue == SlotCue::EXIT {
                        prop_assert!(!dut.is_active());
                    }
                }
            }
            prop_assert_eq!(dut.is_active(), model.slot.is_some());
            prop_assert_eq!(dut.active_slot(), model.slot);
            prop_assert_eq!(dut.show_marker(), model.marker_ms != 0);
        }
    }
}
