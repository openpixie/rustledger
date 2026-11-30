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
//! Beancount mode switches the engine to that arithmetic, and to Beancount's
//! load order and posting order, for one load: a caller sets
//! `LoadOptions::beancount_mode` (`rustledger_loader`), and the loader holds a
//! [`scope`] for the time of the load, on the thread that loads and on the
//! threads it parses on. There is no process-wide state: a load without the
//! option, on any thread, computes as upstream does. The places that read the
//! mode are the lines marked `openpixie (OPENPIXIE.md)` in upstream files.

use std::cell::Cell;

use bigdecimal::num_bigint::BigUint;
use rust_decimal::Decimal;

thread_local! {
    static BEANCOUNT_MODE: Cell<bool> = const { Cell::new(false) };
}

/// Beancount mode on this thread while the guard lives, set to `on`; the
/// mode before it comes back when the guard is dropped.
#[must_use = "the mode lasts as long as the guard"]
pub fn scope(on: bool) -> Scope {
    Scope(BEANCOUNT_MODE.with(|mode| mode.replace(on)))
}

/// The guard of [`scope`].
#[derive(Debug)]
pub struct Scope(bool);

impl Drop for Scope {
    fn drop(&mut self) {
        BEANCOUNT_MODE.with(|mode| mode.set(self.0));
    }
}

