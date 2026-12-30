use super::*;

fn poll(app: &mut App, board: &mut Mock, reply: Option<&[u8]>) {
    let _ = app.telemetry.request(false);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, reply, board),
        AppAction::Continue
    );
}

#[test]
fn lost_link_warns_immediately_but_sounds_only_after_a_minute() {
    let mut board = Mock::default();
    let mut app = App::new(&mut board);
    app.boot_batt_announced = true;
    for _ in 0..10 {
        app.tick_1ms(&mut board, None);
    }
    let parked = parked_frame();
    let len = usize::from(parked[1]) + SHORT_FRAME_OVERHEAD;
    poll(&mut app, &mut board, Some(&parked[..len]));

    for _ in 0..5 {
        poll(&mut app, &mut board, None);
    }
    assert!(app.telemetry.comm_timeout_fault());
    assert!(app.telemetry.fresh_input().fault());
    for _ in 0..59_999 {
        assert_eq!(app.tick_1ms(&mut board, None), AppAction::Continue);
    }
    assert!(!board.buzz_seen, "early communication alarm");
    for _ in 0..10 {
        app.tick_1ms(&mut board, None);
    }
    assert!(board.buzz_seen);

    let reply = vesc_selective_frame(600, 700);
    poll(&mut app, &mut board, Some(&reply));
    assert!(!app.telemetry.comm_timeout_fault());
    for _ in 0..10 {
        app.tick_1ms(&mut board, None);
    }
    assert!(!board.buzz);

    // A second outage gets its own grace period.
    board.buzz_seen = false;
    for _ in 0..5 {
        poll(&mut app, &mut board, None);
    }
    for _ in 0..20 {
        app.tick_1ms(&mut board, None);
    }
    assert!(!board.buzz_seen);
    // A motor fault must override the quiet period immediately.
    let mut fault = reply;
    fault[21] = 1;
    assert!(seal_short_frame(&mut fault));
    poll(&mut app, &mut board, Some(&fault));
    assert!(app.telemetry.fresh_input().fault());
    for _ in 0..10 {
        app.tick_1ms(&mut board, None);
    }
    assert!(board.buzz_seen);
}
