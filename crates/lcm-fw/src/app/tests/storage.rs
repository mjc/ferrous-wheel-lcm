use super::*;

#[test]
fn failed_eeprom_write_stops_retrying_after_bound() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        fail_eeprom_writes: true,
        ..Mock::default()
    };
    let mut app = App::new(&mut p);
    click_sequence(&mut app, &mut p, 1);
    for _ in 0..90 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.writes.len(), usize::from(MAX_WRITE_ATTEMPTS));
    assert!(p.storage.is_none());
}

fn prepare_parked_dirty_app(mock: &mut Mock, hue: u8) -> App {
    let mut app = App::new(mock);
    let parked = parked_frame();
    let len = usize::from(parked[1]) + 5;
    let kind = app.next_poll_request().kind();
    assert_eq!(
        app.observe_frame(kind, Some(&parked[..len]), mock),
        AppAction::Continue
    );
    app.store.prefs.personal_color_hue = hue;
    app.store.mark_dirty();
    app
}

fn exit_via_action(app: &mut App, mock: &mut Mock, ota: bool) -> AppAction {
    if ota {
        let kind = app.next_poll_request().kind();
        app.observe_frame(kind, Some(&lcm_protocol::update::ENTER_OTA_FRAME), mock)
    } else {
        app.shutdown_outputs(mock, 1)
    }
}

#[test]
fn shutdown_and_ota_retry_eeprom_flush_until_persisted_or_budget_exhausted() {
    for (name, ota, expected_action) in [
        ("shutdown", false, AppAction::Shutdown),
        ("ota", true, AppAction::EnterOta),
    ] {
        // First write fails, retry succeeds and persists both mirrored slots.
        let mut p = Mock {
            fail_write: Some(1),
            ..Mock::default()
        };
        let mut app = prepare_parked_dirty_app(&mut p, 77);
        let expected_prefs = app.store.prefs;
        assert_eq!(exit_via_action(&mut app, &mut p, ota), expected_action);
        assert_eq!(p.writes, [64, 64, 0], "{name}: retry after first failure");
        assert!(!app.store.is_dirty(), "{name}: store should be clean");
        assert_eq!(
            decode_slot(p.storage.as_ref(), 0),
            Some(expected_prefs),
            "{name}: primary slot must contain saved prefs"
        );
        assert_eq!(
            decode_slot(p.storage.as_ref(), 64),
            Some(expected_prefs),
            "{name}: backup slot must contain saved prefs"
        );
        assert_eq!(PrefsStore::load(&mut p).prefs, expected_prefs);

        // One foreground failure leaves two remaining attempts (never exceeds MAX_WRITE_ATTEMPTS).
        let mut p_partial = Mock {
            fail_eeprom_writes: true,
            ..Mock::default()
        };
        let mut app_partial = prepare_parked_dirty_app(&mut p_partial, 88);
        assert!(!app_partial.store.flush_now(&mut p_partial));
        assert_eq!(p_partial.writes.len(), 1);
        assert_eq!(
            exit_via_action(&mut app_partial, &mut p_partial, ota),
            expected_action
        );
        assert_eq!(
            p_partial.writes.len(),
            usize::from(MAX_WRITE_ATTEMPTS),
            "{name}: must consume only remaining retry budget"
        );
        assert!(p_partial.storage.is_none());

        // Exhausted retries return immediately without looping or extra writes.
        let before = p_partial.writes.len();
        assert_eq!(
            exit_via_action(&mut app_partial, &mut p_partial, ota),
            expected_action
        );
        assert_eq!(
            p_partial.writes.len(),
            before,
            "{name}: exhausted store must not retry again"
        );

        // Permanent failure from scratch tries exactly MAX_WRITE_ATTEMPTS times and exits.
        let mut p_fail = Mock {
            fail_eeprom_writes: true,
            ..Mock::default()
        };
        let mut app_fail = prepare_parked_dirty_app(&mut p_fail, 99);
        assert_eq!(
            exit_via_action(&mut app_fail, &mut p_fail, ota),
            expected_action
        );
        assert_eq!(
            p_fail.writes.len(),
            usize::from(MAX_WRITE_ATTEMPTS),
            "{name}: permanent failure must stop at MAX_WRITE_ATTEMPTS"
        );
        assert!(p_fail.storage.is_none());
    }
}

