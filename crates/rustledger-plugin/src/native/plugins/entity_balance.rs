//! Plugin that requires each transaction to balance per entity and per currency.
//!
//! An openpixie addition, not part of upstream rustledger (see `OPENPIXIE.md`). It is the
//! native port of `bookkeeper.plugins.entity_balance`, a Python beancount plugin of the
//! openpixie/bookkeeper project, which stays the reference for what is correct here.
//!
//! The entity is the second component of the account name (`Assets:Personal:N26:Main`
//! belongs to `Personal`). Beancount checks that a transaction balances as a whole; this
//! plugin also requires the postings of each entity to sum to zero in each currency.
//!
//! The Python plugin runs under beancount 3.2.3. This file reproduces the beancount
//! functions it calls:
//!
//! - `interpolate.infer_tolerances(postings, options_map)` (mode "max");
//! - `interpolate.compute_residual(postings)`, an `Inventory` of `convert.get_weight`;
//! - `Inventory.is_small(tolerances)` with the `ImmutableDictWithDefault` (`*`) default;
//! - `Amount.__str__` for the residual amounts in the message.
//!
//! A transaction with fewer than two entities is skipped, and so is one that does not
//! balance as a whole (beancount reports it). The plugin never changes an entry.
//!
//! # Usage
//!
//! ```beancount
//! plugin "entity_balance"
//! ```
//!
//! or `rledger check --native-plugin entity_balance FILE`.

// The code follows the Python plugin and beancount line by line; keep its shape.
#![allow(
    clippy::collapsible_if,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::single_match_else
)]

use std::collections::BTreeMap;
use std::str::FromStr;

use rust_decimal::{Decimal, RoundingStrategy};

use crate::types::{
    CostNumberData, DirectiveData, PluginError, PluginInput, PluginOp, PluginOptions, PluginOutput,
    PostingData, TransactionData,
};

use super::super::{NativePlugin, RegularPlugin};

/// beancount `interpolate.MAXIMUM_TOLERANCE`.
const MAXIMUM_TOLERANCE: Decimal = Decimal::from_parts(5, 0, 0, false, 1);
/// beancount `interpolate.AUTOMATIC_META`: a posting booking interpolated.
const AUTOMATIC_META: &str = "__automatic__";
/// beancount `interpolate.AUTOMATIC_RESIDUAL`: a posting inserted to absorb rounding.
const AUTOMATIC_RESIDUAL: &str = "__residual__";
/// Python's default decimal context precision.
const PY_PRECISION: u32 = 28;

/// The message prefix, as the Python plugin writes it.
pub const MESSAGE_PREFIX: &str = "Transaction does not balance per entity: ";

fn dec(s: &str) -> Option<Decimal> {
    Decimal::from_str(s.trim()).ok()
}

fn has_meta(p: &PostingData, key: &str) -> bool {
    p.metadata.iter().any(|(k, _)| k == key)
}

/// The entity of an account: its second component, as `account.split(name)[1]`.
pub fn entity_of(account: &str) -> &str {
    account.split(':').nth(1).unwrap_or("")
}

/// Number of decimal digits in the coefficient.
fn digits(d: Decimal) -> u32 {
    let m = d.mantissa().unsigned_abs();
    if m == 0 { 1 } else { m.ilog10() + 1 }
}

/// Division as Python's `Decimal` does it in the default context: an exact quotient
/// keeps the ideal exponent (dividend scale minus divisor scale, at least the scale the
/// digits need); an inexact one is rounded half-even to 28 significant digits.
pub fn py_div(a: Decimal, b: Decimal) -> Option<Decimal> {
    let q = a.checked_div(b)?;
    // A quotient that fills rust_decimal's precision was rounded, even when multiplying
    // back appears to give the dividend (that product is rounded too).
    let exact = digits(q) < PY_PRECISION && q.checked_mul(b).is_some_and(|back| back == a);
    if exact {
        let mut n = q.normalize();
        let ideal = a.scale().saturating_sub(b.scale());
        if n.scale() < ideal {
            n.rescale(ideal);
        }
        return Some(n);
    }
    let d = digits(q);
    if d > PY_PRECISION {
        let drop = d - PY_PRECISION;
        let dp = q.scale().saturating_sub(drop);
        return Some(q.round_dp_with_strategy(dp, RoundingStrategy::MidpointNearestEven));
    }
    Some(q)
}

