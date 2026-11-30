//! Plugin that detects the recurring series of a ledger (subscriptions and bills).
//!
//! An openpixie addition, not part of upstream rustledger (see `OPENPIXIE.md`). It is the
//! native port of `bookkeeper.plugins.recurring`, a Python beancount plugin of the
//! openpixie/bookkeeper project, which stays the reference for what is correct here.
//!
//! Each series becomes one `custom "recurring-series" "<series_id>"` entry, dated its last
//! charge, and each charge's transaction gets the link `^<series_id>`. The detection is
//! that of bookkeeper's `recurring.rows`, `recurring.merchants`, `recurring.detect`,
//! `recurring.bills` and `recurring.store.marks`; this file follows them function by
//! function, and reproduces beancount's `prices.build_price_map` and `prices.get_price`.
//!
//! # Config
//!
//! The Python plugin reads four YAML files next to the ledger. This port reads none: its
//! config string is the path of one JSON file, which bookkeeper writes from the same
//! loaders (`bookkeeper.shadow.rledger.recurring_config`):
//!
//! ```json
//! {"banks": ["Assets:Personal:N26:Main"],
//!  "payees": {"edeka fil.": "edeka"},
//!  "merchants": [["^handyticket deutschlnd$", "handyticket logpay"]],
//!  "names": {"example cloud": "Example Cloud"},
//!  "bills": ["Expenses:*:Rent"]}
//! ```
//!
//! `{"error": "..."}` stands for a YAML file that is not valid: the plugin reports that
//! message and changes nothing, as the Python plugin does.
//!
//! ```beancount
//! plugin "recurring" "/path/to/recurring.json"
//! ```
//!
//! # Where it can differ from Python
//!
//! - Python's `Decimal` keeps 28 significant digits and `rust_decimal` 28 decimal places:
//!   a quotient below 1 has one digit less here. It matters only for two amounts that
//!   differ at that digit.
//! - `str.casefold`, `str.isdigit` and `\w` are those of Rust's Unicode tables, with `ß`
//!   folded to `ss`.

// The code follows the Python modules line by line; keep its shape.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::chunks_exact_to_as_chunks,
    clippy::collapsible_if,
    clippy::doc_markdown,
    clippy::format_collect,
    clippy::many_single_char_names,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::needless_range_loop,
    clippy::option_if_let_else,
    clippy::similar_names,
    clippy::struct_field_names,
    clippy::too_many_lines,
    clippy::type_complexity,
    clippy::unreadable_literal
)]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::str::FromStr;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::Deserialize;

use crate::types::{
    AmountData, CustomData, DirectiveData, DirectiveWrapper, MetaValueData, PluginError,
    PluginInput, PluginOp, PluginOutput, TransactionData,
};

use super::super::{NativePlugin, RegularPlugin};
use super::entity_balance::{entity_of, py_div};
use super::py_regex::{PyRegex, compile_search};

/// The type of a series entry.
pub const TYPE: &str = "recurring-series";
/// The filename of a series entry and of a config error, as the Python plugin writes it.
pub const SOURCE: &str = "<bookkeeper.plugins.recurring>";
const MARK_TYPE: &str = "recurring";
const TXN_ID: &str = "txn_id";
const EUR: &str = "EUR";
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const ACTIONS: [&str; 4] = ["confirm", "end", "dismiss", "restore"];
const KIND: &str = "kind";
const KINDS: [&str; 3] = ["bill", "subscription", "category"];
const NOT_SERIES: [&str; 3] = ["Groceries", "EatingOut", "Shopping"];
const FEW: usize = 3;
const MAX_PLANS: usize = 3;
const SPREAD_DAYS: i32 = 365;
const ZERO_DECIMAL: [&str; 17] = [
    "BIF", "CLP", "DJF", "GNF", "ISK", "JPY", "KMF", "KRW", "PYG", "RWF", "UGX", "UYI", "VND",
    "VUV", "XAF", "XOF", "XPF",
];
const THREE_DECIMAL: [&str; 7] = ["BHD", "IQD", "JOD", "KWD", "LYD", "OMR", "TND"];

fn plan_share() -> Decimal {
    Decimal::new(75, 3) // ±7.5%: one price, one plan
}
fn spread_limit() -> Decimal {
    Decimal::new(125, 2)
}
fn far() -> Decimal {
    Decimal::from(1_000_000_000_i64) // the distance of an amount in another currency
}

// Dates ----------------------------------------------------------------------------------

/// A date as its day number (days since 1970-01-01).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Day(i32);

impl Day {
    fn from_ymd(y: i32, m: u32, d: u32) -> Self {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let mp = (m as i32 + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d as i32 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Self(era * 146_097 + doe - 719_468)
    }

    fn ymd(self) -> (i32, u32, u32) {
        let z = self.0 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let y = yoe + era * 400 + i32::from(m <= 2);
        (y, m, d)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '-');
        let y = parts.next()?.parse().ok()?;
        let m: u32 = parts.next()?.parse().ok()?;
        let d: u32 = parts.next()?.parse().ok()?;
        if !(1..=12).contains(&m) || d < 1 || d > days_in(y, m) {
            return None;
        }
        Some(Self::from_ymd(y, m, d))
    }

    fn iso(self) -> String {
        let (y, m, d) = self.ymd();
        format!("{y:04}-{m:02}-{d:02}")
    }

    fn plus(self, days: i32) -> Self {
        Self(self.0 + days)
    }
}

fn days_in(year: i32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 31,
    }
}

/// The anchor day of the month `months` after the month of `day`.
fn in_month(day: Day, months: i32, anchor: u32) -> Day {
    let (y, m, _) = day.ymd();
    let index = y * 12 + m as i32 - 1 + months;
    let (year, month) = (index.div_euclid(12), index.rem_euclid(12) as u32 + 1);
    Day::from_ymd(year, month, anchor.min(days_in(year, month)))
}

#[derive(Debug)]
struct Cadence {
    name: &'static str,
    low: i32,
    high: i32,
    minimum: usize,
    days: i32,
    months: i32,
    grace: i32,
    early: i32,
}

const CADENCES: [Cadence; 4] = [
    Cadence {
        name: "weekly",
        low: 6,
        high: 8,
        minimum: 4,
        days: 7,
        months: 0,
        grace: 2,
        early: 2,
    },
    Cadence {
        name: "monthly",
        low: 27,
        high: 34,
        minimum: 3,
        days: 0,
        months: 1,
        grace: 7,
        early: 3,
    },
    Cadence {
        name: "quarterly",
        low: 85,
        high: 97,
        minimum: 3,
        days: 0,
        months: 3,
        grace: 15,
        early: 10,
    },
    Cadence {
        name: "yearly",
        low: 355,
        high: 375,
        minimum: 2,
        days: 0,
        months: 12,
        grace: 30,
        early: 10,
    },
];
/// The fewest days from the first charge to the last of any cadence.
const SHORTEST: i32 = 18;

impl Cadence {
    fn step(&self, day: Day, count: i32, anchor: Option<u32>) -> Day {
        if self.days != 0 {
            return day.plus(self.days * count);
        }
        in_month(day, self.months * count, anchor.unwrap_or(day.ymd().2))
    }

    fn due(&self, last: Day, anchor: Option<u32>) -> Day {
        let Some(day_of_month) = anchor else {
            return self.step(last, 1, anchor);
        };
        if self.days != 0 {
            return self.step(last, 1, anchor);
        }
        let earliest = last.plus(self.low - self.early);
        let day = in_month(earliest, 0, day_of_month);
        if day >= earliest {
            day
        } else {
            in_month(earliest, 1, day_of_month)
        }
    }
}

// Rows and series ------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Key {
    payee: String,
    direction: &'static str,
    plan: String,
}

#[derive(Clone, Debug)]
struct Row {
    date: Day,
    amount: Decimal,
    currency: String,
    txn_id: String,
    bank_tx_code: Option<String>,
    entity: String,
    categorised: bool,
    category: Option<String>,
    account: String,
    name: String,
    price: Option<Decimal>,
    price_currency: String,
}

impl Row {
    fn value(&self) -> Decimal {
        self.price.unwrap_or(self.amount)
    }

