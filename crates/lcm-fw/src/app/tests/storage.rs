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
