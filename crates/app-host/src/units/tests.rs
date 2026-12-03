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
