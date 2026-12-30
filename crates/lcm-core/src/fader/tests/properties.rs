use super::*;
use crate::strategies::{arb_brightness, arb_percent};
use proptest::prelude::*;

fn arb_headlight() -> impl Strategy<Value = Headlight> {
    (-100i8..=100).prop_map(Headlight::from_signed_clamped)
}

fn arb_mode() -> impl Strategy<Value = HeadlightMode> {
    prop_oneof![
        Just(HeadlightMode::Active),
        Just(HeadlightMode::IdleDim),
        Just(HeadlightMode::Dozing),
        Just(HeadlightMode::ShuttingDown),
        Just(HeadlightMode::Off),
    ]
}

#[derive(Clone, Copy, Debug)]
enum TrackerOp {
    ObserveRemote(Option<LcmBrightness>),
    SetLocal(LcmBrightness),
    SetLocalHeadlight(Percent),
    SetLocalStatus(Percent),
}

fn arb_tracker_op() -> impl Strategy<Value = TrackerOp> {
    prop_oneof![
        prop::option::of(arb_brightness()).prop_map(TrackerOp::ObserveRemote),
        arb_brightness().prop_map(TrackerOp::SetLocal),
        arb_percent().prop_map(TrackerOp::SetLocalHeadlight),
        arb_percent().prop_map(TrackerOp::SetLocalStatus),
    ]
}

