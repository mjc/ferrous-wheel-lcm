use super::*;

fn poll(app: &mut App, board: &mut Mock, reply: Option<&[u8]>) {
    let _ = app.telemetry.request(false);
    assert_eq!(
        app.observe_frame(PollKind::Telemetry, reply, board),
        AppAction::Continue
    );
}

#[test]
fn lost_link_warns_visually_without_sounding_buzzer() {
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
    let magenta =
        |pixels: &[[u8; 3]; 10]| pixels.iter().all(|&[r, g, b]| r > 0 && r == b && g == 0);
    board.button = true;
    for _ in 0..50 {
        assert_eq!(
            app.tick_1ms(&mut board, Some(UartIdle::simulated())),
            AppAction::Continue
        );
    }
    assert!(magenta(&board.pixels));
    board.button = false;
    assert!(!app.telemetry.live().is_some_and(|r| r.fault()));
    for _ in 0..120_000 {
        assert_eq!(app.tick_1ms(&mut board, None), AppAction::Continue);
    }
    assert!(!board.buzz_seen, "comm loss must never sound the buzzer");

    let reply = vesc_selective_frame(600, 700);
    poll(&mut app, &mut board, Some(&reply));
    assert!(!app.telemetry.comm_timeout_fault());
    for _ in 0..10 {
        app.tick_1ms(&mut board, Some(UartIdle::simulated()));
    }
    assert!(!magenta(&board.pixels));
    assert!(!board.buzz);

    // A live motor fault must still sound immediately.
    board.buzz_seen = false;
    let mut fault = reply;
    fault[21] = 1;
    assert!(seal_short_frame(&mut fault));
    poll(&mut app, &mut board, Some(&fault));
    assert!(app.telemetry.live().is_some_and(|r| r.fault()));
    for _ in 0..10 {
        app.tick_1ms(&mut board, None);
    }
    assert!(board.buzz_seen);
    board.button = true;
    assert!((0..10).any(|_| app.tick_1ms(&mut board, None) == AppAction::Shutdown));
}
