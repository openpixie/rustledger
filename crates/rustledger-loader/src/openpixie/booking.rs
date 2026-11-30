//! openpixie fork only (`OPENPIXIE.md`): Beancount's booking of one
//! transaction (`beancount.parser.booking_full`), where rledger books
//! otherwise, in Beancount mode.
//!
//! Beancount books a transaction one currency group at a time:
//!
//! 1. It puts each posting in a group ([`categorise`]). A posting with no
//!    group, units with no currency it can resolve, or more than one
//!    auto-posting is a categorisation error: the transaction is left out
//!    ([`before_booking`]).
//! 2. It books the reductions of each group against the inventories before
//!    the transaction. A failure leaves out the postings of that group, with
//!    the error at the transaction's line ([`beancount_failure`]). The
//!    `AVERAGE` method is not supported: a reduction under it fails
//!    ([`before_booking`]). Under `NONE` nothing is a reduction.
//! 3. It fills the one missing number of each group; more than one is an
//!    error at the first posting with a missing number, and the group is left
//!    out. A compound cost with a left-out part is solved as Beancount solves
//!    it ([`unsolve_compound_parts`], [`before_booking`]).

use rustledger_booking::BookingEngine;
use rustledger_core::openpixie as op;
use rustledger_core::{
    BookingMethod, CostNumber, Currency, Decimal, IncompleteAmount, Posting, Span, Transaction,
};

use super::DROPPED;
use crate::{LedgerError, SourceMap};

/// One booking error at `span` of the file `file_id`, unless validation
/// reported this failure already at that line (an E3002 for two elided
/// postings): one error for one cause, as in Beancount.
fn push_booking_error(
    errors: &mut Vec<LedgerError>,
    code: &str,
    message: String,
    span: Span,
    file_id: u16,
    source_map: &SourceMap,
) {
    let mut err =
        LedgerError::error(code, message).with_source_span((span.start, span.end), file_id);
    if let Some(location) = source_map.locate(file_id, span.start) {
        let reported = errors.iter().any(|e| {
            (e.code == code || e.code == "E3002")
                && e.location
                    .as_ref()
                    .is_some_and(|l| l.file == location.file && l.line == location.line)
        });
        if reported {
            return;
        }
        err = err.with_location(location);
    }
    errors.push(err);
}

/// One booking error at `span`, as [`push_booking_error`], after every E3002
/// validation reported inside the transaction at `txn_span`: Beancount gives
/// one error for the cause, at its own place.
fn replace_e3002(
    errors: &mut Vec<LedgerError>,
    message: String,
    span: Span,
    (txn_span, file_id): (Span, u16),
    source_map: &SourceMap,
) {
    errors.retain(|e| {
        !(e.code == "E3002"
            && e.file_id == Some(file_id)
            && e.source_span
                .is_some_and(|(start, _)| txn_span.start <= start && start < txn_span.end))
    });
    push_booking_error(errors, "BOOK", message, span, file_id, source_map);
}