fn check_slew_and_bounds<const STEP: u8>(
    init: Headlight,
    ops: &[(Headlight, HeadlightMode)],
) -> Result<(), TestCaseError> {
    let mut fader = HeadlightFader::<STEP>::new(init);
    let mut shadow = HeadlightFader::<STEP>::new(init);
    for &(target, mode) in ops {
        let prev_cur = fader.current().signed_percent();
        fader.set_target(target);
        shadow.set_target(target);
        let out = fader.tick_mode(mode);
        let cur = fader.current().signed_percent();

        if mode == HeadlightMode::Active || mode == HeadlightMode::Dozing {
            let via_tick = shadow.tick(mode == HeadlightMode::Dozing);
            prop_assert_eq!(out, via_tick);
        } else {
            let _ = shadow.tick_mode(mode);
        }

        if mode != HeadlightMode::Off {
            let delta = prev_cur.abs_diff(cur);
            prop_assert!(delta <= STEP, "step={STEP} {prev_cur} -> {cur}");
            // Direction changes must visit Off before reversing sign.
            if prev_cur != 0 && cur != 0 {
                prop_assert_eq!(
                    prev_cur < 0,
                    cur < 0,
                    "skipped zero: {} -> {}",
                    prev_cur,
                    cur
                );
            }
        }

        if mode == HeadlightMode::ShuttingDown {
            prop_assert!(out.signed_percent().unsigned_abs() <= 100);
            if out.signed_percent() != 0 {
                let expected_neg = cur < 0;
                prop_assert_eq!(out.signed_percent() < 0, expected_neg);
            }
        } else {
            prop_assert!(out.signed_percent().unsigned_abs() <= cur.unsigned_abs());
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn scale_gain_endpoints_monotonic_and_error_bound(
        v1 in any::<u8>(),
        v2 in any::<u8>(),
        g1 in any::<u8>(),
        g2 in any::<u8>(),
    ) {
        let (vlo, vhi) = if v1 <= v2 { (v1, v2) } else { (v2, v1) };
        let (glo, ghi) = if g1 <= g2 { (g1, g2) } else { (g2, g1) };

        prop_assert_eq!(scale_gain(v1, 0), 0);
        prop_assert_eq!(scale_gain(0, g1), 0);
        prop_assert_eq!(scale_gain(v1, 255), v1);
        prop_assert!(scale_gain(v1, g1) <= v1);
        prop_assert!(scale_gain(vlo, g1) <= scale_gain(vhi, g1));
        prop_assert!(scale_gain(v1, glo) <= scale_gain(v1, ghi));

        let exact = (u32::from(v1) * u32::from(g1) + 127) / 255;
        let got = u32::from(scale_gain(v1, g1));
        prop_assert!(got.abs_diff(exact) <= 1, "val={v1} gain={g1} got={got} exact={exact}");
    }

    #[test]
    fn fader_slew_zero_crossing_and_mode_bounds(
        init in arb_headlight(),
        ops in prop::collection::vec((arb_headlight(), arb_mode()), 0..40),
    ) {
        check_slew_and_bounds::<1>(init, &ops)?;
        check_slew_and_bounds::<8>(init, &ops)?;
        check_slew_and_bounds::<15>(init, &ops)?;
        check_slew_and_bounds::<100>(init, &ops)?;
    }

    #[test]
    fn fader_active_converges_to_target_and_off_fades_to_zero(
        init in arb_headlight(),
        target in arb_headlight(),
    ) {
        let mut fader = HeadlightFader::<8>::new(init);
        fader.set_target(target);
        let mut last = init;
        for _ in 0..32 {
            last = fader.tick_mode(HeadlightMode::Active);
        }
        prop_assert_eq!(fader.current(), target);
        prop_assert_eq!(last, target);

        for _ in 0..26 {
            last = fader.tick_mode(HeadlightMode::Off);
        }
        prop_assert_eq!(last, Headlight::OFF);
        prop_assert_eq!(fader.current(), Headlight::OFF);
    }

    #[test]
    fn brightness_tracker_matches_independent_model(
        ops in prop::collection::vec(arb_tracker_op(), 0..40),
        saved in arb_percent(),
        safe in any::<bool>(),
    ) {
        let mut tracker = BrightnessTracker::new();
        let mut base: [Option<Percent>; 3] = [None; 3];
        let mut active: [Option<Percent>; 3] = [None; 3];

        let observe = |b: &mut [Option<Percent>; 3], a: &mut [Option<Percent>; 3], vals: [Percent; 3]| {
            for i in 0..3 {
                match b[i] {
                    None => b[i] = Some(vals[i]),
                    Some(prev) if prev != vals[i] => {
                        b[i] = Some(vals[i]);
                        a[i] = Some(vals[i]);
                    }
                    Some(_) => {}
                }
            }
        };

        for op in ops {
            let observed = match op {
                TrackerOp::ObserveRemote(remote) => {
                    if let Some(v) = remote {
                        observe(&mut base, &mut active, [v.riding(), v.idle(), v.status()]);
                    }
                    tracker.observe_remote(remote)
                }
                TrackerOp::SetLocal(v) => {
                    active = [Some(v.riding()), Some(v.idle()), Some(v.status())];
                    tracker.set_local(v);
                    tracker.brightness()
                }
                TrackerOp::SetLocalHeadlight(p) => {
                    active[CH_RIDING] = Some(p);
                    active[CH_IDLE] = Some(p);
                    tracker.set_local_headlight(p);
                    tracker.brightness()
                }
                TrackerOp::SetLocalStatus(p) => {
                    active[CH_STATUS] = Some(p);
                    tracker.set_local_status(p);
                    tracker.brightness()
                }
            };

            let expected_base = match (base[0], base[1], base[2]) {
                (Some(r), Some(i), Some(s)) => Some(LcmBrightness::new(r, i, s)),
                _ => None,
            };
            let expected_eff = if active.iter().all(Option::is_none) {
                None
            } else {
                match (
                    active[0].or(base[0]),
                    active[1].or(base[1]),
                    active[2].or(base[2]),
                ) {
                    (Some(r), Some(i), Some(s)) => Some(LcmBrightness::new(r, i, s)),
                    _ => None,
                }
            };
            let expected_hl = active[usize::from(safe)].unwrap_or(saved);
            let expected_st = active[CH_STATUS].unwrap_or(saved);

            prop_assert_eq!(tracker.baseline(), expected_base);
            prop_assert_eq!(observed, expected_eff);
            prop_assert_eq!(tracker.brightness(), expected_eff);
            prop_assert_eq!(tracker.effective_headlight(saved, safe), expected_hl);
            prop_assert_eq!(tracker.effective_status(saved), expected_st);
        }
    }
}