    fn unit(&self) -> &str {
        if self.price.is_none() {
            &self.currency
        } else {
            &self.price_currency
        }
    }
}

type Rows = Vec<Rc<Row>>;

#[derive(Debug)]
struct Mark {
    date: Day,
    action: String,
    series_id: String,
    order: usize,
    value: String,
}

#[derive(Debug)]
struct Series {
    key: Key,
    series_id: String,
    cadence: &'static Cadence,
    currency: String,
    amount: Decimal,
    charges: Rows,
    median_interval: Decimal,
    history: Rows,
    previous_amount: Option<Decimal>,
    previous: Rows,
    price_changed_on: Option<Day>,
    changing: bool,
    other_rows: usize,
    uncertain: Vec<&'static str>,
    entity: String,
    category: Option<String>,
    account: String,
    name: String,
    bank_name: String,
}

impl Series {
    fn first_date(&self) -> Day {
        self.history[0].date
    }

    fn last_date(&self) -> Day {
        self.history[self.history.len() - 1].date
    }

    fn count(&self) -> usize {
        self.history.len()
    }

    fn values(&self) -> Vec<Decimal> {
        self.history
            .iter()
            .filter(|row| row.unit() == self.currency)
            .map(|row| row.value())
            .collect()
    }

    /// The series' day of the month, for a month cadence: the median day of its charges.
    fn anchor(&self) -> Option<u32> {
        if self.cadence.days != 0 {
            return None;
        }
        let mut days: Vec<u32> = self.charges.iter().map(|row| row.date.ymd().2).collect();
        days.sort_unstable();
        Some(days[days.len() / 2])
    }
}

// SHA-256, for the series ID (no crate: the fork adds no dependency) -----------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// The ID of the series: a hash of merchant and direction, and the plan if any
/// (`detect.series_id`: `json.dumps(parts, ensure_ascii=False)`).
fn series_id(key: &Key) -> String {
    let mut parts = vec![key.payee.as_str(), key.direction];
    if !key.plan.is_empty() {
        parts.push(&key.plan);
    }
    let quoted: Vec<String> = parts
        .iter()
        .map(|part| serde_json::to_string(part).unwrap_or_default())
        .collect();
    let text = format!("[{}]", quoted.join(", "));
    let digest = sha256(text.as_bytes());
    let number = digest[..5]
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    let mut id = String::from("r_");
    for shift in (0..8).rev() {
        id.push(char::from(
            ALPHABET[((number >> (shift * 5)) & 31) as usize],
        ));
    }
    id
}

// Amounts --------------------------------------------------------------------------------

fn dec(text: &str) -> Option<Decimal> {
    Decimal::from_str(text.trim()).ok()
}

fn div(a: Decimal, b: Decimal) -> Decimal {
    py_div(a, b).unwrap_or_else(far)
}

fn median(values: &[Decimal]) -> Decimal {
    let mut ordered = values.to_vec();
    ordered.sort();
    let middle = ordered.len() / 2;
    if ordered.len() % 2 == 1 {
        ordered[middle]
    } else {
        div(ordered[middle - 1] + ordered[middle], Decimal::TWO)
    }
}

/// True when the amount is within ±7.5% of the reference.
fn within(amount: Decimal, reference: Decimal) -> bool {
    (amount - reference).abs() <= reference * plan_share()
}

fn near(row: &Row, reference: Decimal, unit: &str) -> bool {
    row.unit() == unit && within(row.value(), reference)
}

fn gaps(dates: &[Day]) -> Vec<Decimal> {
    dates
        .windows(2)
        .map(|pair| Decimal::from(pair[1].0 - pair[0].0))
        .collect()
}

fn interval(dates: &[Day]) -> Option<Decimal> {
    let found = gaps(dates);
    if found.is_empty() {
        None
    } else {
        Some(median(&found))
    }
}

/// The distinct dates, oldest first.
fn dates_of(rows: &[Rc<Row>]) -> Vec<Day> {
    let found: BTreeSet<Day> = rows.iter().map(|row| row.date).collect();
    found.into_iter().collect()
}

fn minor_units(currency: &str) -> u32 {
    if ZERO_DECIMAL.contains(&currency) {
        0
    } else if THREE_DECIMAL.contains(&currency) {
        3
    } else {
        2
    }
}

/// `Decimal.quantize` to `places`, half to even.
fn quantize_to(value: Decimal, places: u32) -> Decimal {
    let mut rounded = value.round_dp_with_strategy(places, RoundingStrategy::MidpointNearestEven);
    rounded.rescale(places);
    rounded
}

fn quantize(value: Decimal, currency: &str) -> Decimal {
    quantize_to(value, minor_units(currency))
}

/// The median amount of the rows in the currency, to its minor unit.
fn typical(rows: &[Rc<Row>], currency: &str) -> Decimal {
    let mut values: Vec<Decimal> = rows
        .iter()
        .filter(|row| row.unit() == currency)
        .map(|row| row.value())
        .collect();
    if values.is_empty() {
        values = rows.iter().map(|row| row.value()).collect();
    }
    quantize(median(&values), currency)
}

// Cadence first --------------------------------------------------------------------------

fn distance(row: &Row, reference: Decimal, unit: &str) -> Decimal {
    if row.unit() != unit || reference.is_zero() {
        return far();
    }
    div((row.value() - reference).abs(), reference)
}

/// The charges from `rows[start]` on at the cadence (as indexes), for each charge the
/// number of due dates without one before it, and the due dates without one in all.
fn chain(
    rows: &[Rc<Row>],
    dates: &[Day],
    start: usize,
    cadence: &Cadence,
    distances: &[Decimal],
) -> (Vec<usize>, Vec<i64>, i64) {
    let anchor = if cadence.days != 0 {
        None
    } else {
        Some(dates[start].ymd().2)
    };
    let window = cadence.grace;
    let mut charges = vec![start];
    let mut before = vec![0i64];
    let mut misses = 0i64;
    let mut due = cadence.due(dates[start], anchor);
    let end = dates[dates.len() - 1];
    while due.0 - window <= end.0 {
        let last = dates[charges[charges.len() - 1]];
        let from = (due.0 - window).max(last.0 + 1);
        let low = dates.partition_point(|day| day.0 < from);
        let high = dates.partition_point(|day| day.0 <= due.0 + window);
        if low < high {
            let mut best = low;
            for i in low + 1..high {
                let this = (distances[i], (dates[i].0 - due.0).abs(), &rows[i].txn_id);
                let that = (
                    distances[best],
                    (dates[best].0 - due.0).abs(),
                    &rows[best].txn_id,
                );
                if this < that {
                    best = i;
                }
            }
            charges.push(best);
            before.push(misses);
            due = cadence.due(dates[best], anchor);
        } else {
            let (next, missed) = skip(cadence, due, anchor, window, dates.get(high).copied(), end);
            due = next;
            misses += missed;
        }
    }
    (charges, before, misses)
}

/// `detect._missed`: the next due date whose window may hold a row, and the due dates
/// missed before it.
fn skip(
    cadence: &Cadence,
    mut due: Day,
    anchor: Option<u32>,
    window: i32,
    following: Option<Day>,
    end: Day,
) -> (Day, i64) {
    if cadence.days != 0 {
        let count = match following {
            Some(next) => {
                let gap = next.0 - window - due.0;
                (-((-gap).div_euclid(cadence.days))).max(1)
            }
            None => (end.0 - (due.0 - window)).div_euclid(cadence.days) + 1,
        };
        return (due.plus(cadence.days * count), i64::from(count));
    }
    let mut count = 0;
    loop {
        count += 1;
        due = cadence.step(due, 1, anchor);
        if due.0 - window > end.0 || following.is_some_and(|next| due.0 + window >= next.0) {
            return (due, count);
        }
    }
}

fn outside(found: &[Decimal], cadence: &Cadence) -> usize {
    let (low, high) = (Decimal::from(cadence.low), Decimal::from(cadence.high));
    found
        .iter()
        .filter(|gap| !(low <= **gap && **gap <= high))
        .count()
}

/// More than a third of the intervals between the charges are outside the cadence's range.
fn irregular(charges: &[Rc<Row>], cadence: &Cadence) -> bool {
    let found = gaps(&dates_of(charges));
    !found.is_empty() && outside(&found, cadence) * 3 > found.len()
}