#[test]
fn corrupt_primary_eeprom_recovers_from_mirrored_backup_slot() {
    let mut saved = Preferences::defaults();
    saved.set_flag(Preferences::FLAG_IDLE_TIMEOUT, false);
    saved.personal_color_hue = 123;
    let backup = saved.encode();
    let mut storage = [0xff; hk32f030m::EEPROM_SIZE];
    storage[64..80].copy_from_slice(&backup);
    let mut mock = Mock {
        storage: Some(storage),
        ..Mock::default()
    };
    let app = App::new(&mut mock);
    assert_eq!(app.store.prefs, saved);
}

#[test]
fn eeprom_mirror_updates_inactive_slot_first_preserving_valid_record() {
    let mut storage = [0xff; hk32f030m::EEPROM_SIZE];
    storage[64..80].copy_from_slice(&Preferences::defaults().encode());
    let mut mock = Mock {
        storage: Some(storage),
        fail_write: Some(1),
        ..Mock::default()
    };
    let mut store = PrefsStore::load(&mut mock);
    store.mark_dirty();
    store.flush(&mut mock);
    assert_eq!(mock.writes, [0]);
    assert_eq!(mock.storage, Some(storage));
    store.flush(&mut mock);
    assert_eq!(mock.writes, [0, 0, 64]);
}

#[test]
fn failed_second_write_preserves_new_copy_on_retry() {
    let mut mock = Mock {
        fail_write: Some(2),
        ..Mock::default()
    };
    let mut store = PrefsStore::load(&mut mock);
    store.prefs.personal_color_hue = 41;
    store.mark_dirty();
    store.flush(&mut mock);
    assert_eq!(mock.writes, [64, 0]);
    assert_eq!(PrefsStore::load(&mut mock).prefs, store.prefs);
    store.flush(&mut mock);
    store.flush(&mut mock);
    assert_eq!(mock.writes, [64, 0, 0, 64]);
}

/// Replay the actual write order, rebooting after every byte erase and program.
fn check_cuts(store: &mut PrefsStore, board: &mut Mock, next: Preferences) -> usize {
    let mut reboot = Mock {
        storage: board.storage,
        ..Mock::default()
    };
    let old = PrefsStore::load(&mut reboot).prefs;
    board.writes.clear();
    board.byte_ops.clear();
    store.prefs = next;
    store.mark_dirty();
    store.flush(board);

    for &(address, value) in &board.byte_ops {
        reboot.storage.get_or_insert([0xff; hk32f030m::EEPROM_SIZE])[address] = value;
        let saved = PrefsStore::load(&mut reboot).prefs;
        assert!([old, next].contains(&saved), "torn record at {address}");
    }
    assert_eq!(reboot.storage, board.storage);
    assert_eq!(PrefsStore::load(board).prefs, next);
    board.byte_ops.len() / 2
}

