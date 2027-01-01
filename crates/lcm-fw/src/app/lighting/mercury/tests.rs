use super::*;
use vesc_protocol::telemetry::encode_imu_roll_pitch;

fn sample(deg: f32) -> ImuSample {
    let bytes = encode_imu_roll_pitch(deg.to_radians().to_bits(), 0);
    lcm_core::imu::decode_imu(&bytes).unwrap()
}

fn render(m: &mut Mercury, brightness: u8, soc: Option<Percent>) -> [[u8; 3]; BAR_PIXELS] {
    let mut pixels = [[0; 3]; BAR_PIXELS];
    let reminder = m.begin_frame();
    if let Some(span) = m.paint(reminder, brightness, soc, &mut pixels) {
        span.paint(&mut pixels);
    }
    pixels
}

fn ride(m: &mut Mercury, deg: f32, ticks: u16) {
    for _ in 0..ticks {
        m.observe(sample(deg));
        m.tick(true, true);
        render(m, 255, Some(Percent::MAX));
    }
}

#[test]
fn pool_rounds_away_from_zero_across_the_full_bar() {
    for position in -64_i8..=64 {
        for target in -64_i8..=64 {
            let mut pool = Pool {
                position,
                target,
                remaining: Mercury::FRESH,
            };
            pool.advance();
            let delta = i16::from(target) - i16::from(position);
            let step = i16::from(position.abs_diff(target).div_ceil(4)) * delta.signum();
            assert_eq!(i16::from(pool.position), i16::from(position) + step);
        }
    }
}

#[test]
fn pool_slides_symmetrically_and_settles_without_wrap_or_jitter() {
    let mut a = Mercury::default();
    let mut b = Mercury::default();
    ride(&mut a, -30.0, 1);
    ride(&mut b, 30.0, 1);
    let edge = render(&mut a, 255, None);
    assert_eq!(edge[..2], [[255; 3]; 2]);
    assert_eq!(edge[2..], [[0, 0, 31]; 8]);
    let mut last = -64;
    for _ in 0..24 {
        ride(&mut a, 18.0, 1);
        ride(&mut b, -18.0, 1);
        let pos = a.pool.as_ref().unwrap().position;
        assert!((last..=64).contains(&pos) && pos - last <= 32);
        last = pos;
        let mut reverse = render(&mut b, 100, None);
        reverse.reverse();
        assert_eq!(render(&mut a, 100, None), reverse);
    }
    assert_eq!(last, 64);
    ride(&mut a, 0.0, 24);
    for deg in [-2.0, 0.5, -1.9, 2.0] {
        ride(&mut a, deg, 1);
        let pixels = render(&mut a, 255, None);
        assert_eq!(pixels[4..6], [[255; 3]; 2]);
        assert_eq!(pixels[3], [0, 0, 31]);
        assert_eq!(pixels[6], [0, 0, 31]);
    }
}

#[test]
fn stale_roll_has_no_direction_and_reacquires_without_old_momentum() {
    let mut m = Mercury::default();
    ride(&mut m, -18.0, 1);
    for _ in 0..4 {
        m.tick(true, true);
    }
    m.regular_sample(Some(sample(-18.0)));
    assert_eq!(render(&mut m, 255, None), [[0, 0, 31]; 10]);
    ride(&mut m, 18.0, 1);
    assert_eq!(render(&mut m, 255, None)[9], [255; 3]);
    m.regular_sample(None);
    assert!(m.pool.is_none());
}

#[test]
fn stop_pauses_the_clock_and_a_carve_or_overlay_restarts_qualification() {
    let mut m = Mercury::default();
    ride(&mut m, 10.0, RIDE_TICKS - 1);
    for _ in 0..500 {
        m.tick(false, true);
    }
    assert_eq!(m.ride_ticks_left, 1);
    ride(&mut m, -10.0, 200);
    for _ in 0..3 {
        ride(&mut m, 0.0, 80);
        assert!(!matches!(m.reminder, Reminder::Showing(_)));
        ride(&mut m, -10.0, 1);
    }
    ride(&mut m, 0.0, 100);
    assert!(matches!(m.reminder, Reminder::Showing(150)));
    ride(&mut m, 3.5, 1);
    assert!(matches!(m.reminder, Reminder::Showing(149)));
    m.observe(sample(5.0));
    assert!(matches!(m.reminder, Reminder::Level(0)));
    ride(&mut m, 0.0, 100);
    let _ = m.begin_frame(); // An overlay owns this frame.
    // The next visible frame starts a new qualification period.
    render(&mut m, 255, Some(Percent::MAX));
    ride(&mut m, 0.0, 99);
    assert!(!matches!(m.reminder, Reminder::Showing(_)));
    ride(&mut m, 0.0, 1);
    assert!(matches!(m.reminder, Reminder::Showing(150)));
    ride(&mut m, 0.0, 150);
    assert_eq!(m.ride_ticks_left, RIDE_TICKS);
    ride(&mut m, 0.0, 500);
    assert!(!matches!(m.reminder, Reminder::Showing(_)));
}

#[test]
fn reminder_respects_darkness_and_unknown_charge_and_preserves_fractional_led() {
    let mut m = Mercury::default();
    ride(&mut m, 0.0, RIDE_TICKS);
    for (pct, count) in [(0, 1), (40, 4), (41, 5), (80, 8), (100, 10)] {
        let pixels = render(&mut m, 255, Percent::try_new(pct));
        assert_eq!(pixels.iter().filter(|&&p| p != [0; 3]).count(), count);
        if pct == 41 {
            assert!(pixels[4][0] > 0 && pixels[4][0] < pixels[3][0]);
        }
    }
    assert_eq!(render(&mut m, 255, None)[0], [0, 0, 31]);
    assert_eq!(render(&mut m, 0, Some(Percent::MAX)), [[0; 3]; 10]);
    assert!(matches!(m.reminder, Reminder::Level(0)));
    for _ in 0..200 {
        m.observe(sample(0.0));
        m.tick(true, false);
        render(&mut m, 255, None);
    }
    assert!(matches!(m.reminder, Reminder::Level(0)));
}
