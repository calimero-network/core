//! Half precision against every one of its 65,536 bit patterns.

use super::*;

/// Every half-precision value but NaN reads back to the same half bits.
#[test]
fn every_half_round_trips() {
    for h in 0..=u16::MAX {
        let v = f16_to_f64(h);
        if v.is_nan() {
            continue;
        }
        assert_eq!(f16_exact(v), Some(h), "{h:#06x} = {v}");
    }
}

/// A value between halves, past their range, or below their smallest step is not one.
#[test]
fn a_value_halves_cannot_hold_is_refused() {
    for v in [
        0.1,
        1.0 + 2f64.powi(-11),
        65520.0,
        1e10,
        2f64.powi(-25),
        -1e-30,
    ] {
        assert_eq!(f16_exact(v), None, "{v}");
    }
}
