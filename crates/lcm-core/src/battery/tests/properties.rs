use super::*;
use crate::strategies::{arb_board, arb_percent};
use proptest::prelude::*;

fn arb_dv() -> impl Strategy<Value = Decivolts> {
    (1u16..=i16::MAX as u16).prop_map(|v| Decivolts::try_new(v).expect("valid dv"))
}

fn expected_alert(pct: u8) -> BatteryAlert {
    if pct <= 5 {
        BatteryAlert::Critical
    } else if pct <= 20 {
        BatteryAlert::Low
    } else {
        BatteryAlert::Normal
    }
}

fn expected_compensated(board: Board, dv: Decivolts, raw_ca: i32) -> u16 {
    let r = i64::from(pack_resistance(board).as_milliohms());
    let clamped = i64::from(raw_ca).clamp(
        -i64::from(MAX_SAG_CURRENT_CA),
        i64::from(MAX_SAG_CURRENT_CA),
    );
    // Independent signed I*R drop in decivolts: voltage_drop_floor floors the magnitude.
    let drop_dv = (clamped * r) / 10_000;
    let sum = i64::from(dv.get()) + drop_dv;
    sum.clamp(0, i64::from(i16::MAX)) as u16
}

fn arb_current_ca() -> impl Strategy<Value = i32> {
    prop_oneof![
        4 => -25_000i32..=25_000,
        1 => any::<i32>(),
        1 => prop_oneof![
            Just(i32::MIN),
            Just(-20_001),
            Just(-20_000),
            Just(-1),
            Just(0),
            Just(1),
            Just(20_000),
            Just(20_001),
            Just(i32::MAX),
        ],
    ]
}

proptest! {
    #[test]
    fn battery_soc_matches_alert_and_full_thresholds(pct in arb_percent()) {
        let mut soc = BatterySoc::UNKNOWN;
        soc.observe(pct);
        prop_assert_eq!(soc, BatterySoc::from_percent(pct));
        prop_assert!(soc.is_known());
        prop_assert_eq!(soc.percent(), Some(pct));
        prop_assert_eq!(soc.is_full(), pct.get() >= 99);
        prop_assert_eq!(soc.alert(), expected_alert(pct.get()));
    }

    #[test]
    fn sag_compensation_matches_ir_drop_with_clamping(
        board in arb_board(),
        decivolts in arb_dv(),
        raw_ca in arb_current_ca(),
    ) {
        let mut est = BatteryEstimator::default();
        let out = est.update(board, decivolts, ca(raw_ca));
        prop_assert_eq!(out.filtered_dv, expected_compensated(board, decivolts, raw_ca));
        prop_assert_eq!(out.percent.get(), board.battery(out.filtered_dv));
        prop_assert_eq!(out.alert, expected_alert(out.percent.get()));
    }

    #[test]
    fn ema_step_is_bounded_symmetric_and_strictly_converges(
        current in any::<u16>(),
        target in any::<u16>(),
    ) {
        let next = ema_step(current, target);
        let lo = current.min(target);
        let hi = current.max(target);
        prop_assert!((lo..=hi).contains(&next));

        if current == target {
            prop_assert_eq!(next, target);
        } else {
            prop_assert!(next.abs_diff(target) < current.abs_diff(target));
        }

        // Symmetry: stepping from mirrored endpoints moves by identical magnitude.
        let delta_fwd = next.abs_diff(current);
        let mirrored = ema_step(u16::MAX - current, u16::MAX - target);
        let delta_rev = mirrored.abs_diff(u16::MAX - current);
        prop_assert_eq!(delta_fwd, delta_rev);
    }

    #[test]
    fn estimator_sequence_preserves_filter_across_vesc_fallback(
        board in arb_board(),
        steps in prop::collection::vec((arb_dv(), any::<i32>(), prop::option::of(arb_percent())), 1..40),
    ) {
        let mut with_vesc = BatteryEstimator::default();
        let mut curve_only = BatteryEstimator::default();

        for (decivolts, raw_ca, vesc_pct) in steps {
            let est = with_vesc.update_with_fallback(board, decivolts, ca(raw_ca), vesc_pct);
            let ref_est = curve_only.update(board, decivolts, ca(raw_ca));
            prop_assert_eq!(est.filtered_dv, ref_est.filtered_dv);
            match vesc_pct {
                Some(p) => {
                    prop_assert_eq!(est.percent, p);
                    prop_assert_eq!(est.alert, expected_alert(p.get()));
                }
                None => {
                    prop_assert_eq!(est.percent, ref_est.percent);
                    prop_assert_eq!(est.alert, ref_est.alert);
                }
            }
        }
    }

    #[test]
    fn estimator_converges_monotonically_to_constant_target(
        board in arb_board(),
        init_dv in arb_dv(),
        target_dv in arb_dv(),
        raw_ca in -25_000i32..=25_000,
    ) {
        let mut e = BatteryEstimator::default();
        let start = e.update(board, init_dv, CentiampCurrent::ZERO).filtered_dv;
        let goal = expected_compensated(board, target_dv, raw_ca);
        let mut prev = start;
        let mut converged = false;
        for _ in 0..48 {
            let cur = e.update(board, target_dv, ca(raw_ca)).filtered_dv;
            if goal >= start {
                prop_assert!(cur >= prev && cur <= goal);
            } else {
                prop_assert!(cur <= prev && cur >= goal);
            }
            prev = cur;
            if cur == goal {
                converged = true;
                break;
            }
        }
        prop_assert!(converged, "did not converge from {start} to {goal} (last={prev})");
    }
}
