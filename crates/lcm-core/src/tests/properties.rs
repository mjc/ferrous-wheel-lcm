use super::*;
use crate::strategies::arb_board;
use proptest::prelude::*;

fn series_of(board: Board) -> u32 {
    match board {
        Board::PintV | Board::Xrv => 15,
        Board::Gtv => 18,
        Board::AdvP42a | Board::AdvDg40 | Board::Adv2 => 20,
        Board::Atom => 22,
    }
}

proptest! {
    #[test]
    fn battery_curve_matches_board_and_is_monotonic(
        board in arb_board(),
        dv1 in any::<u16>(),
        dv2 in any::<u16>(),
    ) {
        let (lo, hi) = if dv1 <= dv2 { (dv1, dv2) } else { (dv2, dv1) };
        let curve = board.battery_curve();

        let pct_lo = board.battery(lo);
        let pct_hi = board.battery(hi);
        prop_assert_eq!(pct_lo, curve.percent(lo));
        prop_assert_eq!(pct_hi, curve.percent(hi));
        prop_assert!(pct_lo <= pct_hi);
        prop_assert!(pct_hi <= 100);

        let mv_lo = board.cell_mv(lo);
        let mv_hi = board.cell_mv(hi);
        prop_assert_eq!(mv_lo, curve.cell_mv(lo));
        prop_assert_eq!(mv_hi, curve.cell_mv(hi));
        prop_assert!(mv_lo <= mv_hi);
    }

    #[test]
    fn cell_mv_exactness_and_overvoltage_saturation(
        board in arb_board(),
        dv in any::<u16>(),
    ) {
        let series = series_of(board);
        let exact_mv = u32::from(dv) * 100 / series;
        let got_mv = board.cell_mv(dv);

        if matches!(board, Board::AdvP42a | Board::AdvDg40 | Board::Adv2 | Board::Atom)
            || dv <= 1000
        {
            prop_assert_eq!(got_mv, exact_mv);
        } else {
            // 15S/18S docs guarantee staying strictly above 4200 mV above 100.0 V.
            prop_assert!(got_mv > 4200, "{board:?} dv={dv} got_mv={got_mv}");
            prop_assert_eq!(board.battery(dv), 100);
        }
    }
}