/// The largest charge is more than 1.25 times the smallest (in the latest's currency).
fn varies(charges: &[Rc<Row>]) -> bool {
    let unit = charges[charges.len() - 1].unit();
    let values: Vec<Decimal> = charges
        .iter()
        .filter(|row| row.unit() == unit)
        .map(|row| row.value())
        .collect();
    let (Some(low), Some(high)) = (values.iter().min(), values.iter().max()) else {
        return false;
    };
    *low > Decimal::ZERO && *high > *low * spread_limit()
}

/// Every charge is within 7.5% of the first.
fn same(charges: &[Rc<Row>]) -> bool {
    let first = &charges[0];
    charges.iter().all(|row| {
        row.unit() == first.unit()
            && (row.value() - first.value()).abs() <= first.value() * plan_share()
    })
}

/// The cadence and the charges that explain the rows best (`detect.best_chain`).
fn best_chain(rows: &[Rc<Row>], reference: Decimal, unit: &str) -> Option<(usize, Rows)> {
    if rows.len() < 2 {
        return None;
    }
    let dates: Vec<Day> = rows.iter().map(|row| row.date).collect();
    let distances: Vec<Decimal> = rows
        .iter()
        .map(|row| distance(row, reference, unit))
        .collect();
    let mut found: Option<(usize, Rows)> = None;
    let mut best_score: Option<(i64, i64, i64, Day, i64, Decimal)> = None;
    for (order, cadence) in CADENCES.iter().enumerate() {
        let span = dates[dates.len() - 1].0 - dates[0].0;
        if span < cadence.low * (cadence.minimum as i32 - 1) {
            continue;
        }
        let mut used = vec![false; rows.len()];
        for start in 0..rows.len() {
            if used[start] {
                continue;
            }
            let (links, before, total) = chain(rows, &dates, start, cadence, &distances);
            for &i in &links {
                used[i] = true;
            }
            if links.len() < cadence.minimum {
                continue;
            }
            for k in 0..=links.len() - cadence.minimum {
                if k > 1 && before[k] == before[k - 1] {
                    continue; // the misses of the part before, less charges
                }
                if let Some(score) = &best_score {
                    if ((links.len() - k) as i64) < score.0 {
                        break;
                    }
                }
                let charges: Rows = links[k..].iter().map(|&i| Rc::clone(&rows[i])).collect();
                let Some(days) = interval(&dates_of(&charges)) else {
                    continue;
                };
                if !(Decimal::from(cadence.low) <= days && days <= Decimal::from(cadence.high)) {
                    continue;
                }
                if irregular(&charges, cadence) && varies(&charges) {
                    continue; // neither the dates nor the amounts are regular: a shop
                }
                if charges.len() < FEW && !same(&charges) {
                    continue; // two charges at two amounts: two visits, not a series
                }
                let misses = total - before[k];
                let spread = links[k..]
                    .iter()
                    .fold(Decimal::ZERO, |sum, &i| sum + distances[i]);
                let score = (
                    charges.len() as i64 - misses,
                    -misses,
                    charges.len() as i64,
                    charges[charges.len() - 1].date,
                    -(order as i64),
                    -spread,
                );
                if best_score.as_ref().is_none_or(|best| score > *best) {
                    found = Some((order, charges));
                    best_score = Some(score);
                }
            }
        }
    }
    found
}

// Plans ----------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Cluster {
    unit: String,
    rows: Rows,
    total: Decimal,
    chain: Option<(usize, Rows)>,
}

impl Cluster {
    fn mean(&self) -> Decimal {
        div(self.total, Decimal::from(self.rows.len()))
    }

    fn add(&mut self, row: &Rc<Row>) {
        self.rows.push(Rc::clone(row));
        self.total += row.value();
    }
}

/// The rows by amount: each joins the cluster whose running mean is within 7.5%.
fn clusters(rows: &[Rc<Row>]) -> Vec<Cluster> {
    let mut found: Vec<Cluster> = Vec::new();
    for row in rows {
        let mut best: Option<(usize, Decimal)> = None;
        for (i, cluster) in found.iter().enumerate() {
            let mean = cluster.mean();
            if cluster.unit == row.unit() && within(row.value(), mean) {
                let off = (row.value() - mean).abs();
                if best.is_none_or(|(_, least)| off < least) {
                    best = Some((i, off));
                }
            }
        }
        if let Some((i, _)) = best {
            found[i].add(row);
        } else {
            let mut cluster = Cluster {
                unit: row.unit().to_string(),
                rows: Vec::new(),
                total: Decimal::ZERO,
                chain: None,
            };
            cluster.add(row);
            found.push(cluster);
        }
    }
    found
}

fn inside(rows: &[Rc<Row>], other: &[Rc<Row>]) -> usize {
    let (first, last) = (other[0].date, other[other.len() - 1].date);
    rows.iter()
        .filter(|row| first <= row.date && row.date <= last)
        .count()
}

/// Charged in the same periods: each has two rows or more in the other's time.
fn parallel(a: &Cluster, b: &Cluster) -> bool {
    match (&a.chain, &b.chain) {
        (Some((_, x)), Some((_, y))) => inside(x, y) >= 2 && inside(y, x) >= 2,
        _ => false,
    }
}

fn distance_of(cluster: &Cluster, other: &Cluster) -> Decimal {
    let mean = other.mean();
    if cluster.unit != other.unit || mean.is_zero() {
        return far();
    }
    div((cluster.mean() - mean).abs(), mean)
}

/// The index of the plan whose latest cluster is nearest the cluster: the first of equals.
fn nearest(cluster: &Cluster, plans: &[usize], all: &[Vec<usize>], found: &[Cluster]) -> usize {
    let mut best = plans[0];
    let mut least = distance_of(cluster, &found[all[best][all[best].len() - 1]]);
    for &plan in &plans[1..] {
        let off = distance_of(cluster, &found[all[plan][all[plan].len() - 1]]);
        if off < least {
            best = plan;
            least = off;
        }
    }
    best
}

fn by_date(rows: &mut Rows) {
    rows.sort_by(|a, b| (a.date, &a.txn_id).cmp(&(b.date, &b.txn_id)));
}

/// The plans of the rows: (their clusters, oldest first; their rows).
fn plans_of(rows: &[Rc<Row>]) -> Vec<(Vec<Cluster>, Rows)> {
    let mut found = clusters(rows);
    for cluster in &mut found {
        cluster.chain = best_chain(&cluster.rows, cluster.mean(), &cluster.unit);
    }
    let mut candidates: Vec<usize> = (0..found.len())
        .filter(|&i| found[i].chain.is_some())
        .collect();
    let start = |cluster: &Cluster| cluster.chain.as_ref().map(|(_, charges)| charges[0].date);
    candidates.sort_by(|&a, &b| {
        (
            start(&found[a]),
            -(found[a].rows.len() as i64),
            found[a].mean(),
        )
            .cmp(&(
                start(&found[b]),
                -(found[b].rows.len() as i64),
                found[b].mean(),
            ))
    });
    let mut plans: Vec<Vec<usize>> = Vec::new();
    for &candidate in &candidates {
        let fits: Vec<usize> = (0..plans.len())
            .filter(|&p| {
                !plans[p]
                    .iter()
                    .any(|&other| parallel(&found[candidate], &found[other]))
            })
            .collect();
        if fits.is_empty() {
            plans.push(vec![candidate]);
        } else {
            let plan = nearest(&found[candidate], &fits, &plans, &found);
            plans[plan].push(candidate);
        }
    }
    if plans.len() > MAX_PLANS {
        return vec![(Vec::new(), rows.to_vec())]; // many amounts at many cadences: a shop
    }
    if plans.len() < 2 {
        let own = plans.first().map_or_else(Vec::new, |plan| {
            plan.iter().map(|&i| found[i].clone()).collect()
        });
        return vec![(own, rows.to_vec())];
    }
    let mut members: HashMap<usize, usize> = HashMap::new();
    for (p, plan) in plans.iter().enumerate() {
        for &cluster in plan {
            members.insert(cluster, p);
        }
    }
    let every: Vec<usize> = (0..plans.len()).collect();
    let mut rows_of: Vec<Rows> = vec![Vec::new(); plans.len()];
    for (i, cluster) in found.iter().enumerate() {
        let plan = members
            .get(&i)
            .copied()
            .unwrap_or_else(|| nearest(cluster, &every, &plans, &found));
        rows_of[plan].extend(cluster.rows.iter().cloned());
    }
    plans
        .iter()
        .zip(rows_of)
        .map(|(plan, mut own)| {
            by_date(&mut own);
            (plan.iter().map(|&i| found[i].clone()).collect(), own)
        })
        .collect()
}

