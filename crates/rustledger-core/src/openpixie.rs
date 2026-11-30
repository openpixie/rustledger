//! openpixie fork only (`OPENPIXIE.md`): Beancount's numbers.
//!
//! rledger computes a few numbers of a booked ledger otherwise than Beancount,
//! on purpose (an `@@` total weighed at the total as written, #2031; a
//! compound cost weighed from what was written, #1943; a quotient with the 29
//! digits `rust_decimal` holds). `rledger dump` writes the ledger JSON format
//! of openpixie/bookkeeper (`docs/ledger-json.md`), whose numbers are
//! Beancount's: General Decimal Arithmetic at precision 28, half even, each
//! operation rounded, in Beancount's order of operations.
//!
//! [`set_beancount_mode`] switches the engine to that arithmetic for the
//! whole process. Only `rledger dump` turns it on, before it loads; every
//! other command computes as upstream does. The places that read the switch
//! are the lines marked `openpixie (OPENPIXIE.md)` in the booking crate.

use std::sync::atomic::{AtomicBool, Ordering};

use bigdecimal::num_bigint::BigUint;
use rust_decimal::Decimal;

static BEANCOUNT_MODE: AtomicBool = AtomicBool::new(false);

/// Compute as Beancount does from now on, in this process (`on`), or as
/// upstream rledger does.
pub fn set_beancount_mode(on: bool) {
    BEANCOUNT_MODE.store(on, Ordering::Relaxed);
}

/// Whether the engine computes as Beancount does ([`set_beancount_mode`]).
#[must_use]
pub fn beancount_mode() -> bool {
    BEANCOUNT_MODE.load(Ordering::Relaxed)
}

/// The precision of Python's default `decimal` context.
const PRECISION: usize = 28;

/// A finite decimal as General Decimal Arithmetic holds it.
struct Num {
    negative: bool,
    coefficient: BigUint,
    exponent: i64,
}

impl Num {
    fn of(value: Decimal) -> Self {
        Self {
            negative: value.is_sign_negative(),
            coefficient: BigUint::from(value.mantissa().unsigned_abs()),
            exponent: -i64::from(value.scale()),
        }
    }

    /// Round to [`PRECISION`] significant digits, half even.
    fn rounded(mut self) -> Self {
        let digits = self.coefficient.to_string().len();
        if digits <= PRECISION {
            return self;
        }
        let drop = u32::try_from(digits - PRECISION).unwrap_or(u32::MAX);
        let divisor = BigUint::from(10u32).pow(drop);
        let mut quotient = &self.coefficient / &divisor;
        let twice_rest = (&self.coefficient % &divisor) * 2u32;
        let odd = (&quotient % 2u32) == BigUint::from(1u32);
        if twice_rest > divisor || (twice_rest == divisor && odd) {
            quotient += 1u32;
        }
        self.exponent += i64::from(drop);
        self.coefficient = quotient;
        // A carry to 10^28 has 29 digits: one more step.
        if self.coefficient.to_string().len() > PRECISION {
            self.coefficient /= 10u32;
            self.exponent += 1;
        }
        self
    }

    /// The `Decimal` with this value and these digits; `None` when no
    /// `Decimal` holds the value. An exponent above 0 is written at scale 0
    /// (the same plain-notation text); one below -28 is rounded once more, to
    /// 28 places, half even.
    fn decimal(self) -> Option<Decimal> {
        let Self {
            negative,
            mut coefficient,
            mut exponent,
        } = self;
        if exponent > 0 {
            coefficient *= BigUint::from(10u32).pow(u32::try_from(exponent).ok()?);
            exponent = 0;
        }
        if exponent < -28 {
            let drop = u32::try_from(-28 - exponent).ok()?;
            let divisor = BigUint::from(10u32).pow(drop);
            let mut quotient = &coefficient / &divisor;
            let twice_rest = (&coefficient % &divisor) * 2u32;
            let odd = (&quotient % 2u32) == BigUint::from(1u32);
            if twice_rest > divisor || (twice_rest == divisor && odd) {
                quotient += 1u32;
            }
            coefficient = quotient;
            exponent = -28;
        }
        let magnitude = i128::try_from(&coefficient).ok()?;
        let scale = u32::try_from(-exponent).ok()?;
        let value =
            Decimal::try_from_i128_with_scale(if negative { -magnitude } else { magnitude }, scale)
                .ok()?;
        Some(value)
    }
}