/// Beancount's steps before booking, in Beancount mode; `true` when the
/// transaction is done with (left out, or booked here), `false` to book it.
///
/// - A transaction Beancount cannot categorise ([`categorise`]) is left out,
///   with one error per posting with no group or no units currency, at the
///   posting's line, and one at the last auto-posting when there is more
///   than one. Also when rledger could book it (`-1 HOOL {"lot"}` on an
///   account with lots in two cost currencies).
/// - A compound cost with a left-out part on an augmentation gets the
///   per-unit cost Beancount solves ([`solve_compound`]).
/// - A reduction under the `AVERAGE` method fails its group, at the
///   transaction's line ("AVERAGE method is not supported").
///
/// `place` is the transaction's span and file.
pub fn before_booking(
    engine: &mut BookingEngine,
    txn: &mut Transaction,
    place: (Span, u16),
    source_map: &SourceMap,
    errors: &mut Vec<LedgerError>,
) -> bool {
    if !op::beancount_mode() {
        return false;
    }
    let (txn_span, file_id) = place;
    let autos = txn
        .postings
        .iter()
        .filter(|p| p.value.units.is_none() && p.value.price.is_none())
        .count();
    let compounds = left_out_parts(txn, source_map);
    let averaged = txn.postings.iter().any(|p| {
        p.value.cost.is_some()
            && engine.account_method(&p.value.account) == BookingMethod::Average
            && reduces(engine, &p.value)
    });
    if autos < 2 && stated_groups(txn) && compounds.is_empty() && !averaged {
        return false;
    }
    let Categorised { groups, no_units } = categorise(engine, txn);
    let unknown: Vec<usize> = (0..groups.len())
        .filter(|&i| groups[i] == Group::Unknown)
        .collect();
    let autos: Vec<usize> = (0..groups.len())
        .filter(|&i| groups[i] == Group::Auto)
        .collect();
    if !unknown.is_empty() || !no_units.is_empty() || autos.len() > 1 {
        for &i in &unknown {
            let message = format!("Failed to categorize posting {}", i + 1);
            push_booking_error(
                errors,
                "BOOK",
                message,
                txn.postings[i].span,
                file_id,
                source_map,
            );
        }
        for &i in &no_units {
            let message = "Could not resolve units currency".to_string();
            push_booking_error(
                errors,
                "BOOK",
                message,
                txn.postings[i].span,
                file_id,
                source_map,
            );
        }
        if let (true, Some(&last)) = (autos.len() > 1, autos.last()) {
            let message = "You may not have more than one auto-posting per currency".to_string();
            replace_e3002(errors, message, txn.postings[last].span, place, source_map);
        }
        txn.flag = DROPPED;
        return true;
    }
    for (i, part) in compounds {
        if reduces(engine, &txn.postings[i].value) {
            continue;
        }
        if let Some(value) = solve_compound(engine, txn, &groups, i, part)
            && let Some(cost) = txn.postings[i].value.cost.as_deref_mut()
        {
            cost.number = Some(CostNumber::PerUnit { value });
        }
    }
    if averaged {
        let mut failed: Vec<&Currency> = Vec::new();
        for (posting, group) in txn.postings.iter().zip(&groups) {
            if let Group::Known(currency) = group
                && posting.value.cost.is_some()
                && engine.account_method(&posting.value.account) == BookingMethod::Average
                && reduces(engine, &posting.value)
                && !failed.contains(&currency)
            {
                failed.push(currency);
            }
        }
        for _ in &failed {
            // One error per failed group, at the transaction's line.
            let mut err = LedgerError::error("BOOK", "AVERAGE method is not supported")
                .with_source_span((txn_span.start, txn_span.end), file_id);
            if let Some(location) = source_map.locate(file_id, txn_span.start) {
                err = err.with_location(location);
            }
            errors.push(err);
        }
        let in_group: Vec<bool> = groups
            .iter()
            .map(|g| matches!(g, Group::Known(c) if failed.contains(&c)))
            .collect();
        book_other_groups(engine, txn, &in_group);
        return true;
    }
    false
}