/// The amount a plan's charges are near: its latest cluster's mean, else the mean of the
/// largest cluster of the rows.
fn reference_of(own: &[Cluster], rows: &[Rc<Row>]) -> (Decimal, String) {
    if let Some(last) = own.last() {
        return (last.mean(), last.unit.clone());
    }
    let found = clusters(rows);
    let mut largest = &found[0];
    for cluster in &found[1..] {
        let this = (
            cluster.rows.len(),
            cluster.rows[cluster.rows.len() - 1].date,
        );
        let that = (
            largest.rows.len(),
            largest.rows[largest.rows.len() - 1].date,
        );
        if this > that {
            largest = cluster;
        }
    }
    (largest.mean(), largest.unit.clone())
}

// Prices of a series ---------------------------------------------------------------------

/// The charges by price, oldest first, and the txn_ids of odd charges (`detect._prices`).
fn prices_of(charges: &[Rc<Row>], cadence: &Cadence) -> (Vec<Rows>, HashSet<String>) {
    let mut segments: Vec<Rows> = vec![vec![Rc::clone(&charges[0])]];
    let mut odd: HashSet<String> = HashSet::new();
    let mut reference = charges[0].value();
    let mut unit = charges[0].unit().to_string();
    let mut regular = vec![reference];
    for i in 1..charges.len() {
        let row = &charges[i];
        let current = segments.len() - 1;
        if near(row, reference, &unit) {
            segments[current].push(Rc::clone(row));
            regular.push(row.value());
            let sum = regular.iter().fold(Decimal::ZERO, |sum, value| sum + value);
            reference = div(sum, Decimal::from(regular.len()));
            continue;
        }
        let follows = charges
            .get(i + 1)
            .is_some_and(|next| near(next, row.value(), row.unit()));
        if follows {
            segments.push(vec![Rc::clone(row)]);
            reference = row.value();
            unit = row.unit().to_string();
            regular = vec![reference];
        } else {
            segments[current].push(Rc::clone(row));
            odd.insert(row.txn_id.clone());
        }
    }
    let settled = if cadence.minimum < FEW { 2 } else { FEW };
    let steady: usize = segments
        .iter()
        .filter(|segment| {
            segment
                .iter()
                .filter(|row| !odd.contains(&row.txn_id))
                .count()
                >= settled
        })
        .map(Vec::len)
        .sum();
    if steady * 2 < charges.len() {
        return (vec![charges.to_vec()], HashSet::new());
    }
    (segments, odd)
}

fn series_of(key: Key, rows: &[Rc<Row>], reference: Decimal, unit: &str) -> Option<Series> {
    let (order, history) = best_chain(rows, reference, unit)?;
    let cadence = &CADENCES[order];
    let (mut segments, odd) = prices_of(&history, cadence);
    let current = segments.pop()?;
    let currency = history[history.len() - 1].unit().to_string();
    let mut regular: Rows = current
        .iter()
        .filter(|row| !odd.contains(&row.txn_id))
        .cloned()
        .collect();
    if regular.is_empty() {
        regular.clone_from(&current);
    }
    let last = &history[history.len() - 1];
    let name = if last.name.is_empty() {
        key.payee.clone()
    } else {
        last.name.clone()
    };
    let mut series = Series {
        series_id: series_id(&key),
        key,
        cadence,
        amount: typical(&regular, &currency),
        currency,
        median_interval: interval(&dates_of(&history))?,
        previous_amount: None,
        previous: Vec::new(),
        price_changed_on: None,
        changing: false,
        other_rows: 0,
        uncertain: Vec::new(),
        entity: String::new(),
        category: None,
        account: last.account.clone(),
        bank_name: name.clone(),
        name,
        charges: current,
        history,
    };
    if let Some(before) = segments.pop() {
        let kept: Rows = before
            .iter()
            .filter(|row| !odd.contains(&row.txn_id))
            .cloned()
            .collect();
        if kept.len() >= 2 {
            series.previous_amount = Some(typical(&kept, before[before.len() - 1].unit()));
            series.price_changed_on = Some(series.charges[0].date);
            series.changing = regular.len() < cadence.minimum;
            series.previous = before;
        }
    }
    let categorised = rows.iter().rev().find(|row| row.categorised);
    series.entity = categorised
        .or_else(|| rows.last())
        .map(|row| row.entity.clone())
        .unwrap_or_default();
    series.category = rows
        .iter()
        .rev()
        .find(|row| row.category.as_deref().is_some_and(|c| !c.is_empty()))
        .and_then(|row| row.category.clone());
    Some(series)
}

/// The category is one of shopping: groceries, eating out, shopping.
fn shopping(category: Option<&str>) -> bool {
    category.is_some_and(|name| NOT_SERIES.contains(&name.rsplit(':').next().unwrap_or(name)))
}