/// Whether `value` has at most 28 significant digits.
const fn fits(value: Decimal) -> bool {
    value.mantissa().unsigned_abs() < 10_000_000_000_000_000_000_000_000_000
}

/// `a × b` as Python's `decimal` computes it.
#[must_use]
pub fn mul(a: Decimal, b: Decimal) -> Option<Decimal> {
    // Exact in `rust_decimal`, at the ideal exponent, within 28 digits: the
    // same result, without the big integers.
    if let Some(r) = a.checked_mul(b)
        && r.scale() == a.scale() + b.scale()
        && fits(r)
    {
        return Some(r);
    }
    let (a, b) = (Num::of(a), Num::of(b));
    Num {
        negative: a.negative != b.negative,
        coefficient: a.coefficient * b.coefficient,
        exponent: a.exponent + b.exponent,
    }
    .rounded()
    .decimal()
}

/// `a + b` as Python's `decimal` computes it.
#[must_use]
pub fn add(a: Decimal, b: Decimal) -> Option<Decimal> {
    if let Some(r) = a.checked_add(b)
        && r.scale() == a.scale().max(b.scale())
        && fits(r)
    {
        return Some(r);
    }
    let (a, b) = (Num::of(a), Num::of(b));
    let exponent = a.exponent.min(b.exponent);
    let scale = |n: &Num| {
        &n.coefficient * BigUint::from(10u32).pow(u32::try_from(n.exponent - exponent).unwrap_or(0))
    };
    let (x, y) = (scale(&a), scale(&b));
    let (negative, coefficient) = if a.negative == b.negative {
        (a.negative, x + y)
    } else if x >= y {
        (a.negative, x - y)
    } else {
        (b.negative, y - x)
    };
    // An exact zero sum of operands of opposite signs is +0 (half even).
    let negative = negative && coefficient != BigUint::ZERO;
    Num {
        negative,
        coefficient,
        exponent,
    }
    .rounded()
    .decimal()
}

/// `a - b` as Python's `decimal` computes it.
#[must_use]
pub fn sub(a: Decimal, b: Decimal) -> Option<Decimal> {
    add(a, -b)
}

/// The weight of `units` held at the cost `number`, as Beancount weighs a
/// booked posting: the per-unit cost (a total divided by `|units|` first)
/// times the units. `None` when it cannot be computed this way.
#[must_use]
pub fn cost_weight(units: Decimal, number: &crate::CostNumber) -> Option<Decimal> {
    use crate::CostNumber;
    let per_unit = match *number {
        CostNumber::PerUnit { value } => value,
        CostNumber::PerUnitFromTotal(booked) => booked.per_unit,
        CostNumber::Total { value } => crate::py_div(value, units.abs())?,
        CostNumber::Compound { per_unit, total } => {
            crate::py_compound_per_unit(per_unit, total, units)?
        }
    };
    mul(per_unit, units)
}

/// The weight of `units` at the price `number` (per unit, or the total of
/// `@@`), as Beancount weighs it: the per-unit price (a total divided by
/// `|units|` at parse time, `0` for zero units) times the units.
#[must_use]
pub fn price_weight(units: Decimal, number: Decimal, kind: crate::PriceKind) -> Option<Decimal> {
    let per_unit = match kind {
        crate::PriceKind::Unit => number,
        crate::PriceKind::Total if units.is_zero() => Decimal::ZERO,
        crate::PriceKind::Total => crate::py_div(number, units.abs())?,
    };
    mul(per_unit, units)
}