/// The per-unit price beancount keeps: `@@ T` becomes `T / |units|` (0 when units are 0).
fn per_unit_price(p: &PostingData, units: Decimal) -> Option<(Decimal, String)> {
    let price = p.price.as_ref()?;
    let amount = price.amount.as_ref()?;
    let n = dec(&amount.number)?;
    let n = if price.is_total {
        if units.is_zero() {
            Decimal::ZERO
        } else {
            py_div(n, units.abs())?
        }
    } else {
        n
    };
    Some((n, amount.currency.clone()))
}

/// The per-unit cost of a booked posting (beancount `Cost.number`), with its currency.
fn per_unit_cost(p: &PostingData) -> Option<(Decimal, String)> {
    let cost = p.cost.as_ref()?;
    let currency = cost.currency.clone()?;
    let n = cost.number.as_ref()?.per_unit().and_then(dec)?;
    Some((n, currency))
}

/// beancount `convert.get_weight(posting)`.
pub fn weight(p: &PostingData) -> Option<(Decimal, String)> {
    let units = p.units.as_ref()?;
    let u = dec(&units.number)?;
    if let Some((c, cur)) = per_unit_cost(p) {
        return Some((c * u, cur));
    }
    if let Some((price, cur)) = per_unit_price(p, u) {
        return Some((price * u, cur));
    }
    Some((u, units.currency.clone()))
}

/// beancount `interpolate.compute_residual`: an inventory of weights. A position that
/// reaches zero is removed, as `Inventory.add_amount` does, so a later amount starts
/// a fresh position with its own scale.
pub fn residual<'a>(
    postings: impl IntoIterator<Item = &'a PostingData>,
) -> BTreeMap<String, Decimal> {
    let mut inv: BTreeMap<String, Decimal> = BTreeMap::new();
    for p in postings {
        if has_meta(p, AUTOMATIC_RESIDUAL) {
            continue;
        }
        let Some((n, cur)) = weight(p) else { continue };
        let total = match inv.get(&cur) {
            Some(prev) => *prev + n,
            None => n,
        };
        if total.is_zero() {
            inv.remove(&cur);
        } else {
            inv.insert(cur, total);
        }
    }
    inv
}

/// beancount's tolerance map: per-currency tolerances plus the `*` default.
#[derive(Debug, Clone, Default)]
pub struct Tolerances {
    pub by_currency: BTreeMap<String, Decimal>,
    pub default: Decimal,
}

impl Tolerances {
    pub fn get(&self, currency: &str) -> Decimal {
        self.by_currency
            .get(currency)
            .copied()
            .unwrap_or(self.default)
    }
}

/// beancount `interpolate.infer_tolerances(postings, options_map)` with mode "max".
pub fn infer_tolerances(postings: &[PostingData], opts: &PluginOptions) -> Tolerances {
    let use_cost = opts.infer_tolerance_from_cost;
    let multiplier = dec(&opts.tolerance_multiplier).unwrap_or(Decimal::new(5, 1));

    let mut seen: Vec<&str> = Vec::new();
    for p in postings {
        if let Some(u) = &p.units {
            seen.push(&u.currency);
        }
        if let Some(c) = p.cost.as_ref().and_then(|c| c.currency.as_deref()) {
            seen.push(c);
        }
        if let Some(c) = p
            .price
            .as_ref()
            .and_then(|pr| pr.amount.as_ref().map(|a| a.currency.as_str()))
        {
            seen.push(c);
        }
    }
    let mut tolerances: BTreeMap<String, Decimal> = BTreeMap::new();
    for (cur, tol) in &opts.inferred_tolerance_default {
        if cur == "*" || seen.contains(&cur.as_str()) {
            if let Some(t) = dec(tol) {
                tolerances.insert(cur.clone(), t);
            }
        }
    }

    let mut cost_tolerances: BTreeMap<String, Decimal> = BTreeMap::new();
    for p in postings {
        if has_meta(p, AUTOMATIC_META) {
            continue;
        }
        let Some(units) = &p.units else { continue };
        let Some(number) = dec(&units.number) else {
            continue;
        };
        if number.scale() == 0 {
            continue; // integers do not contribute (exponent >= 0)
        }
        let tolerance = Decimal::new(1, number.scale()) * multiplier;
        let entry = tolerances
            .entry(units.currency.clone())
            .or_insert(tolerance);
        if tolerance > *entry {
            *entry = tolerance;
        }
        if !use_cost {
            continue;
        }
        if let Some(cost) = &p.cost {
            if let Some(cur) = &cost.currency {
                let cost_tolerance = match cost
                    .number
                    .as_ref()
                    .and_then(CostNumberData::per_unit)
                    .and_then(dec)
                {
                    // A booked cost: beancount `Cost`.
                    Some(per) => (tolerance * per).min(MAXIMUM_TOLERANCE),
                    // An unbooked spec: beancount `CostSpec`, min over number_total and number_per.
                    None => {
                        let mut t = MAXIMUM_TOLERANCE;
                        if let Some(CostNumberData::Total { value }) = &cost.number {
                            if let Some(n) = dec(value) {
                                t = (tolerance * n).min(t);
                            }
                        }
                        t
                    }
                };
                *cost_tolerances.entry(cur.clone()).or_insert(Decimal::ZERO) += cost_tolerance;
            }
        }
        if let Some((price, cur)) = per_unit_price(p, number) {
            let price_tolerance = (tolerance * price).min(MAXIMUM_TOLERANCE);
            *cost_tolerances.entry(cur).or_insert(Decimal::ZERO) += price_tolerance;
        }
    }
    for (cur, tol) in cost_tolerances {
        let entry = tolerances.entry(cur).or_insert(tol);
        if tol > *entry {
            *entry = tol;
        }
    }
    let default = tolerances.remove("*").unwrap_or(Decimal::ZERO);
    Tolerances {
        by_currency: tolerances,
        default,
    }
}