#[test]
fn seed_71_interrupted_update_and_retry_preserve_complete_records() {
    use lcm_core::prefs::{DutyAlertThreshold, HeadlightPreset};

    // The original ascending writer accepted mixed settings after byte 11.
    let old = Preferences {
        flags: 43,
        headlight_preset: HeadlightPreset::Dim,
        headlight_brightness: Percent::try_new(52).unwrap(),
        status_brightness: Percent::try_new(11).unwrap(),
        personal_color_hue: 218,
        animations: [
            Effect::EddyCurrent,
            Effect::EddyCurrent,
            Effect::RainbowBar,
            Effect::Off,
            Effect::Off,
        ],
        ..Preferences::blank()
    };
    let next = Preferences {
        flags: 20,
        headlight_preset: HeadlightPreset::Medium,
        headlight_brightness: Percent::try_new(41).unwrap(),
        status_brightness: Percent::try_new(44).unwrap(),
        personal_color_hue: 242,
        duty_alert_pct: DutyAlertThreshold::try_new(82).unwrap(),
        animations: [
            Effect::Fire,
            Effect::Off,
            Effect::Temper,
            Effect::Off,
            Effect::Solid,
        ],
    };
    let mut board = Mock::default();
    let mut store = PrefsStore::load(&mut board);
    check_cuts(&mut store, &mut board, Preferences::blank());
    check_cuts(&mut store, &mut board, old);
    let mut interrupted = board.storage.unwrap();
    check_cuts(&mut store, &mut board, next);
    for (address, value) in board.byte_ops {
        interrupted[address] = value;
        let mut retry = Mock {
            storage: Some(interrupted),
            ..Mock::default()
        };
        let mut reboot = PrefsStore::load(&mut retry);
        check_cuts(&mut reboot, &mut retry, next);
    }
}

#[test]
fn every_interrupted_mirror_write_recovers_a_complete_record() {
    let mut a = Preferences::defaults();
    a.personal_color_hue = 0xff;
    let mut b = a;
    b.set_flag(
        Preferences::FLAG_HEADLIGHTS,
        !b.flag(Preferences::FLAG_HEADLIGHTS),
    );
    let mut c = b;
    c.personal_color_hue = 42;
    c.set_flag(
        Preferences::FLAG_IDLE_TIMEOUT,
        !c.flag(Preferences::FLAG_IDLE_TIMEOUT),
    );

    let mut board = Mock::default();
    let mut store = PrefsStore::load(&mut board);
    check_cuts(&mut store, &mut board, a);
    assert_eq!(check_cuts(&mut store, &mut board, b), 10);
    assert_eq!(board.writes, [0, 64]);
    assert_eq!(check_cuts(&mut store, &mut board, b), 0);

    // A divergent backup must never supersede the valid primary.
    let bytes = board.storage.as_mut().unwrap();
    bytes[64..64 + PREFS_BYTES].copy_from_slice(&a.encode());
    let mut store = PrefsStore::load(&mut board);
    assert_eq!(store.prefs, b);
    check_cuts(&mut store, &mut board, c);
    assert_eq!(board.writes, [64, 0]);

    board.storage.as_mut().unwrap()[0] ^= 1;
    let mut store = PrefsStore::load(&mut board);
    assert_eq!(store.prefs, c);
    check_cuts(&mut store, &mut board, a);
    assert_eq!(board.writes, [0, 64]);
}

#[derive(Debug, Clone)]
enum StoreOp {
    Mutate(Preferences),
    MarkDirty,
    TickDebounce(u8),
    FlushNow {
        fail_first: bool,
        fail_second: bool,
    },
    FlushDebounced {
        fail_first: bool,
        fail_second: bool,
    },
    Reboot,
    CorruptByte {
        primary: bool,
        offset: usize,
        xor_mask: u8,
    },
}