/// The series in the rows of one merchant and direction (`detect.find_all`).
fn find_all(key: &Key, rows: &[Rc<Row>], marked: &HashSet<String>) -> Vec<Series> {
    let mut rows: Rows = rows
        .iter()
        .filter(|row| row.amount > Decimal::ZERO)
        .cloned()
        .collect();
    by_date(&mut rows);
    if rows.len() < 2 || rows[rows.len() - 1].date.0 - rows[0].date.0 < SHORTEST {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (n, (own, plan_rows)) in plans_of(&rows).into_iter().enumerate() {
        let (reference, unit) = reference_of(&own, &plan_rows);
        let mut plan_key = key.clone();
        if n > 0 {
            let first = &own[0].rows[0];
            plan_key.plan = format!("{} {}", first.value(), first.unit());
        }
        if let Some(series) = series_of(plan_key, &plan_rows, reference, &unit) {
            found.push(series);
        }
    }
    let charged: HashSet<&str> = found
        .iter()
        .flat_map(|series: &Series| series.history.iter().map(|row| row.txn_id.as_str()))
        .collect();
    let others: Vec<usize> = found
        .iter()
        .map(|series| {
            rows.iter()
                .filter(|row| {
                    !charged.contains(row.txn_id.as_str())
                        && series.first_date() <= row.date
                        && row.date <= series.last_date()
                })
                .count()
        })
        .collect();
    let mut kept = Vec::new();
    for (mut series, other_rows) in found.into_iter().zip(others) {
        series.other_rows = other_rows;
        if marked.contains(&series.series_id)
            || (series.other_rows <= series.count() && !shopping(series.category.as_deref()))
        {
            kept.push(series);
        }
    }
    kept
}

/// Every series of the groups, ordered by entity, payee and direction.
fn find_series(
    groups: &HashMap<Key, Rows>,
    marked: &HashSet<String>,
) -> Result<Vec<Series>, String> {
    let mut keys: Vec<&Key> = groups.keys().collect();
    keys.sort_by(|a, b| (&a.payee, a.direction).cmp(&(&b.payee, b.direction)));
    let mut found: Vec<Series> = Vec::new();
    let mut seen: HashMap<String, Key> = HashMap::new();
    for key in keys {
        for series in find_all(key, &groups[key], marked) {
            let other = seen
                .entry(series.series_id.clone())
                .or_insert_with(|| series.key.clone());
            if *other != series.key {
                return Err(format!(
                    "{} is the ID of {} and of {}",
                    series.series_id,
                    key_repr(other),
                    key_repr(&series.key)
                ));
            }
            found.push(series);
        }
    }
    found.sort_by(|a, b| {
        (
            &a.entity,
            &a.key.payee,
            a.key.direction,
            &a.key.plan,
            &a.currency,
        )
            .cmp(&(
                &b.entity,
                &b.key.payee,
                b.key.direction,
                &b.key.plan,
                &b.currency,
            ))
    });
    Ok(found)
}

fn key_repr(key: &Key) -> String {
    format!(
        "Key(payee='{}', direction='{}', plan='{}')",
        key.payee, key.direction, key.plan
    )
}

/// Set the reasons a series is uncertain (`detect.assess`): the codes only.
fn assess(found: &mut Series) {
    let mut reasons = Vec::new();
    let cadence = found.cadence;
    if !found.key.payee.chars().any(char::is_alphabetic) {
        reasons.push("id_payee");
    }
    if found.count() < FEW {
        reasons.push("few_charges");
    }
    let cash = found.history.iter().any(|row| {
        row.bank_tx_code
            .as_deref()
            .is_some_and(|code| code.split('-').any(|part| part == "CWDL"))
    });
    if cash {
        reasons.push("cash_withdrawal");
    }
    if found.other_rows * 2 >= found.count() {
        reasons.push("other_rows");
    }
    let since = found.last_date().plus(-SPREAD_DAYS);
    let recent: Vec<Decimal> = found
        .history
        .iter()
        .filter(|row| row.date >= since && row.unit() == found.currency)
        .map(|row| row.value())
        .collect();
    if let (Some(low), Some(high)) = (recent.iter().min(), recent.iter().max()) {
        if !low.is_zero() && *high > *low * spread_limit() {
            reasons.push("amount_spread");
        }
    }
    let found_gaps = gaps(&dates_of(&found.history));
    if !found_gaps.is_empty() && outside(&found_gaps, cadence) * 3 > found_gaps.len() {
        reasons.push("irregular");
    }
    found.uncertain = reasons;
}

// Merchants (`recurring.merchants`) ---------------------------------------------------------

const PROCESSORS: [&str; 40] = [
    "sumup",
    "zettle",
    "zettle_",
    "iz",
    "ztl",
    "sq",
    "paypal",
    "paypal_",
    "paddle.net",
    "paddlenet",
    "lsp",
    "tst",
    "mol",
    "mollie",
    "fs",
    "dri",
    "riverty",
    "www.riverty.com",
    "bank",
    "sa",
    "klarna",
    "pay.nl",
    "uzr",
    "edk",
    "pyd",
    "nyx",
    "spc",
    "hso",
    "hsa",
    "hds",
    "sp",
    "zlr",
    "spo",
    "sou",
    "bkg",
    "tm",
    "log",
    "amz",
    "eb",
    "ms",
];
const MORE_PROCESSORS: [&str; 3] = ["et", "google", "riverty bank sa"];
const PHRASES: [&str; 2] = [
    "gesellschaft mit beschränkter haftung",
    "gesellschaft mit beschraenkter haftung",
];
const LEGAL: [&str; 11] = [
    "inc",
    "incorporated",
    "gmbh",
    "ltd",
    "limited",
    "llc",
    "ag",
    "bv",
    "corp",
    "se",
    "sarl",
];
const CITIES: [&str; 31] = [
    "hamburg",
    "oakville",
    "amsterdam",
    "dublin",
    "berlin",
    "munich",
    "münchen",
    "muenchen",
    "frankfurt",
    "cologne",
    "köln",
    "london",
    "paris",
    "luxembourg",
    "vienna",
    "wien",
    "zurich",
    "zürich",
    "stockholm",
    "copenhagen",
    "lisbon",
    "madrid",
    "lisboa",
    "barcelona",
    "singapore",
    "sydney",
    "melbourne",
    "brisbane",
    "toronto",
    "cork",
    "seattle",
];
const COUNTRIES: [&str; 13] = [
    "de", "us", "usa", "nl", "ie", "gb", "uk", "au", "ca", "fr", "lu", "at", "ch",
];
const TWO_WORD_CITIES: [&str; 2] = ["san francisco", "new york"];

fn is_processor(text: &str) -> bool {
    PROCESSORS.contains(&text) || MORE_PROCESSORS.contains(&text)
}

/// `str.casefold`, as far as Rust's tables give it.
fn casefold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            'ß' | 'ẞ' => folded.push_str("ss"),
            'ſ' => folded.push('s'),
            'ς' => folded.push('σ'),
            _ => folded.extend(c.to_lowercase()),
        }
    }
    folded
}

fn squashed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The merchant's part of a payee with a star (`merchants._star`).
fn star(text: &str) -> String {
    let mut text = text.to_string();
    for _ in 0..3 {
        let Some(at) = text.find('*') else {
            return text;
        };
        let before = text[..at].trim().to_string();
        let after = text[at + 1..].trim().to_string();
        if before.is_empty() {
            text = after; // a leading star
        } else if is_processor(&before) && !after.is_empty() {
            text = after;
        } else if before.chars().count() == 1 {
            return before + &after; // "E*TRADE"
        } else {
            return before;
        }
    }
    text
}

/// The name of a token that is a domain: `^(?P<name>[^\W_][\w-]*)\.[a-z]{1,4}$`.
fn domain(token: &str) -> Option<&str> {
    let (name, ending) = token.rsplit_once('.')?;
    if ending.is_empty() || ending.len() > 4 || !ending.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let mut chars = name.chars();
    let first = chars.next()?;
    if !first.is_alphanumeric() || !chars.all(|c| is_word(c) || c == '-') {
        return None;
    }
    Some(name)
}

/// The merchant name of a payee (`merchants.normalise`).
fn normalise(payee: &str) -> String {
    let folded = squashed(&casefold(payee));
    let mut text = star(&folded);
    let starred = text.clone();
    for phrase in PHRASES {
        text = text.replace(phrase, " ");
    }
    let mut tokens: Vec<String> = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let token = token.strip_prefix("www.").unwrap_or(token);
        if token.is_empty() || token.starts_with("http") || token.starts_with("www") {
            continue;
        }
        let token = domain(token.trim_end_matches('.')).unwrap_or(token);
        let spaced: String = token
            .chars()
            .map(|c| {
                if c == '_' || !(is_word(c) || c.is_whitespace()) {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        tokens.extend(spaced.split_whitespace().map(str::to_string));
    }
    tokens
        .retain(|t| !LEGAL.contains(&t.as_str()) && t.chars().filter(|c| is_digit(*c)).count() < 3);
    tokens.retain(|t| !t.chars().all(is_digit));
    // Drop the city and country words that end the name; one word always stays.
    while tokens.len() > 1 {
        let two = tokens[tokens.len() - 2..].join(" ");
        let last = tokens[tokens.len() - 1].as_str();
        if tokens.len() > 2 && TWO_WORD_CITIES.contains(&two.as_str()) {
            tokens.truncate(tokens.len() - 2);
        } else if CITIES.contains(&last) || COUNTRIES.contains(&last) {
            tokens.truncate(tokens.len() - 1);
        } else {
            break;
        }
    }
    let mut unique: Vec<String> = Vec::new();
    for token in tokens {
        if !unique.contains(&token) {
            unique.push(token);
        }
    }
    let name = unique.join(" ");
    if !name.is_empty() {
        name
    } else if !starred.is_empty() {
        starred
    } else {
        folded
    }
}

/// The regexes of `merchants.yaml`, in file order (`merchants.Aliases`).
struct Merchants {
    compiled: Vec<(PyRegex, String)>,
    known: HashMap<String, String>,
}

impl Merchants {
    fn new(patterns: &[(String, String)]) -> Result<Self, String> {
        let mut compiled = Vec::new();
        for (pattern, name) in patterns {
            let regex = compile_search(pattern)
                .map_err(|e| format!("merchants: {pattern:?} cannot be evaluated: {e}"))?;
            compiled.push((regex, name.clone()));
        }
        Ok(Self {
            compiled,
            known: HashMap::new(),
        })
    }

    fn merchant(&mut self, payee: &str) -> Result<String, String> {
        if let Some(found) = self.known.get(payee) {
            return Ok(found.clone());
        }
        let name = normalise(payee);
        let mut found = name.clone();
        for (pattern, merchant) in &self.compiled {
            let matched = pattern
                .is_match(&name)
                .map_err(|e| format!("merchants: a pattern cannot be evaluated: {e}"))?;
            if matched {
                found.clone_from(merchant);
                break;
            }
        }
        self.known.insert(payee.to_string(), found.clone());
        Ok(found)
    }
}

// Bills (`recurring.bills`) ------------------------------------------------------------------

/// True when the category matches a pattern, or an account below one.
fn is_bill(category: Option<&str>, patterns: &[String]) -> bool {
    let Some(category) = category.filter(|c| !c.is_empty()) else {
        return false;
    };
    let parts: Vec<&str> = category.split(':').collect();
    patterns.iter().any(|pattern| {
        let wanted: Vec<&str> = pattern.split(':').collect();
        if parts.len() < wanted.len() {
            return false;
        }
        let head = wanted.iter().zip(&parts).all(|(want, part)| {
            if *want == "*" {
                !part.is_empty()
            } else {
                want == part
            }
        });
        head && (parts.len() == wanted.len() || !parts[wanted.len()..].join(":").is_empty())
    })
}

/// What the latest kind mark of the series says (`detect.latest(kind=True)`).
fn latest_kind<'a>(marks: &'a [Mark], series_id: &str) -> Option<&'a str> {
    let mut own: Vec<&Mark> = marks
        .iter()
        .filter(|mark| mark.series_id == series_id && mark.action == KIND)
        .collect();
    own.sort_by_key(|mark| (mark.date, mark.order));
    let said = own.last()?.value.as_str();
    if said == "restore" || said == "category" {
        None
    } else {
        Some(said)
    }
}

