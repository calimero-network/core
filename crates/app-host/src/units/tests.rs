use calimero_app_wit::{MAX_USAGE_UNITS, MAX_USAGE_UNIT_BYTES};

use super::*;

#[test]
fn unit_names_are_lowercase_ascii_of_the_set_within_128_bytes() {
    for ok in [
        "tokens_in:gpt-4o",
        "a",
        "x/y.z-1",
        &"a".repeat(MAX_USAGE_UNIT_BYTES),
    ] {
        assert!(is_unit(ok), "{ok}");
    }
    let long = "a".repeat(MAX_USAGE_UNIT_BYTES + 1);
    for bad in [
        "", "Tokens", "a b", "a\"b", "a\nb", "é", "a{b}", "a,b", "a=b", &long,
    ] {
        assert!(!is_unit(bad), "{bad:?}");
    }
}

#[test]
fn a_meter_sums_per_unit_and_refuses_a_33rd_unit_but_not_a_known_one() {
    let m = UnitMeter::default();
    for i in 0..MAX_USAGE_UNITS {
        m.add(&format!("u{i}"), 1).unwrap();
    }
    assert_eq!(m.add("one-more", 1), Err(USAGE_TOO_MANY_UNITS));
    m.add("u0", u64::MAX).unwrap();
    m.clone().add("u1", 2).unwrap();
    let totals = m.totals();
    assert_eq!(totals.len(), MAX_USAGE_UNITS);
    assert_eq!((totals["u0"], totals["u1"]), (u64::MAX, 3));
    assert!(!totals.contains_key("one-more"));
    assert_eq!(m.add("BAD", 1), Err(USAGE_BAD_UNIT));
}

#[test]
fn a_meter_it_also_counts_into_takes_what_it_accepts_and_counts_past_its_bound_as_other() {
    let app = UnitMeter::default();
    let attached = UnitMeter::default();
    let run = app.also_into(vec![attached.clone()]);
    for i in 0..MAX_USAGE_UNITS {
        run.add(&format!("u{i}"), 1).unwrap();
    }
    assert_eq!(run.add("BAD", 5), Err(USAGE_BAD_UNIT));
    assert_eq!(run.add("refused", 5), Err(USAGE_TOO_MANY_UNITS));
    assert_eq!(
        app.totals(),
        attached.totals(),
        "a refused report counts nowhere"
    );

    let other_app = UnitMeter::default().also_into(vec![attached.clone()]);
    other_app.add("new-1", 2).unwrap();
    other_app.add("new-2", 3).unwrap();
    other_app.add("u0", 4).unwrap();
    let totals = attached.totals();
    assert_eq!(totals.len(), MAX_USAGE_UNITS + 1);
    assert_eq!((totals[USAGE_OTHER_UNIT], totals["u0"]), (5, 5));
    assert_eq!(app.totals()["u0"], 1, "the app's own meter is its own");
}