/// beancount `Inventory.is_small(tolerances)`.
pub fn is_small(inv: &BTreeMap<String, Decimal>, tols: &Tolerances) -> bool {
    inv.iter().all(|(cur, n)| n.abs() <= tols.get(cur))
}

/// The plugin's message for one transaction, or `None` when it balances per entity.
pub fn check_transaction(txn: &TransactionData, opts: &PluginOptions) -> Option<String> {
    let mut by_entity: BTreeMap<&str, Vec<&PostingData>> = BTreeMap::new();
    for p in &txn.postings {
        by_entity.entry(entity_of(&p.account)).or_default().push(p);
    }
    if by_entity.len() < 2 {
        return None; // one entity: beancount's own check covers it
    }
    let tols = infer_tolerances(&txn.postings, opts);
    if !is_small(&residual(&txn.postings), &tols) {
        return None; // beancount reports the transaction
    }
    let mut parts = Vec::new();
    for (entity, postings) in &by_entity {
        let r = residual(postings.iter().copied());
        if !is_small(&r, &tols) {
            // BTreeMap iterates by currency: `sorted(..., key=lambda u: u.currency)`.
            let amounts: Vec<String> = r.iter().map(|(cur, n)| format!("{n} {cur}")).collect();
            parts.push(format!("{entity} ({})", amounts.join(", ")));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("{MESSAGE_PREFIX}{}", parts.join("; ")))
    }
}

/// The plugin entry point.
pub fn process(input: PluginInput) -> PluginOutput {
    let mut errors = Vec::new();
    for w in &input.directives {
        if let DirectiveData::Transaction(txn) = &w.data {
            if let Some(msg) = check_transaction(txn, &input.options) {
                let mut e = PluginError::error(msg);
                if let (Some(f), Some(l)) = (&w.filename, w.lineno) {
                    e = e.at(f.clone(), l);
                }
                errors.push(e);
            }
        }
    }
    let ops = (0..input.directives.len()).map(PluginOp::Keep).collect();
    PluginOutput { ops, errors }
}

/// Plugin that requires each transaction to balance per entity and per currency.
pub struct EntityBalancePlugin;

impl NativePlugin for EntityBalancePlugin {
    fn name(&self) -> &'static str {
        "entity_balance"
    }

    fn description(&self) -> &'static str {
        "Require each transaction to balance per entity (second account component)"
    }

    fn process(&self, input: PluginInput) -> PluginOutput {
        process(input)
    }
}

impl RegularPlugin for EntityBalancePlugin {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_matches_python_decimal() {
        let d = |s: &str| Decimal::from_str(s).unwrap();
        assert_eq!(
            py_div(d("10.00"), d("3")).unwrap().to_string(),
            "3.333333333333333333333333333"
        );
        assert_eq!(py_div(d("10.00"), d("2")).unwrap().to_string(), "5.00");
        assert_eq!(
            py_div(d("4999.5915"), d("9.794")).unwrap().to_string(),
            "510.4749336328364304676332448"
        );
        assert_eq!(py_div(d("7"), d("2")).unwrap().to_string(), "3.5");
    }

    #[test]
    fn entity_is_second_component() {
        assert_eq!(entity_of("Assets:Personal:Bank"), "Personal");
        assert_eq!(entity_of("Assets"), "");
    }
}