/// Leave the lot of a posting whose units booking solved without a date.
///
/// Beancount dates an augmentation with the transaction's date only
/// when the units are written (`booking_full.book_reductions` skips a posting
/// whose units are missing). `written` is the transaction as written,
/// `booked` the one booking made of it; a posting is found by its place.
pub fn undate_solved_lots(written: &crate::Transaction, booked: &mut crate::Transaction) {
    if !beancount_mode() {
        return;
    }
    for posting in &written.postings {
        let solved = posting
            .value
            .cost
            .as_ref()
            .is_some_and(|c| c.date.is_none())
            && !matches!(
                posting.value.units,
                Some(crate::IncompleteAmount::Complete(_))
            );
        if !solved || posting.file_id == crate::SYNTHESIZED_FILE_ID {
            continue;
        }
        for target in booked
            .postings
            .iter_mut()
            .filter(|b| b.file_id == posting.file_id && b.span == posting.span)
        {
            if target.value.booking != crate::BookingDecision::Reduce
                && let Some(cost) = target.value.cost.as_mut()
            {
                cost.date = None;
            }
        }
    }
}

/// Put the postings of a booked transaction in Beancount's order, in
/// Beancount mode ([`beancount_mode`]); else leave them.
///
/// Beancount books a transaction one currency group at a time (the currency
/// a posting weighs in: its cost's, else its price's, else its units') and
/// writes the groups' postings one group after the other, the groups in the
/// order of their first posting (`booking_full.categorize_by_currency`). A
/// posting booking split in several (a reduction of several lots, an elided
/// posting that absorbs several currencies) keeps the place of the posting it
/// came from.
pub fn beancount_posting_order(txn: &mut crate::Transaction) {
    if !beancount_mode() || txn.postings.len() < 3 {
        return;
    }
    let weight_currency = |p: &crate::Posting| -> Option<crate::Currency> {
        if let Some(cost) = p.cost.as_deref() {
            return cost.currency.clone();
        }
        if let Some(price) = p.price.as_deref() {
            return match price.amount.as_ref()? {
                crate::IncompleteAmount::Complete(a) => Some(a.currency.clone()),
                crate::IncompleteAmount::CurrencyOnly(c) => Some(c.clone()),
                crate::IncompleteAmount::NumberOnly(_) => None,
            };
        }
        match p.units.as_ref()? {
            crate::IncompleteAmount::Complete(a) => Some(a.currency.clone()),
            crate::IncompleteAmount::CurrencyOnly(c) => Some(c.clone()),
            crate::IncompleteAmount::NumberOnly(_) => None,
        }
    };
    // The place of each posting: the first posting with its source place.
    let places: Vec<usize> = (0..txn.postings.len())
        .map(|i| {
            let p = &txn.postings[i];
            if p.file_id == crate::SYNTHESIZED_FILE_ID {
                return i;
            }
            txn.postings[..i]
                .iter()
                .position(|q| q.file_id == p.file_id && q.span == p.span)
                .unwrap_or(i)
        })
        .collect();
    let currencies: Vec<Option<crate::Currency>> = txn
        .postings
        .iter()
        .map(|p| weight_currency(&p.value))
        .collect();
    let group_of = |i: usize| -> usize {
        (0..txn.postings.len())
            .filter(|&j| currencies[j] == currencies[i])
            .map(|j| places[j])
            .min()
            .unwrap_or(places[i])
    };
    let mut keys: Vec<(usize, usize, usize)> = (0..txn.postings.len())
        .map(|i| (group_of(i), places[i], i))
        .collect();
    if keys.windows(2).all(|w| w[0] <= w[1]) {
        return;
    }
    keys.sort_unstable();
    let mut old: Vec<Option<crate::Spanned<crate::Posting>>> = std::mem::take(&mut txn.postings)
        .into_iter()
        .map(Some)
        .collect();
    txn.postings = keys
        .into_iter()
        .filter_map(|(_, _, i)| old[i].take())
        .collect();
}

