//! Exact rationals, normalised like Python's `fractions.Fraction`, and a
//! remainder that remembers whether the Python model holds an `int` or a
//! `Fraction` (state_fields must return the model's exact type).

/// a/b with b > 0 and gcd(|a|, b) == 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ratio {
    pub num: i128,
    pub den: i128,
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

impl Ratio {
    /// Normalised a/b; panics on b == 0 (caught at the FFI boundary).
    pub fn new(num: i128, den: i128) -> Ratio {
        assert!(den != 0, "zero denominator");
        let (mut n, mut d) = (num, den);
        if d < 0 {
            n = -n;
            d = -d;
        }
        let g = gcd(n, d);
        if g > 1 {
            n /= g;
            d /= g;
        }
        Ratio { num: n, den: d }
    }

    pub fn int(v: i128) -> Ratio {
        Ratio { num: v, den: 1 }
    }
}

/// A value the Python model keeps as an `int` until arithmetic with a
/// `Fraction` turns it into one (and keeps it a `Fraction` even when whole).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remainder {
    Int(i128),
    Frac(Ratio),
}

impl Remainder {
    pub fn num(&self) -> i128 {
        match self {
            Remainder::Int(v) => *v,
            Remainder::Frac(r) => r.num,
        }
    }
    pub fn den(&self) -> i128 {
        match self {
            Remainder::Int(_) => 1,
            Remainder::Frac(r) => r.den,
        }
    }
}

/// Python's floor division for i128 (rounds toward negative infinity).
pub fn floor_div(a: i128, b: i128) -> i128 {
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalises_like_fraction() {
        assert_eq!(Ratio::new(6, 4), Ratio { num: 3, den: 2 });
        assert_eq!(Ratio::new(-6, -4), Ratio { num: 3, den: 2 });
        assert_eq!(Ratio::new(0, 7), Ratio { num: 0, den: 1 });
        assert_eq!(Ratio::new(3, -9), Ratio { num: -1, den: 3 });
    }
    #[test]
    fn floor_div_matches_python() {
        assert_eq!(floor_div(7, 2), 3);
        assert_eq!(floor_div(-7, 2), -4);
        assert_eq!(floor_div(7, -2), -4);
        assert_eq!(floor_div(-8, 2), -4);
    }
}