// Rows of the ledger (`recurring.rows`) ------------------------------------------------------

fn meta<'a>(metadata: &'a [(String, MetaValueData)], key: &str) -> Option<&'a MetaValueData> {
    metadata.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn meta_text<'a>(metadata: &'a [(String, MetaValueData)], key: &str) -> Option<&'a str> {
    match meta(metadata, key) {
        Some(MetaValueData::String(text)) => Some(text),
        _ => None,
    }
}

/// `Equity:[^:]+:(OwnerContributions|OwnerDrawings|BusinessFunding)`
fn entity_equity(account: &str) -> bool {
    let parts: Vec<&str> = account.split(':').collect();
    parts.len() == 3
        && parts[0] == "Equity"
        && !parts[1].is_empty()
        && ["OwnerContributions", "OwnerDrawings", "BusinessFunding"].contains(&parts[2])
}

/// `(Expenses|Income):[^:]+:Uncategorised`
fn uncategorised(account: &str) -> bool {
    let parts: Vec<&str> = account.split(':').collect();
    parts.len() == 3
        && (parts[0] == "Expenses" || parts[0] == "Income")
        && !parts[1].is_empty()
        && parts[2] == "Uncategorised"
}

fn number_of(txn: &TransactionData, index: usize) -> Decimal {
    txn.postings[index]
        .units
        .as_ref()
        .and_then(|units| dec(&units.number))
        .unwrap_or(Decimal::ZERO)
}

/// The entry's category: the account of its largest posting that is not equity.
fn category_of(txn: &TransactionData, bank: usize) -> Option<&str> {
    let others: Vec<usize> = (0..txn.postings.len()).filter(|&i| i != bank).collect();
    let mut own: Vec<usize> = others
        .iter()
        .copied()
        .filter(|&i| !entity_equity(&txn.postings[i].account))
        .collect();
    if own.is_empty() {
        own = others;
    }
    let mut best = *own.first()?;
    for &i in &own[1..] {
        if number_of(txn, i).abs() > number_of(txn, best).abs() {
            best = i; // the first of equal ones stays
        }
    }
    Some(&txn.postings[best].account)
}

/// `Card transaction of -?(?P<number>[\d,]+(?:\.\d+)?) (?P<currency>[A-Z]{3})\b`
fn card(narration: &str) -> Option<(Decimal, String)> {
    const LEAD: &str = "Card transaction of ";
    let mut from = 0;
    while let Some(at) = narration[from..].find(LEAD) {
        let rest = &narration[from + at + LEAD.len()..];
        from += at + LEAD.len();
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let whole = rest
            .find(|c: char| !(c.is_ascii_digit() || c == ','))
            .unwrap_or(rest.len());
        if whole == 0 {
            continue;
        }
        let mut end = whole;
        if let Some(fraction) = rest[whole..].strip_prefix('.') {
            let digits = fraction
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(fraction.len());
            if digits > 0 {
                end = whole + 1 + digits;
            }
        }
        let Some(tail) = rest[end..].strip_prefix(' ') else {
            continue;
        };
        let code: String = tail.chars().take(3).collect();
        if code.len() != 3 || !code.chars().all(|c| c.is_ascii_uppercase()) {
            continue;
        }
        if tail[3..].chars().next().is_some_and(is_word) {
            continue;
        }
        // The first match decides, as `re.search`: a number that is none gives no charge.
        return dec(&rest[..end].replace(',', "")).map(|number| (number, code));
    }
    None
}

/// The charge's own amount and currency, when the bank gives it (`rows.charge`).
fn charge(txn: &TransactionData) -> Option<(Decimal, String)> {
    if let Some(MetaValueData::Amount(original)) = meta(&txn.metadata, "original_amount") {
        if let Some(number) = dec(&original.number).filter(|n| !n.is_zero()) {
            return Some((number.abs(), original.currency.clone()));
        }
    }
    card(&txn.narration)
}

struct Lookups<'a> {
    banks: HashSet<&'a str>,
    payees: &'a HashMap<String, String>,
    merchants: Merchants,
}

/// The group and the row of one transaction, or None (`rows.keyed` and `rows.row`).
fn row_of(
    date: Day,
    txn: &TransactionData,
    lookups: &mut Lookups,
) -> Result<Option<(Key, Row)>, String> {
    let Some(txn_id) = meta_text(&txn.metadata, TXN_ID) else {
        return Ok(None);
    };
    let source = meta_text(&txn.metadata, "category_source");
    if source == Some("transfer") || meta_text(&txn.metadata, "source") == Some("cash") {
        return Ok(None);
    }
    if txn.postings.iter().any(|p| p.account.ends_with(":Transit")) {
        return Ok(None);
    }
    let Some(payee_key) = meta_text(&txn.metadata, "payee_key").filter(|key| !key.is_empty())
    else {
        return Ok(None);
    };
    let canonical = lookups
        .payees
        .get(payee_key)
        .map_or(payee_key, String::as_str);
    if canonical.is_empty() {
        return Ok(None);
    }
    let payee = lookups.merchants.merchant(canonical)?;
    if payee.is_empty() {
        return Ok(None);
    }
    let on_bank: Vec<usize> = (0..txn.postings.len())
        .filter(|&i| lookups.banks.contains(txn.postings[i].account.as_str()))
        .collect();
    let [bank] = on_bank[..] else {
        return Ok(None);
    };
    let number = number_of(txn, bank);
    if number.is_zero() {
        return Ok(None);
    }
    let direction = if number > Decimal::ZERO { "in" } else { "out" };
    let posting = &txn.postings[bank];
    let category = category_of(txn, bank);
    let (price, price_currency) = match charge(txn) {
        Some((number, currency)) => (Some(number), currency),
        None => (None, String::new()),
    };
    let row = Row {
        date,
        amount: number.abs(),
        currency: posting
            .units
            .as_ref()
            .map(|units| units.currency.clone())
            .unwrap_or_default(),
        txn_id: txn_id.to_string(),
        bank_tx_code: meta_text(&txn.metadata, "bank_tx_code").map(str::to_string),
        entity: entity_of(category.unwrap_or(&posting.account)).to_string(),
        categorised: meta(&txn.metadata, "category_source").is_some(),
        category: if txn.postings.iter().any(|p| uncategorised(&p.account)) {
            None
        } else {
            category.map(str::to_string)
        },
        account: posting.account.clone(),
        name: txn.payee.clone().unwrap_or_default(),
        price,
        price_currency,
    };
    let key = Key {
        payee,
        direction,
        plan: String::new(),
    };
    Ok(Some((key, row)))
}