fn arb_store_op() -> impl Strategy<Value = StoreOp> {
    prop_oneof![
        3 => arb_prefs().prop_map(StoreOp::Mutate),
        2 => Just(StoreOp::MarkDirty),
        3 => (0u8..=120).prop_map(StoreOp::TickDebounce),
        3 => (any::<bool>(), any::<bool>()).prop_map(|(fail_first, fail_second)| {
            StoreOp::FlushNow {
                fail_first,
                fail_second,
            }
        }),
        3 => (any::<bool>(), any::<bool>()).prop_map(|(fail_first, fail_second)| {
            StoreOp::FlushDebounced {
                fail_first,
                fail_second,
            }
        }),
        1 => Just(StoreOp::Reboot),
        1 => (any::<bool>(), 0usize..PREFS_BYTES, 1u8..=u8::MAX).prop_map(
            |(primary, offset, xor_mask)| StoreOp::CorruptByte {
                primary,
                offset,
                xor_mask,
            }
        ),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelSave {
    Clean,
    Pending(u8),
    Failed,
}

fn decode_slot(
    storage: Option<&[u8; hk32f030m::EEPROM_SIZE]>,
    offset: usize,
) -> Option<Preferences> {
    let bytes = storage?;
    let raw: [u8; PREFS_BYTES] = bytes[offset..offset + PREFS_BYTES].try_into().unwrap();
    Preferences::decode(&raw)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn interrupted_mirror_writes_always_recover_complete_record(
        initial in arb_prefs(),
        updates in prop::collection::vec(arb_prefs(), 1..=6),
    ) {
        let mut board = Mock::default();
        let mut store = PrefsStore::load(&mut board);
        check_cuts(&mut store, &mut board, initial);

        for next in updates {
            let prev = store.prefs;
            let changed = check_cuts(&mut store, &mut board, next);
            if next == prev {
                prop_assert_eq!(changed, 0);
            } else {
                // At minimum the changed field(s) and CRC differ.
                prop_assert!(changed >= 1);
            }
        }
    }

    #[test]
    fn prefs_store_model_matches_failure_retry_and_reboot_sequence(
        ops in prop::collection::vec(arb_store_op(), 1..=40),
    ) {
        let mut board = Mock::default();
        let mut store = PrefsStore::load(&mut board);
        let mut model_prefs = Preferences::defaults();
        let mut model_save = ModelSave::Clean;
        let mut model_primary_first = false;
        let mut model_debounce = 0u8;
        let mut consecutive_failures = 0u8;

        for op in ops {
            match op {
                StoreOp::Mutate(next) => {
                    store.prefs = next;
                    model_prefs = next;
                }
                StoreOp::MarkDirty => {
                    store.mark_dirty();
                    model_save = ModelSave::Pending(MAX_WRITE_ATTEMPTS);
                    model_debounce = super::super::eeprom_prefs::EEPROM_DEBOUNCE_20MS;
                    consecutive_failures = 0;
                }
                StoreOp::TickDebounce(steps) => {
                    store.tick_debounce_20ms(steps);
                    model_debounce = model_debounce.saturating_sub(steps);
                }
                StoreOp::FlushNow { fail_first, fail_second } => {
                    board.writes.clear();
                    board.fail_eeprom_writes = false;
                    board.fail_write = if fail_first {
                        Some(1)
                    } else if fail_second {
                        Some(2)
                    } else {
                        None
                    };
                    let prev_storage = board.storage;
                    let prev_primary = decode_slot(prev_storage.as_ref(), 0);
                    let prev_backup = decode_slot(prev_storage.as_ref(), 64);

                    let ok = store.flush_now(&mut board);
                    model_debounce = 0;
                    match model_save {
                        ModelSave::Clean => {
                            prop_assert!(ok);
                            prop_assert!(board.writes.is_empty());
                        }
                        ModelSave::Failed => {
                            prop_assert!(!ok);
                            prop_assert!(board.writes.is_empty());
                        }
                        ModelSave::Pending(attempts) => {
                            let (first, second) = if model_primary_first {
                                (0usize, 64usize)
                            } else {
                                (64usize, 0usize)
                            };
                            if fail_first {
                                prop_assert_eq!(&board.writes, &[first]);
                                prop_assert_eq!(board.storage, prev_storage);
                                prop_assert!(!ok);
                                consecutive_failures += 1;
                                model_debounce = super::super::eeprom_prefs::EEPROM_DEBOUNCE_20MS;
                                model_save = if attempts == 1 {
                                    ModelSave::Failed
                                } else {
                                    ModelSave::Pending(attempts - 1)
                                };
                            } else if fail_second {
                                prop_assert_eq!(&board.writes, &[first, second]);
                                model_primary_first = !model_primary_first;
                                prop_assert!(!ok);
                                consecutive_failures += 1;
                                model_debounce = super::super::eeprom_prefs::EEPROM_DEBOUNCE_20MS;
                                model_save = if attempts == 1 {
                                    ModelSave::Failed
                                } else {
                                    ModelSave::Pending(attempts - 1)
                                };
                                let kept_slot = decode_slot(board.storage.as_ref(), second);
                                let prev_kept = if second == 0 { prev_primary } else { prev_backup };
                                prop_assert_eq!(kept_slot, prev_kept);
                            } else {
                                prop_assert_eq!(&board.writes, &[first, second]);
                                model_primary_first = !model_primary_first;
                                model_save = ModelSave::Clean;
                                consecutive_failures = 0;
                                prop_assert!(ok);
                                prop_assert_eq!(decode_slot(board.storage.as_ref(), 0), Some(model_prefs));
                                prop_assert_eq!(decode_slot(board.storage.as_ref(), 64), Some(model_prefs));
                            }
                            prop_assert!(consecutive_failures <= MAX_WRITE_ATTEMPTS);
                        }
                    }
                    prop_assert_eq!(store.is_dirty(), model_save != ModelSave::Clean);
                }
                StoreOp::FlushDebounced { fail_first, fail_second } => {
                    board.writes.clear();
                    board.fail_eeprom_writes = false;
                    board.fail_write = if fail_first {
                        Some(1)
                    } else if fail_second {
                        Some(2)
                    } else {
                        None
                    };
                    let failed_now = store.flush_debounced(&mut board);
                    if model_debounce > 0 {
                        prop_assert!(!failed_now);
                        prop_assert!(board.writes.is_empty());
                    } else {
                        match model_save {
                            ModelSave::Clean | ModelSave::Failed => {
                                prop_assert!(!failed_now);
                                prop_assert!(board.writes.is_empty());
                            }
                            ModelSave::Pending(attempts) => {
                                if fail_first {
                                    model_debounce =
                                        super::super::eeprom_prefs::EEPROM_DEBOUNCE_20MS;
                                    model_save = if attempts == 1 {
                                        ModelSave::Failed
                                    } else {
                                        ModelSave::Pending(attempts - 1)
                                    };
                                    prop_assert_eq!(failed_now, attempts == 1);
                                } else if fail_second {
                                    model_primary_first = !model_primary_first;
                                    model_debounce =
                                        super::super::eeprom_prefs::EEPROM_DEBOUNCE_20MS;
                                    model_save = if attempts == 1 {
                                        ModelSave::Failed
                                    } else {
                                        ModelSave::Pending(attempts - 1)
                                    };
                                    prop_assert_eq!(failed_now, attempts == 1);
                                } else {
                                    model_primary_first = !model_primary_first;
                                    model_save = ModelSave::Clean;
                                    prop_assert!(!failed_now);
                                }
                            }
                        }
                    }
                    prop_assert_eq!(store.is_dirty(), model_save != ModelSave::Clean);
                }
                StoreOp::Reboot => {
                    let expected_primary = decode_slot(board.storage.as_ref(), 0);
                    let expected_backup = decode_slot(board.storage.as_ref(), 64);
                    let (expected_prefs, expected_pf) = if let Some(p) = expected_primary {
                        (p, false)
                    } else if let Some(b) = expected_backup {
                        (b, true)
                    } else {
                        (Preferences::defaults(), false)
                    };
                    store = PrefsStore::load(&mut board);
                    model_prefs = expected_prefs;
                    model_primary_first = expected_pf;
                    model_save = ModelSave::Clean;
                    model_debounce = 0;
                    consecutive_failures = 0;
                    prop_assert_eq!(store.prefs, model_prefs);
                    prop_assert!(!store.is_dirty());
                }
                StoreOp::CorruptByte { primary, offset, xor_mask } => {
                    let base = if primary { 0 } else { 64 };
                    if let Some(bytes) = board.storage.as_mut() {
                        bytes[base + offset] ^= xor_mask;
                    }
                }
            }
        }
    }
}