/// What Beancount does with a transaction booking refused, in Beancount
/// mode; `false` (upstream's handling) otherwise or for another failure.
///
/// - more than one auto-posting: the transaction is left out, the error is
///   at the last auto-posting (also caught before booking,
///   [`before_booking`]);
/// - a reduction error (no lot, more than one lot, too few units) leaves out
///   the postings of that currency group, at the transaction's line;
/// - more than one missing number in a group leaves out that group, at the
///   first posting with a missing number. A posting that would reduce an
///   account with no position against it, or under the `NONE` method, is an
///   augmentation to Beancount: its missing cost is a missing number.
///
/// The other groups are booked: the transaction is booked again without the
/// failed group and stays, with no postings when none is left. `code` is the
/// error's code, `place` the transaction's span and file.
#[allow(clippy::too_many_arguments)]
pub fn beancount_failure(
    engine: &mut BookingEngine,
    txn: &mut Transaction,
    error: &rustledger_booking::BookingError,
    code: &str,
    place: (Span, u16),
    source_map: &SourceMap,
    errors: &mut Vec<LedgerError>,
) -> bool {
    if !op::beancount_mode() {
        return false;
    }
    let (txn_span, file_id) = place;
    let push = |errors: &mut Vec<LedgerError>, span: Span| {
        let message = error.diagnostic_message(txn);
        push_booking_error(errors, code, message, span, file_id, source_map);
    };
    let groups = categorise(engine, txn).groups;
    let autos: Vec<usize> = (0..groups.len())
        .filter(|&i| groups[i] == Group::Auto)
        .collect();
    if let (true, Some(&last)) = (autos.len() > 1, autos.last()) {
        let message = "You may not have more than one auto-posting per currency".to_string();
        replace_e3002(errors, message, txn.postings[last].span, place, source_map);
        txn.flag = DROPPED;
        return true;
    }
    // The group that failed, whether it failed in a reduction, and the
    // place of the failure as rledger names it.
    let (group, reduction, span) = if let rustledger_booking::BookingError::Interpolation(
        rustledger_booking::InterpolationError::MultipleMissing { currency, .. },
    ) = error
    {
        (currency.clone(), false, txn_span)
    } else {
        if !matches!(code, "E4001" | "E4002" | "E4003" | "E3002") {
            return false;
        }
        let Some(span) = error.posting_span(txn) else {
            return false;
        };
        let Some(failed) = txn.postings.iter().position(|p| p.span == span) else {
            return false;
        };
        let Group::Known(group) = &groups[failed] else {
            return false;
        };
        let reduction = matches!(code, "E4001" | "E4002" | "E4003")
            && reduces(engine, &txn.postings[failed].value);
        (group.clone(), reduction, span)
    };
    let in_group: Vec<bool> = groups
        .iter()
        .map(|g| matches!(g, Group::Known(c) if *c == group))
        .collect();
    let missing_number = |posting: &Posting| {
        !matches!(posting.units, Some(IncompleteAmount::Complete(_)))
            || posting
                .cost
                .as_deref()
                .is_some_and(|c| c.number.is_none() && !reduces(engine, posting))
            || posting
                .price
                .as_deref()
                .is_some_and(|p| !matches!(p.amount, Some(IncompleteAmount::Complete(_))))
    };
    let error_span = if reduction {
        txn_span
    } else {
        (0..txn.postings.len())
            .find(|&i| in_group[i] && missing_number(&txn.postings[i].value))
            .map_or(span, |i| txn.postings[i].span)
    };
    push(errors, error_span);
    book_other_groups(engine, txn, &in_group);
    true
}

/// Book `txn` without the postings of the failed groups (`failed`), as
/// Beancount books the groups that did not fail; with no postings when none
/// is left or they do not book.
fn book_other_groups(engine: &mut BookingEngine, txn: &mut Transaction, failed: &[bool]) {
    let mut rest = txn.clone();
    rest.postings = txn
        .postings
        .iter()
        .zip(failed)
        .filter(|(_, failed)| !**failed)
        .map(|(p, _)| p.clone())
        .collect();
    let has_numbers = rest
        .postings
        .iter()
        .any(|p| matches!(p.value.units, Some(IncompleteAmount::Complete(_))));
    if has_numbers && engine.book_interpolate_apply(&mut rest).is_ok() {
        *txn = rest;
    } else {
        txn.postings.clear();
    }
}

/// Whether `posting` reduces its account as Beancount decides it: not under
/// the `NONE` method, and the account holds a position in the units'
/// currency with the other sign (`Inventory.is_reduced_by`).
fn reduces(engine: &BookingEngine, posting: &Posting) -> bool {
    let Some(IncompleteAmount::Complete(units)) = &posting.units else {
        return false;
    };
    if engine.account_method(&posting.account) == BookingMethod::None {
        return false;
    }
    engine.inventory(&posting.account).is_some_and(|inventory| {
        inventory.positions().any(|p| {
            p.units.currency == units.currency
                && !p.units.number.is_zero()
                && p.units.number.is_sign_negative() != units.number.is_sign_negative()
        })
    })
}

