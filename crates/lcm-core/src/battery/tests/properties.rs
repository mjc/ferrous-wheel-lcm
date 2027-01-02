use super::*;
use crate::strategies::arb_percent;
use proptest::prelude::*;

fn expected_alert(pct: u8) -> BatteryAlert {
    if pct <= 5 {
        BatteryAlert::Critical
    } else if pct < LOW_BATTERY_ALERT_PERCENT {
        BatteryAlert::Low
    } else {
        BatteryAlert::Normal
    }
}

proptest! {
    #[test]
    fn battery_soc_matches_alert_and_full_thresholds(pct in arb_percent()) {
        let mut soc = BatterySoc::UNKNOWN;
        soc.observe(pct);
        prop_assert_eq!(soc.percent(), Some(pct));
        prop_assert_eq!(soc.is_full(), pct.get() >= 99);
        prop_assert_eq!(soc.alert(), expected_alert(pct.get()));
    }
}
