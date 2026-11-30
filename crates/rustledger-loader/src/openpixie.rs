//! openpixie fork only (`OPENPIXIE.md`): what `rledger dump` needs from the
//! loader that upstream does not keep.

use crate::LedgerError;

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
/// units that are written and positive, made `{EUR}`: a cost to solve from
/// the balance.
///
/// The parser reads a left-out part as zero, so rledger weighs the cost
/// as written. Beancount solves the part from the balance (`interpolate_group`,
/// `COST_TOTAL` or `COST_PER`), and the per-unit cost it then books is the
/// weight over the units, which is what rledger books for `{EUR}`. The
/// written part is found in the posting's text. For negative units (a
/// reduction) Beancount's solved cost is not the weight over the units, and
/// the cost is left as written.
fn solve_compound_parts(txn: &mut rustledger_core::Transaction, source_map: &crate::SourceMap) {
    use rustledger_core::{CostNumber, IncompleteAmount};
    for posting in &mut txn.postings {
        let Some(cost) = posting.value.cost.as_deref() else {
            continue;
        };
        if !matches!(cost.number, Some(CostNumber::Compound { .. })) || cost.currency.is_none() {
            continue;
        }
        if !matches!(&posting.value.units, Some(IncompleteAmount::Complete(a)) if a.number.is_sign_positive() && !a.number.is_zero())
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

/// What Beancount does with a transaction booking refused, in Beancount
/// mode; `false` (upstream's handling) otherwise or for another failure.
///
/// Beancount books a transaction one currency group at a time
/// (`booking_full._book`):
///
/// - more than one auto-posting is a categorisation error: the transaction
///   is left out, and the error is at the second auto-posting;
/// - a reduction error (no lot, more than one lot, too few units) leaves out
///   the postings of that currency group, at the transaction's line;
/// - more than one missing number in a group leaves out that group, at the
///   first posting with a missing number.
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
    use rustledger_core::{Currency, IncompleteAmount, Posting};
    if !rustledger_core::openpixie::beancount_mode() {
        return false;
    }
    let (txn_span, file_id) = place;
    let push = |errors: &mut Vec<crate::LedgerError>, span: rustledger_core::Span| {
        let mut err = crate::LedgerError::error(code, error.diagnostic_message(txn))
            .with_source_span((span.start, span.end), file_id);
        if let Some(location) = source_map.locate(file_id, span.start) {
            // Validation may have reported this failure already (an E3002 for
            // two elided postings): one error for one cause, as in Beancount.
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
    };
    let autos: Vec<usize> = (0..txn.postings.len())
        .filter(|&i| txn.postings[i].value.units.is_none() && txn.postings[i].value.price.is_none())
        .collect();
    if autos.len() > 1 {
        push(errors, txn.postings[autos[1]].span);
        txn.flag = DROPPED;
        return true;
    }
    let reduction = matches!(code, "E4001" | "E4002" | "E4003");
    if !reduction && code != "E3002" {
        return false;
    }
    let Some(span) = error.posting_span(txn) else {
        return false;
    };
    let Some(failed) = txn.postings.iter().position(|p| p.span == span) else {
        return false;
    };
    // The group of a posting: its cost, price or units currency, or for a
    // cost with no currency (`{}`), the cost currency of the lots it reduces.
    let group_of = |posting: &Posting| -> Option<Currency> {
        let written = |a: Option<&IncompleteAmount>| match a? {
            IncompleteAmount::Complete(a) => Some(a.currency.clone()),
            IncompleteAmount::CurrencyOnly(c) => Some(c.clone()),
            IncompleteAmount::NumberOnly(_) => None,
        };
        if let Some(cost) = posting.cost.as_deref() {
            return cost.currency.clone().or_else(|| {
                let lots = engine.inventory(&posting.account)?;
                let mut currencies = lots
                    .positions()
                    .filter_map(|p| p.cost.as_ref().map(|c| c.currency.clone()));
                let first = currencies.next()?;
                currencies.all(|c| c == first).then_some(first)
            });
        }
        if let Some(price) = posting.price.as_deref() {
            return written(price.amount.as_ref());
        }
        written(posting.units.as_ref())
    };
    let Some(group) = group_of(&txn.postings[failed].value) else {
        return false;
    };
    let in_group: Vec<bool> = txn
        .postings
        .iter()
        .map(|p| group_of(&p.value).as_ref() == Some(&group))
        .collect();
    let error_span = if reduction {
        txn_span
    } else {
        (0..txn.postings.len())
            .find(|&i| {
                in_group[i]
                    && !matches!(
                        txn.postings[i].value.units,
                        Some(IncompleteAmount::Complete(_))
                    )
            })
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

/// [`rustledger_core::openpixie::beancount_posting_order`], by a name short
/// enough for its hook in `run_booking` to stay on one line.
pub fn posting_order(
    written: Option<&rustledger_core::Transaction>,
    txn: &mut rustledger_core::Transaction,
) {
    rustledger_core::openpixie::beancount_posting_order(written, txn);
}