/// The currency group Beancount puts a posting in ([`categorise`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Group {
    /// An auto-posting (no units, no price): in every group.
    Auto,
    /// The group of this currency.
    Known(Currency),
    /// No group: a categorisation error.
    Unknown,
}

/// Whether every posting of `txn` states its group and units currency, or is
/// an auto-posting: [`categorise`] has nothing to find.
fn stated_groups(txn: &Transaction) -> bool {
    let stated = |a: Option<&IncompleteAmount>| {
        matches!(
            a,
            Some(IncompleteAmount::Complete(_) | IncompleteAmount::CurrencyOnly(_))
        )
    };
    txn.postings.iter().all(|p| {
        let p = &p.value;
        if p.units.is_none() {
            return p.price.is_none();
        }
        stated(p.units.as_ref())
            && match (p.cost.as_deref(), p.price.as_deref()) {
                (Some(cost), _) if cost.currency.is_some() => true,
                (_, Some(price)) => stated(price.amount.as_ref()),
                (Some(_), None) => false,
                (None, None) => true,
            }
    })
}

/// The groups of a transaction's postings, and the postings whose units
/// currency cannot be resolved.
struct Categorised {
    groups: Vec<Group>,
    no_units: Vec<usize>,
}

/// The currency group of each posting of `txn`, as Beancount finds it
/// before booking (`booking_full.categorize_by_currency`), against the
/// inventories before `txn`.
///
/// A posting's group is its cost currency, else its price currency, else,
/// with neither a cost nor a price, its units currency. A posting that does
/// not state it (`-1 HOOL {}`) is in the one group of the transaction when it
/// is the only such posting and the other postings have one group. Else its
/// missing currencies come from the account's inventory when that holds one
/// units currency or one cost currency; a posting still without a group is
/// [`Group::Unknown`]. A posting in a group whose units have no currency
/// gets the one units currency of its account's inventory, else it is in
/// `no_units`.
fn categorise(engine: &BookingEngine, txn: &Transaction) -> Categorised {
    /// A currency as Beancount holds it: absent (`None`), `MISSING`, or a
    /// currency.
    #[derive(Clone, PartialEq)]
    enum Slot {
        Absent,
        Missing,
        Known(Currency),
    }
    let written = |amount: Option<&IncompleteAmount>| match amount {
        Some(IncompleteAmount::Complete(a)) => Slot::Known(a.currency.clone()),
        Some(IncompleteAmount::CurrencyOnly(c)) => Slot::Known(c.clone()),
        None | Some(IncompleteAmount::NumberOnly(_)) => Slot::Missing,
    };
    let bucket = |cost: &Slot, price: &Slot, units: &Slot| match (cost, price, units) {
        (Slot::Known(c), _, _) | (_, Slot::Known(c), _) => Some(c.clone()),
        (Slot::Absent, Slot::Absent, Slot::Known(c)) => Some(c.clone()),
        _ => None,
    };
    let one = |mut currencies: Vec<Currency>| {
        currencies.sort();
        currencies.dedup();
        (currencies.len() == 1).then(|| Slot::Known(currencies.remove(0)))
    };
    let mut groups = vec![Group::Auto; txn.postings.len()];
    let mut units_of = vec![Slot::Absent; txn.postings.len()];
    let mut known: Vec<Currency> = Vec::new();
    let mut unknown: Vec<(usize, Slot, Slot, Slot)> = Vec::new();
    for (i, posting) in txn.postings.iter().enumerate() {
        let posting = &posting.value;
        let units = written(posting.units.as_ref());
        let mut cost = posting.cost.as_deref().map_or(Slot::Absent, |c| {
            c.currency.clone().map_or(Slot::Missing, Slot::Known)
        });
        let mut price = posting
            .price
            .as_deref()
            .map_or(Slot::Absent, |p| written(p.amount.as_ref()));
        if cost == Slot::Missing && matches!(price, Slot::Known(_)) {
            cost = price.clone();
        }
        if price == Slot::Missing && matches!(cost, Slot::Known(_)) {
            price = cost.clone();
        }
        if posting.units.is_none() && price == Slot::Absent {
            continue;
        }
        match bucket(&cost, &price, &units) {
            Some(currency) => {
                if !known.contains(&currency) {
                    known.push(currency.clone());
                }
                groups[i] = Group::Known(currency);
                units_of[i] = units;
            }
            None => unknown.push((i, units, cost, price)),
        }
    }
    if unknown.len() == 1 && known.len() == 1 {
        let (i, mut units, mut cost, mut price) = unknown.remove(0);
        let other = Slot::Known(known[0].clone());
        if cost == Slot::Absent && price == Slot::Absent {
            units = other;
        } else {
            if price == Slot::Missing {
                price = other.clone();
            }
            if cost == Slot::Missing {
                cost = other;
            }
        }
        groups[i] = bucket(&cost, &price, &units).map_or(Group::Unknown, Group::Known);
        units_of[i] = units;
    }
    for (i, mut units, mut cost, mut price) in unknown {
        let inventory = engine.inventory(&txn.postings[i].value.account);
        let positions = || {
            inventory
                .into_iter()
                .flat_map(rustledger_core::Inventory::positions)
        };
        if units == Slot::Missing
            && let Some(found) = one(positions().map(|p| p.units.currency.clone()).collect())
        {
            units = found;
        }
        if (cost == Slot::Missing || price == Slot::Missing)
            && let Some(found) = one(positions()
                .filter_map(|p| p.cost.as_ref().map(|c| c.currency.clone()))
                .collect())
        {
            if price == Slot::Missing {
                price = found.clone();
            }
            if cost == Slot::Missing {
                cost = found;
            }
        }
        groups[i] = bucket(&cost, &price, &units).map_or(Group::Unknown, Group::Known);
        units_of[i] = units;
    }
    let no_units = (0..groups.len())
        .filter(|&i| matches!(groups[i], Group::Known(_)) && units_of[i] == Slot::Missing)
        .filter(|&i| {
            let account = &txn.postings[i].value.account;
            let currencies = engine.inventory(account).map(|inventory| {
                inventory
                    .positions()
                    .map(|p| p.units.currency.clone())
                    .collect::<Vec<_>>()
            });
            currencies.is_none_or(|c| one(c).is_none())
        })
        .collect();
    Categorised { groups, no_units }
}

