//! openpixie fork only (`OPENPIXIE.md`): what `rledger dump` needs from the
//! loader that upstream does not keep, and [`ledger_json`], the document
//! `rledger dump` writes, for a library caller.

use crate::LedgerError;

#[cfg(all(feature = "plugins", feature = "validation"))]
pub mod ledger_json;

/// Name the plugin of each error one plugin run added ([`LedgerError::plugin`]).
///
/// `run` is the run so far: the length of `errors` when it started and the
/// plugin's name, `None` before the first run. Its errors are named, and
/// `run` becomes the run of `next` from now, or `None` after the last run.
pub fn next_plugin<'a>(
    errors: &mut [LedgerError],
    run: &mut Option<(usize, &'a str)>,
    next: Option<&'a str>,
) {
    if let Some((start, name)) = run.take() {
        for error in errors.iter_mut().skip(start) {
            error.plugin.get_or_insert_with(|| name.to_string());
        }
    }
    *run = next.map(|name| (errors.len(), name));
}

/// Give the metadata of `modified`, a plugin's rewrite of `original`, the
/// order of `original`'s keys, then the keys the plugin added.
///
/// A plugin's view of a directive has its metadata keys sorted (the wire
/// type, `rustledger_plugin`'s `meta_to_data`), so without this every entry a
/// plugin rewrites loses its source order, which Beancount keeps. The postings
/// too, one by one, while the plugin keeps their number.
pub fn keep_meta_order(
    original: &rustledger_core::Directive,
    modified: &mut rustledger_core::Directive,
) {
    use rustledger_core::Directive;
    reorder(original.meta(), meta_map_mut(modified));
    if let (Directive::Transaction(before), Directive::Transaction(after)) = (original, modified)
        && before.postings.len() == after.postings.len()
    {
        for (b, a) in before.postings.iter().zip(after.postings.iter_mut()) {
            reorder(&b.value.meta, &mut a.value.meta);
        }
    }
}