/// beancount `prices.build_price_map`: (base, quote) to the prices, oldest first.
fn price_map(directives: &[DirectiveWrapper]) -> HashMap<(String, String), Vec<(Day, Decimal)>> {
    let mut order: Vec<(String, String)> = Vec::new();
    let mut found: HashMap<(String, String), Vec<(Day, Decimal)>> = HashMap::new();
    for wrapper in directives {
        let DirectiveData::Price(price) = &wrapper.data else {
            continue;
        };
        let (Some(date), Some(rate)) = (Day::parse(&wrapper.date), dec(&price.amount.number))
        else {
            continue;
        };
        let pair = (price.currency.clone(), price.amount.currency.clone());
        if !found.contains_key(&pair) {
            order.push(pair.clone());
        }
        found.entry(pair).or_default().push((date, rate));
    }
    // A pair priced both ways: the way with fewer prices is inverted into the other.
    let inversed: Vec<(String, String)> = order
        .iter()
        .filter(|(base, quote)| found.contains_key(&(quote.clone(), base.clone())))
        .cloned()
        .collect();
    for (base, quote) in inversed {
        let forward = found
            .get(&(base.clone(), quote.clone()))
            .map_or(0, Vec::len);
        let backward = found
            .get(&(quote.clone(), base.clone()))
            .map_or(0, Vec::len);
        let remove = if forward < backward {
            (base, quote)
        } else {
            (quote, base)
        };
        let removed = found.remove(&remove).unwrap_or_default();
        order.retain(|pair| *pair != remove);
        let inverted: Vec<(Day, Decimal)> = removed
            .into_iter()
            .filter(|(_, rate)| !rate.is_zero())
            .map(|(date, rate)| (date, div(Decimal::ONE, rate)))
            .collect();
        let keep = (remove.1, remove.0);
        if !found.contains_key(&keep) {
            order.push(keep.clone());
        }
        found.entry(keep).or_default().extend(inverted);
    }
    // Sorted by date; of the prices of one day the last stays.
    for prices in found.values_mut() {
        prices.sort_by_key(|(date, _)| *date);
        let mut unique: Vec<(Day, Decimal)> = Vec::with_capacity(prices.len());
        for price in prices.drain(..) {
            if unique.last().is_some_and(|(date, _)| *date == price.0) {
                unique.pop();
            }
            unique.push(price);
        }
        *prices = unique;
    }
    for (base, quote) in order {
        let inverted: Vec<(Day, Decimal)> = found[&(base.clone(), quote.clone())]
            .iter()
            .filter(|(_, rate)| !rate.is_zero())
            .map(|(date, rate)| (*date, div(Decimal::ONE, *rate)))
            .collect();
        found.insert((quote, base), inverted);
    }
    found
}

/// The rows, those without their own amount in EUR when the rows are in more than one
/// currency (`rows.in_eur`).
fn in_eur(rows: Rows, prices: &HashMap<(String, String), Vec<(Day, Decimal)>>) -> Rows {
    let units: HashSet<&str> = rows.iter().map(|row| row.unit()).collect();
    if units.len() < 2 {
        return rows;
    }
    rows.iter()
        .map(|row| {
            if row.price.is_some() || row.currency == EUR {
                return Rc::clone(row);
            }
            let rate = prices
                .get(&(row.currency.clone(), EUR.to_string()))
                .and_then(|list| {
                    let index = list.partition_point(|(date, _)| *date <= row.date);
                    index.checked_sub(1).map(|i| list[i].1)
                });
            match rate {
                Some(rate) => {
                    let mut priced = (**row).clone();
                    priced.price = Some(quantize_to(row.amount * rate, 2));
                    priced.price_currency = EUR.to_string();
                    Rc::new(priced)
                }
                None => Rc::clone(row),
            }
        })
        .collect()
}

/// The marks of the ledger, in ledger order (`store.marks`).
fn marks_of(directives: &[DirectiveWrapper]) -> Vec<Mark> {
    let mut found = Vec::new();
    for (order, wrapper) in directives.iter().enumerate() {
        let DirectiveData::Custom(custom) = &wrapper.data else {
            continue;
        };
        if custom.custom_type != MARK_TYPE {
            continue;
        }
        let Some(date) = Day::parse(&wrapper.date) else {
            continue;
        };
        let text = |value: &MetaValueData| match value {
            MetaValueData::String(text) => Some(text.clone()),
            _ => None,
        };
        let values: Vec<Option<String>> = custom.values.iter().map(text).collect();
        match &values[..] {
            [Some(action), Some(id)] if ACTIONS.contains(&action.as_str()) => found.push(Mark {
                date,
                action: action.clone(),
                series_id: id.clone(),
                order,
                value: String::new(),
            }),
            [Some(action), Some(id), Some(kind)]
                if action == KIND && KINDS.contains(&kind.as_str()) =>
            {
                found.push(Mark {
                    date,
                    action: KIND.to_string(),
                    series_id: id.clone(),
                    order,
                    value: kind.clone(),
                });
            }
            _ => {}
        }
    }
    found
}

// The plugin ---------------------------------------------------------------------------------

/// The plugin's config: what bookkeeper reads from the YAML files of the ledger.
#[derive(Debug, Default, Deserialize)]
struct Config {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    banks: Vec<String>,
    #[serde(default)]
    payees: HashMap<String, String>,
    #[serde(default)]
    merchants: Vec<(String, String)>,
    #[serde(default)]
    names: HashMap<String, String>,
    #[serde(default)]
    bills: Vec<String>,
}

fn text(value: &str) -> MetaValueData {
    MetaValueData::String(value.to_string())
}

fn number(value: impl ToString) -> MetaValueData {
    MetaValueData::Number(value.to_string())
}

fn amount(value: Decimal, currency: &str) -> MetaValueData {
    MetaValueData::Amount(AmountData {
        number: value.to_string(),
        currency: currency.to_string(),
    })
}

/// The entry of one series (`plugins.recurring.entry_of`).
fn entry_of(series: &Series, marks: &[Mark], config: &Config) -> DirectiveWrapper {
    let (kind, kind_source) = match latest_kind(marks, &series.series_id) {
        Some(marked) => (marked, "mark"),
        None if is_bill(series.category.as_deref(), &config.bills) => ("bill", "category"),
        None => ("subscription", "category"),
    };
    let cadence = series.cadence;
    let anchor = series.anchor();
    let values = series.values();
    // `min` and `max` of Python: the first of equal ones.
    let least = values
        .iter()
        .fold(None, |best: Option<Decimal>, v| match best {
            Some(b) if b <= *v => Some(b),
            _ => Some(*v),
        });
    let most = values
        .iter()
        .fold(None, |best: Option<Decimal>, v| match best {
            Some(b) if b >= *v => Some(b),
            _ => Some(*v),
        });
    let found: Vec<(&str, Option<MetaValueData>)> = vec![
        ("series_id", Some(text(&series.series_id))),
        ("merchant", Some(text(&series.key.payee))),
        ("direction", Some(text(series.key.direction))),
        (
            "plan",
            Some(&series.key.plan)
                .filter(|p| !p.is_empty())
                .map(|p| text(p)),
        ),
        (
            "name",
            Some(text(
                config.names.get(&series.key.payee).unwrap_or(&series.name),
            )),
        ),
        ("bank_name", Some(text(&series.bank_name))),
        ("entity", Some(text(&series.entity))),
        ("category", series.category.as_deref().map(text)),
        ("account", Some(text(&series.account))),
        ("kind", Some(text(kind))),
        ("kind_source", Some(text(kind_source))),
        ("cadence", Some(text(cadence.name))),
        ("anchor_day", anchor.map(number)),
        ("amount", Some(amount(series.amount, &series.currency))),
        ("amount_min", least.map(|v| amount(v, &series.currency))),
        ("amount_max", most.map(|v| amount(v, &series.currency))),
        (
            "price_before",
            series
                .previous_amount
                .and_then(|value| series.previous.last().map(|row| amount(value, row.unit()))),
        ),
        (
            "price_changed_on",
            series
                .price_changed_on
                .map(|day| MetaValueData::Date(day.iso())),
        ),
        (
            "price_settling",
            series.changing.then_some(MetaValueData::Bool(true)),
        ),
        (
            "first_date",
            Some(MetaValueData::Date(series.first_date().iso())),
        ),
        (
            "last_date",
            Some(MetaValueData::Date(series.last_date().iso())),
        ),
        (
            "next_date",
            Some(MetaValueData::Date(
                cadence.due(series.last_date(), anchor).iso(),
            )),
        ),
        ("charges", Some(number(series.count()))),
        ("current_charges", Some(number(series.charges.len()))),
        ("previous_charges", Some(number(series.previous.len()))),
        ("median_interval", Some(number(series.median_interval))),
        ("other_rows", Some(number(series.other_rows))),
        (
            "confidence",
            Some(text(if series.uncertain.is_empty() {
                "likely"
            } else {
                "uncertain"
            })),
        ),
        (
            "uncertain",
            Some(series.uncertain.join(" "))
                .filter(|codes| !codes.is_empty())
                .map(|codes| text(&codes)),
        ),
    ];
    let metadata = found
        .into_iter()
        .filter_map(|(key, value)| value.map(|v| (key.to_string(), v)))
        .collect();
    DirectiveWrapper {
        directive_type: "custom".to_string(),
        date: series.last_date().iso(),
        filename: Some(SOURCE.to_string()),
        lineno: Some(0),
        data: DirectiveData::Custom(CustomData {
            custom_type: TYPE.to_string(),
            values: vec![text(&series.series_id)],
            metadata,
        }),
    }
}

