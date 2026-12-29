use super::*;

#[test]
fn failed_eeprom_write_stops_retrying_after_bound() {
    let mut p = Mock {
        reply: Some(parked_frame()),
        fail_eeprom_writes: true,
        ..Mock::default()
    };
    let mut app = App::<lcm_core::PintV, false>::new(&mut p);
    click_sequence(&mut app, &mut p, 1);
    for _ in 0..10 {
        let _ = app.step(&mut p, &mut [0; lcm_core::MAX_FRAME]);
    }
    assert_eq!(p.writes.len(), usize::from(MAX_WRITE_ATTEMPTS));
    assert!(p.storage.is_none());
}

#[test]
fn corrupt_primary_eeprom_recovers_from_mirrored_backup_slot() {
    let mut saved = Preferences::defaults();
    saved.idle_timeout_enabled = false;
    saved.personal_color_hue = 123;
    let backup = saved.encode();
    let mut storage = [0xff; hk32f030m::EEPROM_SIZE];
    storage[64..80].copy_from_slice(&backup);
    let mut mock = Mock {
        storage: Some(storage),
        ..Mock::default()
    };
    let app = App::<lcm_core::PintV, false>::new(&mut mock);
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
    let (mut store, _) = PrefsStore::load(&mut mock);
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
    let (mut store, _) = PrefsStore::load(&mut mock);
    store.prefs.personal_color_hue = 41;
    store.mark_dirty();
    store.flush(&mut mock);
    assert_eq!(mock.writes, [64, 0]);
    assert_eq!(PrefsStore::load(&mut mock).0.prefs, store.prefs);
    store.flush(&mut mock);
    store.flush(&mut mock);
    assert_eq!(mock.writes, [64, 0, 0, 64]);
}

/// Replay the actual write order, rebooting after each byte erase and program.
/// The HAL skips unchanged cells. This models cuts between operations only.
fn check_cuts(store: &mut PrefsStore, board: &mut Mock, next: Preferences) -> usize {
    let mut reboot = Mock {
        storage: board.storage,
        ..Mock::default()
    };
    let old = PrefsStore::load(&mut reboot).0.prefs;
    let primary = reboot
        .storage
        .as_ref()
        .and_then(|bytes| Preferences::decode(bytes[..PREFS_BYTES].try_into().unwrap()));
    board.writes.clear();
    store.prefs = next;
    store.mark_dirty();
    store.flush(board);

    let mut changed = 0;
    for (copy, &offset) in board.writes.iter().enumerate() {
        for (i, value) in next.encode().into_iter().enumerate() {
            let address = offset + i;
            let bytes = reboot.storage.get_or_insert([0xff; hk32f030m::EEPROM_SIZE]);
            if bytes[address] == value {
                continue;
            }
            changed += 1;
            for byte in [0xff, value] {
                reboot.storage.as_mut().unwrap()[address] = byte;
                let saved = PrefsStore::load(&mut reboot).0.prefs;
                assert!([old, next].contains(&saved), "torn record at {address}");
            }
        }
        // There is no generation number. If both copies pass CRC, primary wins.
        let expected = if copy == 0 && offset == 64 {
            primary.unwrap_or(next)
        } else {
            next
        };
        assert_eq!(PrefsStore::load(&mut reboot).0.prefs, expected);
    }
    assert_eq!(reboot.storage, board.storage);
    assert_eq!(PrefsStore::load(board).0.prefs, next);
    changed
}

#[test]
fn every_interrupted_mirror_write_recovers_a_complete_record() {
    let mut a = Preferences::defaults();
    a.personal_color_hue = 0xff;
    let mut b = a;
    b.enable_headlights = !a.enable_headlights;
    let mut c = b;
    c.personal_color_hue = 42;
    c.idle_timeout_enabled = !b.idle_timeout_enabled;

    let mut board = Mock::default();
    let (mut store, _) = PrefsStore::load(&mut board);
    check_cuts(&mut store, &mut board, a);
    // A flag and both checksum bytes change on each copy.
    assert_eq!(check_cuts(&mut store, &mut board, b), 6);
    assert_eq!(board.writes, [0, 64]);
    assert_eq!(check_cuts(&mut store, &mut board, b), 0);

    // A divergent backup must never supersede the valid primary.
    let bytes = board.storage.as_mut().unwrap();
    bytes[64..64 + PREFS_BYTES].copy_from_slice(&a.encode());
    let (mut store, _) = PrefsStore::load(&mut board);
    assert_eq!(store.prefs, b);
    check_cuts(&mut store, &mut board, c);
    assert_eq!(board.writes, [64, 0]);

    board.storage.as_mut().unwrap()[0] ^= 1;
    let (mut store, _) = PrefsStore::load(&mut board);
    assert_eq!(store.prefs, c);
    check_cuts(&mut store, &mut board, a);
    assert_eq!(board.writes, [0, 64]);
}