/// Whether the engine computes as Beancount does on this thread ([`scope`]).
#[must_use]
pub fn beancount_mode() -> bool {
    BEANCOUNT_MODE.with(Cell::get)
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

/// A copy of the transaction as written, for [`beancount_posting_order`], in
/// Beancount mode; else `None`.
#[must_use]
pub fn written(txn: &crate::Transaction) -> Option<crate::Transaction> {
    beancount_mode().then(|| txn.clone())
}

/// The currency group of a posting: its cost's currency, else its price's,
/// else its units' (`booking_full.get_bucket_currency`). `None` when the
/// currency is not written.
fn bucket_currency(p: &crate::Posting) -> Option<crate::Currency> {
    let of = |amount: Option<&crate::IncompleteAmount>| match amount? {
        crate::IncompleteAmount::Complete(a) => Some(a.currency.clone()),
        crate::IncompleteAmount::CurrencyOnly(c) => Some(c.clone()),
        crate::IncompleteAmount::NumberOnly(_) => None,
    };
    if let Some(cost) = p.cost.as_deref() {
        return cost.currency.clone();
    }
    if let Some(price) = p.price.as_deref() {
        return of(price.amount.as_ref());
    }
    of(p.units.as_ref())
}

/// Put the postings of a booked transaction in Beancount's order.
///
/// Beancount books a transaction one currency group at a time and writes the
/// groups' postings one group after the other, each group's in posting order
/// (`booking_full.categorize_by_currency`). A group's place is the first
/// posting that states its currency; a posting whose currency comes from the
/// account's inventory places a group only after those, and an elided
/// posting never does: it joins every group. A posting booking split in
/// several (several lots, or an elided posting over several currencies)
/// keeps the place of the posting it came from. `written` is the transaction
/// as written ([`written`]); without it, nothing changes.
pub fn beancount_posting_order(written: Option<&crate::Transaction>, txn: &mut crate::Transaction) {
    let Some(written) = written else {
        return;
    };
    if txn.postings.len() < 2 {
        return;
    }
    // The written posting a booked one came from: the one at its place.
    let origin = |p: &crate::Spanned<crate::Posting>, fallback: usize| -> usize {
        if p.file_id == crate::SYNTHESIZED_FILE_ID {
            return fallback;
        }
        written
            .postings
            .iter()
            .position(|w| w.file_id == p.file_id && w.span == p.span)
            .unwrap_or(fallback)
    };
    let mut places: Vec<(crate::Currency, usize)> = Vec::new();
    let mut place = |currency: crate::Currency, index: usize| {
        if !places.iter().any(|(c, _)| *c == currency) {
            places.push((currency, index));
        }
    };
    let mut unknown = Vec::new();
    for (i, w) in written.postings.iter().enumerate() {
        let elided = w.value.units.is_none() && w.value.price.is_none();
        if elided {
            continue;
        }
        match bucket_currency(&w.value) {
            Some(currency) => place(currency, i),
            None => unknown.push(i),
        }
    }
    // A currency read off the account's inventory: the group of what
    // booking made of the posting.
    for i in unknown {
        let booked = txn
            .postings
            .iter()
            .enumerate()
            .find(|(j, p)| origin(p, *j) == i)
            .and_then(|(_, p)| bucket_currency(&p.value));
        if let Some(currency) = booked {
            place(currency, i);
        }
    }
    let keys: Vec<(usize, usize, usize)> = txn
        .postings
        .iter()
        .enumerate()
        .map(|(j, p)| {
            let group = bucket_currency(&p.value)
                .and_then(|c| places.iter().find(|(pc, _)| *pc == c).map(|(_, at)| *at))
                .unwrap_or(usize::MAX);
            (group, origin(p, j), j)
        })
        .collect();
    if keys.windows(2).all(|w| w[0] <= w[1]) {
        return;
    }
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&j| keys[j]);
    let mut old: Vec<Option<crate::Spanned<crate::Posting>>> = std::mem::take(&mut txn.postings)
        .into_iter()
        .map(Some)
        .collect();
    txn.postings = order.into_iter().filter_map(|j| old[j].take()).collect();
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

/// `continue` the enclosing loop when `$value` is `true`; the one-line form of
/// a hook in an upstream loop (`$value;`, so that `rustfmt` leaves it).
#[macro_export]
macro_rules! openpixie_continue {
    ($value:expr;) => {
        if $value {
            continue;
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

/// One step of a number expression (`2 / 3 * 3`), as Beancount computes it.
///
/// Only in Beancount mode: `op` is `+`, `-` or `*`. `a` becomes the
/// result, and the operand that leaves it as it is under upstream's
/// operation comes back (`0` at its scale to add or subtract, `1` to
/// multiply). Else, or when the result cannot be held, `b` as it is.
#[must_use]
pub fn arith_step(a: &mut Option<Decimal>, b: Option<Decimal>, op: char) -> Option<Decimal> {
    let (Some(left), Some(right)) = (*a, b) else {
        return b;
    };
    if !beancount_mode() {
        return b;
    }
    let result = match op {
        '+' => add(left, right),
        '-' => sub(left, right),
        '*' => mul(left, right),
        _ => None,
    };
    let Some(value) = result else {
        return b;
    };
    *a = Some(value);
    // `rust_decimal` drops the scale of a zero result against a bare `0`.
    Some(if op == '*' {
        Decimal::ONE
    } else {
        Decimal::new(0, value.scale())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(text: &str) -> Decimal {
        Decimal::from_str(text).unwrap()
    }

    #[test]
    fn an_expression_step_survives_the_upstream_operation() {
        let mode = scope(true);
        let mut r = crate::py_div(d("2"), d("3"));
        let n = arith_step(&mut r, Some(d("3")), '*').unwrap();
        assert_eq!(
            r.unwrap().checked_mul(n).unwrap().to_string(),
            "2.000000000000000000000000000"
        );
        let mut r = Some(d("1.50"));
        let n = arith_step(&mut r, Some(d("1.5")), '-').unwrap();
        assert_eq!(r.unwrap().checked_sub(n).unwrap().to_string(), "0.00");
        let mut r = Some(d("1000000"));
        let n = arith_step(&mut r, Some(d("0.0000000000000000000000001")), '+').unwrap();
        assert_eq!(
            r.unwrap().checked_add(n).unwrap().to_string(),
            "1000000.000000000000000000000"
        );
        drop(mode);
        let mut r = Some(d("1"));
        assert_eq!(arith_step(&mut r, Some(d("2")), '*'), Some(d("2")));
        assert_eq!(r, Some(d("1")));
    }

    #[test]
    fn the_mode_is_scoped_to_the_thread() {
        assert!(!beancount_mode());
        {
            let _mode = scope(true);
            assert!(beancount_mode());
            assert!(!std::thread::spawn(beancount_mode).join().unwrap());
        }
        assert!(!beancount_mode());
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