fn reorder(original: &rustledger_core::Metadata, meta: &mut rustledger_core::MetaMap) {
    if meta.is_empty() || original.is_empty() {
        return;
    }
    let current = meta.as_map();
    let mut ordered = rustledger_core::Metadata::default();
    for (key, _) in original {
        if let Some(value) = current.get(key) {
            ordered.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in current {
        if original.get(key).is_none() {
            ordered.insert(key.clone(), value.clone());
        }
    }
    *meta = ordered.into();
}

const fn meta_map_mut(directive: &mut rustledger_core::Directive) -> &mut rustledger_core::MetaMap {
    use rustledger_core::Directive;
    match directive {
        Directive::Transaction(d) => &mut d.meta,
        Directive::Balance(d) => &mut d.meta,
        Directive::Open(d) => &mut d.meta,
        Directive::Close(d) => &mut d.meta,
        Directive::Commodity(d) => &mut d.meta,
        Directive::Pad(d) => &mut d.meta,
        Directive::Event(d) => &mut d.meta,
        Directive::Query(d) => &mut d.meta,
        Directive::Note(d) => &mut d.meta,
        Directive::Document(d) => &mut d.meta,
        Directive::Price(d) => &mut d.meta,
        Directive::Custom(d) => &mut d.meta,
    }
}

/// The directives of `raw` in Beancount's load order, in Beancount mode
/// ([`rustledger_core::openpixie::beancount_mode`]); else `raw` as it is.
///
/// Beancount sorts by `(date, type rank, line)`, the line taken from any file,
/// and keeps the order the files were read in on a tie. The ledger JSON
/// format adds the file name (as text) after the line, so the order does not
/// depend on the order a glob lists its files. rledger keeps file order
/// instead (`canonical_sort_key`), and two same-date lots from two files then
/// enter an inventory in another order, which changes a FIFO or LIFO match.
/// The canonical sort is skipped in this mode (`Directives::sort`).
pub fn beancount_order(mut raw: crate::LoadResult) -> crate::LoadResult {
    if !rustledger_core::openpixie::beancount_mode() {
        return raw;
    }
    // Beancount runs the root file's `plugin` lines only.
    raw.plugins.retain(|plugin| plugin.file_id == 0);
    let offsets = error_offsets(&raw.errors, &raw.source_map);
    retain_parsed(&mut raw.directives, &offsets, &raw.source_map);
    for d in &mut raw.directives {
        if let rustledger_core::Directive::Transaction(txn) = &mut d.value {
            solve_compound_parts(txn, &raw.source_map);
        }
    }
    let source_map = &raw.source_map;
    let names = relative_names(source_map);
    let mut keyed: Vec<_> = std::mem::take(&mut raw.directives)
        .into_iter()
        .map(|d| {
            let (line, name) = source_map.get(usize::from(d.file_id)).map_or_else(
                || (0, String::new()),
                |file| {
                    (
                        // The line alone: `line_col` counts characters too.
                        file.line_starts()
                            .partition_point(|&start| start <= d.span.start),
                        names.get(file.id).cloned().unwrap_or_default(),
                    )
                },
            );
            let rank: i8 = match d.value {
                rustledger_core::Directive::Open(_) => -2,
                rustledger_core::Directive::Balance(_) => -1,
                rustledger_core::Directive::Document(_) => 1,
                rustledger_core::Directive::Close(_) => 2,
                _ => 0,
            };
            ((d.value.date(), rank, line, name), d)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    raw.directives = keyed.into_iter().map(|(_, d)| d).collect();
    raw
}

/// The directives as they are, in Beancount mode: [`beancount_order`] sorted
/// them already, and the canonical sort would undo it.
pub fn presorted(
    directives: &mut crate::Directives<crate::Raw>,
) -> Option<crate::Directives<crate::Sorted>> {
    rustledger_core::openpixie::beancount_mode()
        .then(|| crate::Directives::new_unchecked(std::mem::take(directives.as_vec_mut())))
}

/// Leave out each directive that holds a parse error.
///
/// Beancount leaves out an entry its grammar cannot read (an invalid token on a metadata line of a
/// `balance`, say), where rledger keeps the entry and reports the error.
/// `failures` are the load's `LoadError::ParseErrors`, taken out of `raw`.
pub fn drop_unparsed(raw: &mut crate::LoadResult, failures: &[crate::LoadError]) {
    let offsets = error_offsets(failures, &raw.source_map);
    retain_parsed(&mut raw.directives, &offsets, &raw.source_map);
}

/// The file and offset of each parse error in `errors`.
fn error_offsets(errors: &[crate::LoadError], source_map: &crate::SourceMap) -> Vec<(u16, usize)> {
    let mut offsets = Vec::new();
    for failure in errors {
        if let crate::LoadError::ParseErrors { path, errors } = failure
            && let Some(file) = source_map.get_by_path(path)
        {
            let id = u16::try_from(file.id).unwrap_or(u16::MAX);
            offsets.extend(errors.iter().map(|e| (id, e.span.start)));
        }
    }
    offsets
}

fn retain_parsed(
    directives: &mut Vec<rustledger_parser::Spanned<rustledger_core::Directive>>,
    offsets: &[(u16, usize)],
    source_map: &crate::SourceMap,
) {
    if offsets.is_empty() {
        return;
    }
    // An error on an indented line (a metadata or posting line) belongs to
    // the entry above it; an error on a line of its own (`2024-01-05 bad`) is
    // an entry Beancount could not read, and the entry before it stands.
    let body: Vec<(u16, usize)> = offsets
        .iter()
        .copied()
        .filter(|&(id, at)| {
            source_map.get(usize::from(id)).is_some_and(|file| {
                let text = file.source.as_str();
                let at = at.min(text.len());
                let line_start = text[..at].rfind('\n').map_or(0, |n| n + 1);
                text[line_start..].starts_with([' ', '\t'])
            })
        })
        .collect();
    if body.is_empty() {
        return;
    }
    directives.retain(|d| {
        !body
            .iter()
            .any(|&(id, at)| id == d.file_id && d.span.start <= at && at < d.span.end)
    });
}

/// A compound cost with a part left out, `{1.1 # EUR}` or `{# 10 EUR}`, on
/// units that are written and not zero, made `{EUR}`.
///
/// The parser reads a left-out part as zero, so rledger weighs the cost
/// as written. Beancount does not use the written part:
///
/// - on an augmentation it solves the cost from the balance
///   (`interpolate_group`, `COST_TOTAL` or `COST_PER`), and the per-unit cost
///   it then books is the weight over the units, which is what rledger books
///   for `{EUR}`;
/// - on a reduction it matches the lots as for `{EUR}`, whatever the written
///   part (`{11 # EUR}` reduces a lot at 10 EUR), and books the matched lot's
///   cost.
///
/// The written part is found in the posting's text.
fn solve_compound_parts(txn: &mut rustledger_core::Transaction, source_map: &crate::SourceMap) {
    use rustledger_core::{CostNumber, IncompleteAmount};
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
        let Some(file) = source_map.get(usize::from(posting.file_id)) else {
            continue;
        };
        let text = file.source.as_str();
        let line = text
            .get(posting.span.start..posting.span.end.min(text.len()))
            .unwrap_or("");
        let Some(inner) = line.find('{').and_then(|open| {
            line[open + 1..]
                .find('}')
                .map(|close| &line[open + 1..open + 1 + close])
        }) else {
            continue;
        };
        let Some((per, total)) = inner.split_once('#') else {
            continue;
        };
        let written = |part: &str| {
            part.trim()
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | '('))
        };
        if written(per) && written(total) {
            continue;
        }
        if let Some(cost) = posting.value.cost.as_deref_mut() {
            cost.number = None;
        }
    }
}

/// The matches of an include glob without the hidden ones, in Beancount mode.
///
/// Python's `glob` does not match a name that starts with `.` by a wildcard
/// (`x/*.bean` leaves out `x/.h.bean`). Else the matches as they are.
pub fn without_hidden(matches: Vec<std::path::PathBuf>, pattern: &str) -> Vec<std::path::PathBuf> {
    if !rustledger_core::openpixie::beancount_mode() {
        return matches;
    }
    let pattern: Vec<&str> = pattern.split(['/', '\\']).collect();
    // The components from the first one with a wildcard on.
    let Some(first) = pattern.iter().position(|part| crate::is_glob_pattern(part)) else {
        return matches;
    };
    let pattern_dots = pattern[first..].iter().any(|part| part.starts_with('.'));
    if pattern_dots {
        return matches;
    }
    matches
        .into_iter()
        .filter(|path| {
            let parts: Vec<_> = path.components().collect();
            let skip = first.saturating_sub(pattern.len().saturating_sub(parts.len()));
            !parts.iter().skip(skip).any(|part| {
                part.as_os_str().to_string_lossy().starts_with('.')
                    && !matches!(
                        part,
                        std::path::Component::CurDir | std::path::Component::ParentDir
                    )
            })
        })
        .collect()
}

/// The path of each source file relative to the root file's directory, by
/// file id, as the ledger JSON format writes it (its "Path" rule): the rest
/// of a path under the directory, else the relative path between the two
/// with their links resolved (`../x.beancount`).
fn relative_names(source_map: &crate::SourceMap) -> Vec<String> {
    use std::path::{Component, Path, PathBuf};
    let files = source_map.files();
    let Some(dir) = files.first().and_then(|f| f.opened_path.parent()) else {
        return Vec::new();
    };
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let relative = |path: &Path| -> String {
        for base in [dir, real.as_path()] {
            if let Ok(rest) = path.strip_prefix(base) {
                return rest.to_string_lossy().replace('\\', "/");
            }
        }
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let a: Vec<Component> = path.components().collect();
        let b: Vec<Component> = real.components().collect();
        let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let mut out = PathBuf::new();
        for _ in common..b.len() {
            out.push("..");
        }
        for part in &a[common..] {
            out.push(part);
        }
        out.to_string_lossy().replace('\\', "/")
    };
    files.iter().map(|f| relative(&f.opened_path)).collect()
}

/// The flag of a transaction Beancount leaves out of its entries
/// ([`beancount_failure`]), until the booking pass removes it
/// ([`is_dropped`]). No transaction of a ledger has it: a flag is a printable
/// character.
const DROPPED: char = '\0';

/// Whether `directive` is a transaction [`beancount_failure`] left out.
#[must_use]
pub const fn is_dropped(directive: &rustledger_core::Directive) -> bool {
    matches!(directive, rustledger_core::Directive::Transaction(t) if t.flag == DROPPED)
}

/// One booking error at `span` of the file `file_id`, unless validation
/// reported this failure already at that line (an E3002 for two elided
/// postings): one error for one cause, as in Beancount.
fn push_booking_error(
    errors: &mut Vec<LedgerError>,
    code: &str,
    message: String,
    span: rustledger_core::Span,
    file_id: u16,
    source_map: &crate::SourceMap,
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

/// Leave out a transaction Beancount cannot categorise, before it is
/// booked, in Beancount mode; `false` (book it) otherwise.
///
/// Beancount puts each posting in a currency group before it books
/// ([`categorise`]). A posting whose group it cannot find is a
/// categorisation error at the posting's line, and the transaction is left
/// out, also when rledger could book it (`-1 HOOL {"lot"}` on an account with
/// lots in two cost currencies). `place` is the transaction's file.
pub fn categorisation_failure(
    engine: &rustledger_booking::BookingEngine,
    txn: &mut rustledger_core::Transaction,
    file_id: u16,
    source_map: &crate::SourceMap,
    errors: &mut Vec<LedgerError>,
) -> bool {
    if !rustledger_core::openpixie::beancount_mode() || stated_groups(txn) {
        return false;
    }
    let groups = categorise(engine, txn);
    if !groups.contains(&Group::Unknown) {
        return false;
    }
    for (i, group) in groups.iter().enumerate() {
        if *group == Group::Unknown {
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
    }
    let autos: Vec<usize> = (0..groups.len())
        .filter(|&i| groups[i] == Group::Auto)
        .collect();
    if autos.len() > 1 {
        let message = "You may not have more than one auto-posting per currency".to_string();
        push_booking_error(
            errors,
            "BOOK",
            message,
            txn.postings[autos[1]].span,
            file_id,
            source_map,
        );
    }
    txn.flag = DROPPED;
    true
}

/// What Beancount does with a transaction booking refused, in Beancount
/// mode; `false` (upstream's handling) otherwise or for another failure.
///
/// Beancount books a transaction one currency group at a time
/// (`booking_full._book`):
///
/// - more than one auto-posting is a categorisation error: the transaction
///   is left out, and the error is at the second auto-posting (a posting
///   with no group is left out before booking, [`categorisation_failure`]);
/// - a reduction error (no lot, more than one lot, too few units) leaves out
///   the postings of that currency group, at the transaction's line;
/// - more than one missing number in a group leaves out that group, at the
///   first posting with a missing number. A posting that would reduce an
///   account with no position in its units against it is an augmentation to
///   Beancount: its missing cost is a missing number (`-1 HOOL {}` and an
///   auto-posting on an empty account).
///
/// The other groups are booked: the transaction is booked again without the
/// failed group and stays, with no postings when none is left. `code` is the
/// error's code, `place` the transaction's span and file.
#[allow(clippy::too_many_arguments)]
pub fn beancount_failure(
    engine: &mut rustledger_booking::BookingEngine,
    txn: &mut rustledger_core::Transaction,
    error: &rustledger_booking::BookingError,
    code: &str,
    place: (rustledger_core::Span, u16),
    source_map: &crate::SourceMap,
    errors: &mut Vec<crate::LedgerError>,
) -> bool {
    use rustledger_core::IncompleteAmount;
    if !rustledger_core::openpixie::beancount_mode() {
        return false;
    }
    let (txn_span, file_id) = place;
    let push = |errors: &mut Vec<crate::LedgerError>, span: rustledger_core::Span| {
        let message = error.diagnostic_message(txn);
        push_booking_error(errors, code, message, span, file_id, source_map);
    };
    let groups = categorise(engine, txn);
    let autos: Vec<usize> = (0..groups.len())
        .filter(|&i| groups[i] == Group::Auto)
        .collect();
    if autos.len() > 1 {
        push(errors, txn.postings[autos[1]].span);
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
    let missing_number = |posting: &rustledger_core::Posting| {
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
    let mut rest = txn.clone();
    rest.postings = txn
        .postings
        .iter()
        .zip(&in_group)
        .filter(|(_, in_group)| !**in_group)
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
    true
}

/// Whether `posting` reduces its account as Beancount decides it
/// (`Inventory.is_reduced_by`): the account holds a position in the units'
/// currency with the other sign.
fn reduces(engine: &rustledger_booking::BookingEngine, posting: &rustledger_core::Posting) -> bool {
    let Some(rustledger_core::IncompleteAmount::Complete(units)) = &posting.units else {
        return false;
    };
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
    Known(rustledger_core::Currency),
    /// No group: a categorisation error.
    Unknown,
}

/// Whether every posting of `txn` states its group or is an auto-posting:
/// [`categorise`] has nothing to find.
fn stated_groups(txn: &rustledger_core::Transaction) -> bool {
    use rustledger_core::IncompleteAmount;
    txn.postings.iter().all(|p| {
        let p = &p.value;
        let stated = |a: Option<&IncompleteAmount>| {
            matches!(
                a,
                Some(IncompleteAmount::Complete(_) | IncompleteAmount::CurrencyOnly(_))
            )
        };
        match (p.cost.as_deref(), p.price.as_deref()) {
            (Some(cost), _) if cost.currency.is_some() => true,
            (Some(_), Some(price)) => stated(price.amount.as_ref()),
            (Some(_), None) => false,
            (None, Some(price)) => stated(price.amount.as_ref()),
            (None, None) => p.units.is_none() || stated(p.units.as_ref()),
        }
    })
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
/// [`Group::Unknown`].
fn categorise(
    engine: &rustledger_booking::BookingEngine,
    txn: &rustledger_core::Transaction,
) -> Vec<Group> {
    use rustledger_core::{Currency, IncompleteAmount};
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
    let mut groups = vec![Group::Auto; txn.postings.len()];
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
            }
            None => unknown.push((i, units, cost, price)),
        }
    }
    if unknown.len() == 1 && known.len() == 1 {
        groups[unknown[0].0] = Group::Known(known[0].clone());
        return groups;
    }
    let one = |mut currencies: Vec<Currency>| {
        currencies.sort();
        currencies.dedup();
        (currencies.len() == 1).then(|| Slot::Known(currencies.remove(0)))
    };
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
    }
    groups
}

/// [`rustledger_core::openpixie::beancount_posting_order`], by a name short
/// enough for its hook in `run_booking` to stay on one line.
pub fn posting_order(
    written: Option<&rustledger_core::Transaction>,
    txn: &mut rustledger_core::Transaction,
) {
    rustledger_core::openpixie::beancount_posting_order(written, txn);
}