/// The series of the directives (`plugins.recurring.detected`).
fn detected(
    directives: &[DirectiveWrapper],
    config: &Config,
) -> Result<(Vec<Series>, Vec<Mark>), String> {
    let mut lookups = Lookups {
        banks: config.banks.iter().map(String::as_str).collect(),
        payees: &config.payees,
        merchants: Merchants::new(&config.merchants)?,
    };
    let prices = price_map(directives);
    let mut groups: HashMap<Key, Rows> = HashMap::new();
    for wrapper in directives {
        let DirectiveData::Transaction(txn) = &wrapper.data else {
            continue;
        };
        let Some(date) = Day::parse(&wrapper.date) else {
            continue;
        };
        if let Some((key, row)) = row_of(date, txn, &mut lookups)? {
            groups.entry(key).or_default().push(Rc::new(row));
        }
    }
    let groups: HashMap<Key, Rows> = groups
        .into_iter()
        .map(|(key, rows)| (key, in_eur(rows, &prices)))
        .collect();
    let marks = marks_of(directives);
    let marked: HashSet<String> = marks.iter().map(|mark| mark.series_id.clone()).collect();
    let mut found = find_series(&groups, &marked)?;
    for series in &mut found {
        assess(series);
    }
    Ok((found, marks))
}

fn failed(len: usize, message: String, as_python: bool) -> PluginOutput {
    let error = PluginError::error(message).at(SOURCE, 0);
    PluginOutput {
        ops: (0..len).map(PluginOp::Keep).collect(),
        errors: vec![if as_python {
            error
        } else {
            error.mark_failed()
        }],
    }
}

/// The plugin entry point.
pub fn process(input: PluginInput) -> PluginOutput {
    let len = input.directives.len();
    let Some(path) = input.config.as_deref().filter(|path| !path.is_empty()) else {
        let message = "recurring: give the path of the config file as the plugin's config";
        return failed(len, message.to_string(), false);
    };
    let config: Config = match std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|content| serde_json::from_str(&content).map_err(|e| e.to_string()))
    {
        Ok(config) => config,
        Err(e) => return failed(len, format!("recurring: {path}: {e}"), false),
    };
    if let Some(message) = &config.error {
        return failed(len, message.clone(), true);
    }
    let (found, marks) = match detected(&input.directives, &config) {
        Ok(result) => result,
        Err(e) => return failed(len, format!("recurring series: {e}"), true),
    };
    let mut links: HashMap<&str, &str> = HashMap::new();
    for series in &found {
        for row in &series.history {
            links.insert(&row.txn_id, &series.series_id);
        }
    }
    let mut ops = Vec::with_capacity(len + found.len());
    for (i, wrapper) in input.directives.iter().enumerate() {
        let link = match &wrapper.data {
            DirectiveData::Transaction(txn) => meta_text(&txn.metadata, TXN_ID)
                .and_then(|txn_id| links.get(txn_id))
                .filter(|link| !txn.links.iter().any(|l| l == **link)),
            _ => None,
        };
        match link {
            Some(link) => {
                let mut changed = wrapper.clone();
                if let DirectiveData::Transaction(txn) = &mut changed.data {
                    txn.links.push((*link).to_string());
                }
                ops.push(PluginOp::Modify(i, changed));
            }
            None => ops.push(PluginOp::Keep(i)),
        }
    }
    for series in &found {
        ops.push(PluginOp::Insert(entry_of(series, &marks, &config)));
    }
    PluginOutput {
        ops,
        errors: Vec::new(),
    }
}

/// Plugin that detects the recurring series of a ledger.
pub struct RecurringPlugin;

impl NativePlugin for RecurringPlugin {
    fn name(&self) -> &'static str {
        "recurring"
    }

    fn description(&self) -> &'static str {
        "Detect recurring series: one custom entry per series, a link on each charge"
    }

    fn process(&self, input: PluginInput) -> PluginOutput {
        process(input)
    }
}

impl RegularPlugin for RecurringPlugin {}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // Two blocks.
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    // The expected values are those of the Python reference.
    #[test]
    fn the_series_id_is_pythons() {
        let key = |payee: &str, direction: &'static str, plan: &str| Key {
            payee: payee.to_string(),
            direction,
            plan: plan.to_string(),
        };
        assert_eq!(series_id(&key("example phone", "out", "")), "r_4evjh7re");
        assert_eq!(
            series_id(&key("café \"x\"", "in", "50.00 EUR")),
            "r_jnad6fss"
        );
    }

    #[test]
    fn a_payee_cleans_to_pythons_merchant() {
        for (payee, merchant) in [
            ("Obsidian.md OAKVILLE", "obsidian"),
            ("SumUp *Cafe Müller", "cafe müller"),
            ("AMZN Mktp DE*0R4RF8JC5", "amzn mktp"),
            ("E*TRADE", "etrade"),
            ("Straße & Söhne AG Berlin", "strasse söhne"),
            ("www.example.com", "example"),
            ("The New York Times New York", "the new york times"),
            ("12345 6789", "12345 6789"),
            ("Gym-Club 24/7 Hamburg DE", "gym club"),
            ("https://shop.example.org/x", "https://shop.example.org/x"),
            ("Example Gesellschaft mit beschränkter Haftung", "example"),
            ("*Leading star", "leading star"),
            ("a.b.c. ltd", "a b c"),
        ] {
            assert_eq!(normalise(payee), merchant, "{payee}");
        }
    }

    #[test]
    fn dates_round_trip_and_step_by_month() {
        let day = Day::parse("2024-01-31").unwrap();
        assert_eq!(day.iso(), "2024-01-31");
        assert_eq!(in_month(day, 1, 31).iso(), "2024-02-29");
        assert_eq!(in_month(day, 13, 31).iso(), "2025-02-28");
        assert_eq!(in_month(day, -1, 31).iso(), "2023-12-31");
        assert_eq!(Day::parse("1970-01-01"), Some(Day(0)));
        assert_eq!(Day::parse("2024-02-30"), None);
        let monthly = &CADENCES[1];
        assert_eq!(monthly.due(day, Some(31)).iso(), "2024-02-29");
        assert_eq!(
            monthly
                .due(Day::parse("2024-02-29").unwrap(), Some(31))
                .iso(),
            "2024-03-31"
        );
    }

    #[test]
    fn a_bill_pattern_matches_the_account_and_those_below() {
        let patterns = vec!["Expenses:*:Rent".to_string()];
        assert!(is_bill(Some("Expenses:Personal:Rent"), &patterns));
        assert!(is_bill(Some("Expenses:Personal:Rent:Flat"), &patterns));
        assert!(!is_bill(Some("Expenses:Personal:Rents"), &patterns));
        assert!(!is_bill(Some("Expenses:Rent"), &patterns));
        assert!(!is_bill(None, &patterns));
    }

    #[test]
    fn a_card_text_gives_the_charge() {
        let found = card("Card transaction of 1,234.50 USD issued by Example");
        assert_eq!(
            found.map(|(n, c)| (n.to_string(), c)),
            Some(("1234.50".to_string(), "USD".to_string()))
        );
        assert!(card("Card transaction of 20.00 USDX").is_none());
        assert!(card("no card").is_none());
    }
}