/// `return value` (or `return Some($map(value))`) when `$value` is `Some(value)`.
///
/// The one-line form of the hooks in upstream files, which `rustfmt` keeps on
/// one line with its `openpixie (OPENPIXIE.md)` mark.
#[macro_export]
macro_rules! openpixie_return {
    ($value:expr) => {
        if let Some(value) = $value {
            return value;
        }
    };
    ($value:expr; $map:expr) => {
        if let Some(value) = $value {
            return Some($map(value));
        }
    };
}

/// In Beancount mode, the weight [`cost_weight`] gives; else `None`.
#[must_use]
pub fn mode_cost_weight(units: Decimal, number: &crate::CostNumber) -> Option<Decimal> {
    beancount_mode()
        .then(|| cost_weight(units, number))
        .flatten()
}

/// In Beancount mode, the weight [`price_weight`] gives; else `None`.
#[must_use]
pub fn mode_price_weight(
    units: Decimal,
    number: Decimal,
    kind: crate::PriceKind,
) -> Option<Decimal> {
    beancount_mode()
        .then(|| price_weight(units, number, kind))
        .flatten()
}

/// In Beancount mode, `a + b` as [`add`] gives it; else `None`.
#[must_use]
pub fn mode_add(a: Decimal, b: Decimal) -> Option<Decimal> {
    beancount_mode().then(|| add(a, b)).flatten()
}

/// The weight of a priced posting in a residual: in Beancount mode the one
/// [`price_weight`] gives, else (or when it cannot be computed) `upstream`.
#[must_use]
pub fn price_term(
    units: Decimal,
    price: &crate::Amount,
    kind: crate::PriceKind,
    upstream: Decimal,
) -> Decimal {
    mode_price_weight(units, price.number, kind).unwrap_or(upstream)
}

/// Add `term` to the running `total` as Beancount adds, in Beancount mode:
/// the sum goes into `total` and what is left to add is zero. Else, or when
/// the sum cannot be held, `total` is left and `term` is returned.
pub fn fold(total: &mut Decimal, term: Decimal) -> Decimal {
    match mode_add(*total, term) {
        Some(sum) => {
            *total = sum;
            Decimal::ZERO
        }
        None => term,
    }
}

/// A quotient as Beancount divides, in Beancount mode (`py_div`); else, or
/// when that fails, `upstream`.
#[must_use]
pub fn quotient(a: Decimal, b: Decimal, upstream: Decimal) -> Decimal {
    if beancount_mode() {
        crate::py_div(a, b).unwrap_or(upstream)
    } else {
        upstream
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(text: &str) -> Decimal {
        Decimal::from_str(text).unwrap()
    }

    #[test]
    fn products_round_to_28_digits() {
        let per_unit = d("4.833333333333333333333333333");
        assert_eq!(
            mul(per_unit, d("3")).unwrap().to_string(),
            "14.50000000000000000000000000"
        );
        assert_eq!(
            mul(d("3.333333333333333333333333333"), d("3"))
                .unwrap()
                .to_string(),
            "9.999999999999999999999999999"
        );
        assert_eq!(mul(d("1.50"), d("2.0")).unwrap().to_string(), "3.000");
    }

    #[test]
    fn sums_keep_the_smaller_exponent() {
        assert_eq!(add(d("0.00"), d("1")).unwrap().to_string(), "1.00");
        assert_eq!(
            add(d("-10"), d("9.999999999999999999999999999"))
                .unwrap()
                .to_string(),
            "-0.000000000000000000000000001"
        );
        assert_eq!(sub(d("5.00"), d("5.00")).unwrap().to_string(), "0.00");
        assert_eq!(
            add(d("1000000"), d("0.0000000000000000000000001"))
                .unwrap()
                .to_string(),
            "1000000.000000000000000000000"
        );
    }
}
