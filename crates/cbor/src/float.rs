//! IEEE 754 half precision: the shortest float CBOR writes, without a crate for it.

/// The value of half-precision `h`.
pub(crate) fn f16_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let mant = f64::from(h & 0x3ff);
    match exp {
        0 => sign * mant * 2f64.powi(-24),
        31 if mant == 0.0 => sign * f64::INFINITY,
        31 => f64::NAN,
        _ => sign * (1.0 + mant / 1024.0) * 2f64.powi(exp - 15),
    }
}

/// `v` as half precision when that holds it exactly (the same bits back), else `None`. NaN
/// is never asked: the encoder refuses it first.
pub(crate) fn f16_exact(v: f64) -> Option<u16> {
    let bits = v.to_bits();
    let sign = ((bits >> 48) & 0x8000) as u16;
    let a = v.abs();
    let h = if a == 0.0 {
        sign
    } else if a.is_infinite() {
        sign | 0x7c00
    } else if a >= 2f64.powi(-14) {
        // Normal: exponent -14..=15, 10 bits of mantissa, the f64's other 42 bits zero.
        let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
        if !(-14..=15).contains(&exp) || bits & ((1 << 42) - 1) != 0 {
            return None;
        }
        let mant = ((bits >> 42) & 0x3ff) as u16;
        sign | (((exp + 15) as u16) << 10) | mant
    } else {
        // Subnormal: a whole number of 2^-24 below 1024 of them.
        let units = a * 2f64.powi(24);
        if units.fract() != 0.0 || units >= 1024.0 {
            return None;
        }
        sign | units as u16
    };
    (f16_to_f64(h).to_bits() == bits).then_some(h)
}

#[cfg(test)]
mod tests {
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
}