/// The part of a compound cost that is written, when the other is left out.
#[derive(Debug, Clone, Copy)]
enum Written {
    /// `{1.2 # EUR}`: the per-unit part.
    PerUnit(Decimal),
    /// `{# 10 EUR}`: the total part.
    Total(Decimal),
}

/// The text inside a posting's `{…}` split at `#`, for a compound cost.
fn compound_text<'s>(
    posting: &rustledger_parser::Spanned<Posting>,
    source_map: &'s SourceMap,
) -> Option<(&'s str, &'s str)> {
    let file = source_map.get(usize::from(posting.file_id))?;
    let text = file.source.as_str();
    let line = text.get(posting.span.start..posting.span.end.min(text.len()))?;
    let open = line.find('{')?;
    let close = line[open + 1..].find('}')?;
    line[open + 1..open + 1 + close].split_once('#')
}

/// Whether a part of a compound cost is written: it starts like a number.
fn is_written(part: &str) -> bool {
    part.trim()
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | '('))
}

/// A compound cost with a part left out, `{1.1 # EUR}` or `{# 10 EUR}`, on
/// units that are written and not zero, made `{EUR}`.
///
/// The parser reads a left-out part as zero, so rledger weighs the cost as
/// written. Beancount does not use the written part to match a reduction:
/// `{11 # EUR}` reduces a lot at 10 EUR, as `{EUR}` does, at the lot's cost.
/// On an augmentation it solves the left-out part from the balance;
/// [`before_booking`] puts that cost back ([`solve_compound`]). The written
/// part is found in the posting's text.
pub(super) fn unsolve_compound_parts(txn: &mut Transaction, source_map: &SourceMap) {
    for posting in &mut txn.postings {
        let Some(cost) = posting.value.cost.as_deref() else {
            continue;
        };
        if !matches!(cost.number, Some(CostNumber::Compound { .. })) || cost.currency.is_none() {
            continue;
        }
        if !matches!(&posting.value.units, Some(IncompleteAmount::Complete(a)) if !a.number.is_zero())
        {
            continue;
        }
        let Some((per, total)) = compound_text(posting, source_map) else {
            continue;
        };
        if is_written(per) && is_written(total) {
            continue;
        }
        if let Some(cost) = posting.value.cost.as_deref_mut() {
            cost.number = None;
        }
    }
}

