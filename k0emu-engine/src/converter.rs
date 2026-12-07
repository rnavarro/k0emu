//! k0board's `CycleConverter` (k0board/devices/clock.py at the freeze point,
//! 4568914): CPU cycles to another clock's clocks, carrying the remainder so
//! the total over any run is the floor of the exact sum.  The ratio (the other
//! clock's clocks per CPU cycle) is an input on every call, as the Python
//! model re-reads it on every call.

use crate::rational::{floor_div, Ratio, Remainder};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleConverter {
    /// `false`: the model was built without a clock (ratio None, 1:1).
    pub has_ratio: bool,
    pub remainder: Remainder,
}

impl CycleConverter {
    pub fn new(has_ratio: bool) -> Self {
        CycleConverter { has_ratio, remainder: Remainder::Int(0) }
    }

    pub fn reset(&mut self) {
        self.remainder = Remainder::Int(0);
    }

    /// `convert(cycles)` for an int `cycles`.  `ratio` is ignored when the
    /// converter has none.
    pub fn convert(&mut self, cycles: i128, ratio: Ratio) -> i128 {
        if !self.has_ratio {
            return cycles;
        }
        let q = ratio.den;
        if q == 1 {
            return cycles * ratio.num;
        }
        let a = self.remainder.num();
        let b = self.remainder.den();
        let den = b * q;
        let num = a * q + cycles * ratio.num * b;
        let whole = floor_div(num, den);
        self.remainder = Remainder::Frac(Ratio::new(num - whole * den, den));
        whole
    }

    /// `cycles_for(clocks)` for an int `clocks`: the fewest CPU cycles (at
    /// least 1) whose conversion yields `clocks` whole clocks or more.
    pub fn cycles_for(&self, clocks: i128, ratio: Ratio) -> i128 {
        if clocks <= 0 {
            return 1;
        }
        if !self.has_ratio {
            return clocks.max(1);
        }
        let p = ratio.num;
        let q = ratio.den;
        let n = if q == 1 {
            -floor_div(-clocks, p)
        } else {
            let a = self.remainder.num();
            let b = self.remainder.den();
            -floor_div(-(clocks * b - a) * q, b * p)
        };
        if n > 1 {
            n
        } else {
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn whole_ratio_leaves_the_remainder_an_int() {
        let mut c = CycleConverter::new(true);
        assert_eq!(c.convert(5, Ratio::int(2)), 10);
        assert_eq!(c.remainder, Remainder::Int(0));
    }
    #[test]
    fn fractional_ratio_carries_a_fraction() {
        let mut c = CycleConverter::new(true);
        let half = Ratio::new(1, 2);
        assert_eq!(c.convert(3, half), 1);
        assert_eq!(c.remainder, Remainder::Frac(Ratio::new(1, 2)));
        assert_eq!(c.convert(1, half), 1);
        // a whole Fraction stays a Fraction, as in Python
        assert_eq!(c.remainder, Remainder::Frac(Ratio::new(0, 1)));
        assert_eq!(c.cycles_for(3, half), 6);
    }
}