/// The postings [`unsolve_compound_parts`] made `{EUR}` that have one part
/// written, a plain number, with that part.
fn left_out_parts(txn: &Transaction, source_map: &SourceMap) -> Vec<(usize, Written)> {
    let mut out = Vec::new();
    for (i, posting) in txn.postings.iter().enumerate() {
        let Some(cost) = posting.value.cost.as_deref() else {
            continue;
        };
        if cost.number.is_some() || cost.currency.is_none() {
            continue;
        }
        let Some((per, total)) = compound_text(posting, source_map) else {
            continue;
        };
        let number = |part: &str| part.trim().replace(',', "").parse::<Decimal>().ok();
        let written = match (is_written(per), is_written(total)) {
            (true, false) => number(per).map(Written::PerUnit),
            (false, true) => {
                // The total part ends before the currency.
                let total = total.trim();
                let end = total.find(char::is_whitespace).unwrap_or(total.len());
                number(&total[..end]).map(Written::Total)
            }
            _ => None,
        };
        if let Some(written) = written {
            out.push((i, written));
        }
    }
    out
}

/// The per-unit cost Beancount books for posting `i`, an augmentation with
/// the compound cost `written` and a left-out part; `None` when it cannot be
/// computed before booking (another number of the group is missing, or
/// another posting of the group is a reduction).
///
/// Beancount solves the left-out part from the weight `W` the posting needs
/// to balance its group (`interpolate_group`): a total `W − per × units`, or a
/// per-unit `(W − total) / units`, units signed. The per-unit cost is then
/// `(total + per × |units|) / |units|` (`compute_cost_number`), each step in
/// Python `decimal`. For negative units that is not `W / units`: the
/// transaction then does not balance, as in Beancount.
fn solve_compound(
    engine: &BookingEngine,
    txn: &Transaction,
    groups: &[Group],
    i: usize,
    written: Written,
) -> Option<Decimal> {
    let Group::Known(group) = &groups[i] else {
        return None;
    };
    let Some(IncompleteAmount::Complete(units)) = &txn.postings[i].value.units else {
        return None;
    };
    let mut sum = Decimal::ZERO;
    let mut first = true;
    for (j, (posting, g)) in txn.postings.iter().zip(groups).enumerate() {
        if j == i {
            continue;
        }
        match g {
            Group::Auto | Group::Unknown => return None,
            Group::Known(c) if c != group => continue,
            Group::Known(_) => {}
        }
        let posting = &posting.value;
        let Some(IncompleteAmount::Complete(amount)) = &posting.units else {
            return None;
        };
        let weight = if let Some(cost) = posting.cost.as_deref() {
            if reduces(engine, posting) {
                return None;
            }
            op::cost_weight(amount.number, cost.number.as_ref()?)?
        } else if let Some(price) = posting.price.as_deref() {
            let Some(IncompleteAmount::Complete(p)) = &price.amount else {
                return None;
            };
            op::price_weight(amount.number, p.number, price.kind)?
        } else {
            amount.number
        };
        sum = if first { weight } else { op::add(sum, weight)? };
        first = false;
    }
    let weight = -sum;
    let u = units.number;
    let abs = u.abs();
    let (per, total) = match written {
        Written::PerUnit(per) => (per, op::sub(weight, op::mul(per, u)?)?),
        Written::Total(total) => (rustledger_core::py_div(op::sub(weight, total)?, u)?, total),
    };
    rustledger_core::py_div(op::add(total, op::mul(per, abs)?)?, abs)
}
