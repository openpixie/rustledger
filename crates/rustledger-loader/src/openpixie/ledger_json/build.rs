//! The document of a loaded ledger (`docs/ledger-json.md`) as typed values:
//! one function per part and per entry type.

use std::collections::HashMap;
use std::path::Path;

use rustledger_core::{
    Amount, CostNumber, CostSpec, Decimal, Directive, IncompleteAmount, Metadata, NaiveDate,
    PriceKind,
};
use rustledger_parser::Spanned;

use super::paths::Paths;
use super::{
    Body, Cost, CustomValue, Entry, Error, ErrorKind, LedgerJson, Meta, MetaValue, Options,
    PartialAmount, Posting, Tie, Transaction,
};
use crate::{ErrorSeverity, Ledger, LedgerError, SourceMap};

/// The bookkeeper plugins this fork ports, by their native name: an error of
/// the port names the Python module, as Beancount names the plugin of an
/// error (`OPENPIXIE.md`).
const PORTED_PLUGINS: &[(&str, &str)] = &[
    ("entity_balance", "bookkeeper.plugins.entity_balance"),
    ("recurring", "bookkeeper.plugins.recurring"),
];

/// The document of `ledger`, loaded in Beancount mode from the root file
/// `root`, and the warnings of its load. `padding`: whether the padding
/// transactions are made (not when Beancount's pad step failed).
#[must_use]
pub fn document(ledger: &Ledger, root: &Path, padding: bool) -> LedgerJson {
    document_in(ledger, &Paths::new(root), padding)
}

/// [`document`], with the paths made relative by `paths`.
pub(super) fn document_in(ledger: &Ledger, paths: &Paths, padding: bool) -> LedgerJson {
    let writer = Writer {
        paths,
        source_map: &ledger.source_map,
        names: ledger
            .source_map
            .files()
            .iter()
            .map(|file| paths.relative_path(&file.opened_path))
            .collect(),
        lines: line_tables(&ledger.source_map),
    };
    let warnings = writer.ties(ledger);
    let diffs = balance_diffs(ledger);
    let indexed: Vec<(usize, &Spanned<Directive>)> = ledger.directives.iter().enumerate().collect();
    let mut entries = par_map(&indexed, |&(index, spanned)| {
        let place = writer.place(spanned.file_id, spanned.span.start);
        let mut entry = writer.entry(&spanned.value, &place, &diffs);
        entry.directive = Some(index);
        entry
    });
    if padding {
        entries.extend(writer.paddings(ledger));
    }
    sort_entries(&mut entries);

    let mut errors: Vec<Error> = ledger
        .errors
        .iter()
        .filter(|e| {
            e.severity == ErrorSeverity::Error
                && !rustledger_validate::is_advisory_only_code(&e.code)
        })
        .map(|e| writer.error(e))
        .collect();
    // Stable: errors with one key keep the order they were found in.
    errors.sort_by(|a, b| {
        let key = |e: &Error| {
            (
                e.filename.clone().unwrap_or_default(),
                e.lineno,
                e.kind.as_str(),
                e.plugin.clone().unwrap_or_default(),
            )
        };
        key(a).cmp(&key(b))
    });

    LedgerJson {
        entries,
        errors,
        options: options(ledger, paths),
        includes: includes(&ledger.source_map, paths),
        warnings,
    }
}

/// `f` of each item, in order, on every core for a long slice: the entries
/// of a ledger.
pub(super) fn par_map<T: Sync, U: Send>(items: &[T], f: impl Fn(&T) -> U + Sync) -> Vec<U> {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    if threads < 2 || items.len() < 4096 {
        return items.iter().map(&f).collect();
    }
    let size = items.len().div_ceil(threads);
    let f = &f;
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(size)
            .map(|chunk| scope.spawn(move || chunk.iter().map(f).collect::<Vec<U>>()))
            .collect();
        let mut out = Vec::with_capacity(items.len() + 8);
        for handle in handles {
            match handle.join() {
                Ok(part) => out.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        out
    })
}

fn partial(value: Option<&IncompleteAmount>) -> Option<PartialAmount> {
    let (number, currency) = match value? {
        IncompleteAmount::Complete(a) => (Some(a.number), Some(a.currency.to_string())),
        IncompleteAmount::NumberOnly(n) => (Some(*n), None),
        IncompleteAmount::CurrencyOnly(c) => (None, Some(c.to_string())),
    };
    Some(PartialAmount { number, currency })
}

/// The place of an entry or posting: its file and line, or none.
struct Place {
    filename: Option<String>,
    lineno: Option<i64>,
    /// The source file, for a path written in it.
    file_id: Option<u16>,
}

/// The type rank of Beancount's `SORT_ORDER`.
const fn rank(kind: &str) -> i8 {
    match kind.as_bytes() {
        b"open" => -2,
        b"balance" => -1,
        b"document" => 1,
        b"close" => 2,
        _ => 0,
    }
}

/// The entry order (`docs/ledger-json.md`, "Entry order") but its last item,
/// the compact form, which only a tie needs ([`sort_entries`]).
fn entry_key(entry: &Entry) -> (NaiveDate, i8, i64, &str) {
    (
        entry.date,
        rank(entry.type_name()),
        entry.meta.lineno.unwrap_or(0),
        entry.meta.filename.as_deref().unwrap_or(""),
    )
}

/// Sort by [`entry_key`], then the entries of one key by their compact form.
fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| entry_key(a).cmp(&entry_key(b)));
    let mut start = 0;
    while start < entries.len() {
        let end = start
            + entries[start..]
                .iter()
                .take_while(|e| entry_key(e) == entry_key(&entries[start]))
                .count();
        if end - start > 1 {
            entries[start..end]
                .sort_by_cached_key(|entry| super::json::compact(&super::write::entry(entry)));
        }
        start = end;
    }
}

/// The `diff_amount` of each failed balance, by date, account, currency and
/// asserted number.
type Diffs = HashMap<(NaiveDate, String, String, Decimal), Amount>;

fn balance_diffs(ledger: &Ledger) -> Diffs {
    ledger
        .balance_discrepancies
        .iter()
        .map(|d| {
            (
                (
                    d.date,
                    d.account.as_str().to_string(),
                    d.amount.currency.as_str().to_string(),
                    d.asserted,
                ),
                d.amount.clone(),
            )
        })
        .collect()
}

struct Writer<'a> {
    paths: &'a Paths,
    source_map: &'a SourceMap,
    /// The path of each source file, by file id.
    names: Vec<String>,
    /// The offset each line of each source file starts at, by file id.
    lines: Vec<Vec<usize>>,
}

/// The line starts of each source file, by file id.
fn line_tables(source_map: &SourceMap) -> Vec<Vec<usize>> {
    source_map
        .files()
        .iter()
        .map(|file| line_starts(file.source.as_str()))
        .collect()
}

/// The offset each line of `text` starts at.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect()
}

impl Writer<'_> {
    /// The warnings of the ties between files.
    ///
    /// One per group of entries with one Beancount sort key (date, type rank,
    /// line) in different files, with a transaction or a pad among them:
    /// Beancount books such a group in the order it read the files, the dump
    /// in the order of their names (`docs/ledger-json.md`, "Ties between
    /// files").
    fn ties(&self, ledger: &Ledger) -> Vec<Tie> {
        type Group<'n> = (Vec<&'n str>, Vec<&'static str>, bool);
        let mut groups: std::collections::BTreeMap<(NaiveDate, i8, usize), Group<'_>> =
            std::collections::BTreeMap::new();
        for spanned in &ledger.directives {
            let id = usize::from(spanned.file_id);
            let (Some(lines), Some(name)) = (self.lines.get(id), self.names.get(id)) else {
                continue;
            };
            let key = (
                spanned.value.date(),
                rank(spanned.value.type_name()),
                lines.partition_point(|&start| start <= spanned.span.start),
            );
            let group = groups.entry(key).or_default();
            if !group.0.contains(&name.as_str()) {
                group.0.push(name);
            }
            if !group.1.contains(&spanned.value.type_name()) {
                group.1.push(spanned.value.type_name());
            }
            group.2 |= matches!(spanned.value, Directive::Transaction(_) | Directive::Pad(_));
        }
        groups
            .into_iter()
            .filter(|(_, (files, _, booked))| files.len() > 1 && *booked)
            .map(|((date, _, line), (files, mut types, _))| {
                let mut files: Vec<String> = files.into_iter().map(str::to_string).collect();
                files.sort_unstable();
                types.sort_unstable();
                Tie {
                    date,
                    types,
                    line,
                    files,
                }
            })
            .collect()
    }

    /// The file and line of `offset` in file `file_id`: a source file's path
    /// as it was opened (links not resolved), or a placeholder's name.
    fn place(&self, file_id: u16, offset: usize) -> Place {
        if let Some(file) = self.source_map.get(usize::from(file_id)) {
            let line = self.lines[file.id].partition_point(|&start| start <= offset);
            return Place {
                filename: self.names.get(file.id).cloned(),
                lineno: i64::try_from(line).ok(),
                file_id: Some(file_id),
            };
        }
        if let Some((name, line)) = self.source_map.placeholder(file_id) {
            return Place {
                filename: Some(self.paths.relative_path(&name)),
                lineno: Some(i64::from(line)),
                file_id: None,
            };
        }
        Place {
            filename: None,
            lineno: None,
            file_id: None,
        }
    }

    /// The directory of the file `file_id`, for a path written in it.
    fn dir_of(&self, file_id: u16) -> Option<&Path> {
        self.source_map
            .get(usize::from(file_id))
            .and_then(|file| file.opened_path.parent())
    }

    fn meta(place: &Place, meta: &Metadata) -> Meta {
        let values = meta
            .iter()
            .filter(|(key, _)| {
                let key: &str = key;
                key != "filename" && key != "lineno" && !key.starts_with("__")
            })
            .map(|(key, value)| (key.to_string(), meta_value(value)))
            .collect();
        Meta {
            filename: place.filename.clone(),
            lineno: place.lineno,
            values,
        }
    }

    fn entry(&self, directive: &Directive, place: &Place, diffs: &Diffs) -> Entry {
        let body = match directive {
            Directive::Transaction(t) => Body::Transaction(Transaction {
                flag: t.flag,
                padding: false,
                payee: t.payee.as_deref().map(str::to_string),
                narration: t.narration.to_string(),
                tags: sorted(t.tags.iter().map(rustledger_core::Tag::as_str)),
                links: sorted(t.links.iter().map(rustledger_core::Link::as_str)),
                postings: t.postings.iter().map(|p| self.posting(p)).collect(),
            }),
            Directive::Open(o) => Body::Open {
                account: o.account.to_string(),
                currencies: o.currencies.iter().map(ToString::to_string).collect(),
                booking: o.booking.as_deref().and_then(|b| b.parse().ok()),
            },
            Directive::Close(c) => Body::Close {
                account: c.account.to_string(),
            },
            Directive::Balance(b) => Body::Balance {
                account: b.account.to_string(),
                amount: b.amount.clone(),
                tolerance: b.tolerance,
                diff_amount: diffs
                    .get(&(
                        b.date,
                        b.account.as_str().to_string(),
                        b.amount.currency.as_str().to_string(),
                        b.amount.number,
                    ))
                    .cloned(),
            },
            Directive::Pad(p) => Body::Pad {
                account: p.account.to_string(),
                source_account: p.source_account.to_string(),
            },
            Directive::Commodity(c) => Body::Commodity {
                currency: c.currency.to_string(),
            },
            Directive::Price(p) => Body::Price {
                currency: p.currency.to_string(),
                amount: p.amount.clone(),
            },
            Directive::Event(e) => Body::Event {
                event_type: e.event_type.clone(),
                description: e.value.clone(),
            },
            Directive::Note(n) => Body::Note {
                account: n.account.to_string(),
                comment: n.comment.clone(),
                tags: sorted(n.tags.iter().map(rustledger_core::Tag::as_str)),
                links: sorted(n.links.iter().map(rustledger_core::Link::as_str)),
            },
            Directive::Document(d) => Body::Document {
                account: d.account.to_string(),
                filename: self.document_path(&d.path, place),
                tags: sorted(d.tags.iter().map(rustledger_core::Tag::as_str)),
                links: sorted(d.links.iter().map(rustledger_core::Link::as_str)),
            },
            Directive::Query(q) => Body::Query {
                name: q.name.clone(),
                query_string: q.query.clone(),
            },
            Directive::Custom(c) => Body::Custom {
                custom_type: c.custom_type.clone(),
                values: c.values.iter().map(custom_value).collect(),
            },
        };
        Entry {
            date: directive.date(),
            meta: Self::meta(place, directive.meta()),
            body,
            directive: None,
        }
    }

    /// A document's path: relative to the directory of the file that holds
    /// the entry when written relative, as Beancount joins it.
    fn document_path(&self, path: &str, place: &Place) -> String {
        if Path::new(path).is_absolute() {
            return self.paths.relative(path);
        }
        let dir = place.file_id.and_then(|id| self.dir_of(id));
        match dir {
            Some(dir) => self.paths.relative_path(&dir.join(path)),
            None => path.to_string(),
        }
    }

    fn posting(&self, spanned: &Spanned<rustledger_core::Posting>) -> Posting {
        let posting = &spanned.value;
        // A posting a plugin made has no place, as in Beancount.
        let place = self.place(spanned.file_id, spanned.span.start);
        Posting {
            account: posting.account.to_string(),
            units: partial(posting.units.as_ref()),
            cost: cost(posting.cost.as_deref()),
            price: price(posting),
            flag: posting.flag,
            meta: Self::meta(&place, &posting.meta),
        }
    }

    /// The padding transactions Beancount inserts, one per `pad` a later
    /// `balance` uses (`docs/ledger-json.md`, "Padding").
    fn paddings(&self, ledger: &Ledger) -> Vec<Entry> {
        if !ledger
            .directives
            .iter()
            .any(|d| matches!(d.value, Directive::Pad(_)))
        {
            return Vec::new();
        }
        let plain: Vec<Directive> = ledger.directives.iter().map(|d| d.value.clone()).collect();
        let result =
            rustledger_booking::process_pads(&plain, ledger.options.inferred_tolerance_multiplier);
        let mut out = Vec::with_capacity(result.padding_transactions.len());
        for (txn, origin) in result
            .padding_transactions
            .iter()
            .zip(&result.padding_origins)
        {
            let pad = &ledger.directives[origin.pad];
            let balance = &ledger.directives[origin.balance];
            let (Directive::Pad(p), Directive::Balance(b)) = (&pad.value, &balance.value) else {
                continue;
            };
            let Some(difference) = txn
                .postings
                .first()
                .and_then(|posting| posting.units.as_ref())
                .and_then(IncompleteAmount::as_amount)
                .cloned()
            else {
                continue;
            };
            let pad_place = self.place(pad.file_id, pad.span.start);
            let balance_place = self.place(balance.file_id, balance.span.start);
            let balance_meta = Self::meta(&balance_place, &b.meta);
            let leg = |account: &str, units: &Amount| Posting {
                account: account.to_string(),
                units: Some(PartialAmount {
                    number: Some(units.number),
                    currency: Some(units.currency.to_string()),
                }),
                cost: None,
                price: None,
                flag: None,
                meta: balance_meta.clone(),
            };
            let narration = format!(
                "(Padding inserted for Balance of {} {} for difference {} {})",
                // Beancount reads a written `-0.00` as `0.00`.
                super::write::number(b.amount.number),
                b.amount.currency,
                signed_number(difference.number),
                difference.currency
            );
            let negated = Amount::new(-difference.number, difference.currency.clone());
            out.push(Entry {
                date: p.date,
                meta: Self::meta(&pad_place, &p.meta),
                body: Body::Transaction(Transaction {
                    flag: 'P',
                    padding: true,
                    payee: None,
                    narration,
                    tags: Vec::new(),
                    links: Vec::new(),
                    postings: vec![
                        leg(p.account.as_str(), &difference),
                        leg(p.source_account.as_str(), &negated),
                    ],
                }),
                directive: None,
            });
        }
        out
    }

    fn error(&self, error: &LedgerError) -> Error {
        let (kind, plugin) = error_kind(error);
        // Beancount's loader reports an include and a plugin it cannot load
        // at `<load>`, line 0.
        let loader = error.code.starts_with("E000")
            || (kind == ErrorKind::Plugin && error.location.is_none());
        let (filename, lineno) = match &error.location {
            _ if loader => (Some("<load>".to_string()), 0),
            Some(location) => (
                Some(self.paths.relative_path(&location.file)),
                i64::try_from(location.line).unwrap_or(0),
            ),
            None => (None, 0),
        };
        Error {
            kind,
            filename,
            lineno,
            message: self.paths.message(&error.message),
            plugin,
        }
    }
}

/// A number written as `format(d, "f")`, a negative zero with its sign.
fn signed_number(value: Decimal) -> String {
    let text = super::write::number(value);
    if value.is_zero() && value.is_sign_negative() {
        format!("-{text}")
    } else {
        text
    }
}

/// Strings without their `#` or `^`, sorted by code point.
fn sorted<'a>(items: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut items: Vec<String> = items
        .map(|s| s.trim_start_matches(['#', '^']).to_string())
        .collect();
    items.sort_unstable();
    items
}

/// A metadata value, typed (`docs/ledger-json.md`, "Metadata").
fn meta_value(value: &rustledger_core::MetaValue) -> MetaValue {
    use rustledger_core::MetaValue as V;
    match value {
        V::String(s) => MetaValue::String(s.clone()),
        V::Account(a) => MetaValue::String(a.to_string()),
        V::Currency(c) => MetaValue::String(c.to_string()),
        V::Tag(t) => MetaValue::String(t.as_str().trim_start_matches('#').to_string()),
        V::Link(l) => MetaValue::String(l.as_str().trim_start_matches('^').to_string()),
        V::Bool(b) => MetaValue::Bool(*b),
        V::Number(n) => MetaValue::Number(*n),
        V::Int(n) => MetaValue::Number(Decimal::from(*n)),
        V::Date(d) => MetaValue::Date(*d),
        V::Amount(a) => MetaValue::Amount(a.clone()),
        V::None => MetaValue::None,
    }
}

/// A value of a `custom` entry, with its type.
fn custom_value(value: &rustledger_core::MetaValue) -> CustomValue {
    use rustledger_core::MetaValue as V;
    match value {
        V::String(s) => CustomValue::String(Some(s.clone())),
        V::Account(a) => CustomValue::Account(a.to_string()),
        V::Number(n) => CustomValue::Number(*n),
        V::Int(n) => CustomValue::Number(Decimal::from(*n)),
        V::Amount(a) => CustomValue::Amount(a.clone()),
        V::Date(d) => CustomValue::Date(*d),
        V::Bool(b) => CustomValue::Boolean(*b),
        V::Currency(c) => CustomValue::String(Some(c.to_string())),
        V::Tag(t) => CustomValue::String(Some(t.as_str().to_string())),
        V::Link(l) => CustomValue::String(Some(l.as_str().to_string())),
        V::None => CustomValue::String(None),
    }
}

/// The cost per unit, its currency, date and label; `None` without a cost.
fn cost(spec: Option<&CostSpec>) -> Option<Cost> {
    let spec = spec?;
    let number = match &spec.number {
        Some(CostNumber::PerUnit { value }) => Some(*value),
        Some(CostNumber::PerUnitFromTotal(booked)) => Some(booked.per_unit),
        Some(CostNumber::Compound { per_unit, .. }) => Some(*per_unit),
        Some(CostNumber::Total { .. }) | None => None,
    };
    Some(Cost {
        number,
        currency: spec.currency.as_ref().map(ToString::to_string),
        date: spec.date,
        label: spec.label.as_deref().map(str::to_string),
    })
}

/// The price per unit, also for `@@`; `None` without a price.
fn price(posting: &rustledger_core::Posting) -> Option<PartialAmount> {
    let annotation = posting.price.as_deref()?;
    let value = annotation.amount.as_ref()?;
    if annotation.kind == PriceKind::Total
        && let IncompleteAmount::Complete(total) = value
        && let Some(units) = posting.units.as_ref().and_then(IncompleteAmount::as_amount)
    {
        let per_unit = if units.number.is_zero() {
            Decimal::ZERO
        } else {
            rustledger_core::py_div(total.number, units.number.abs()).unwrap_or(total.number)
        };
        return Some(PartialAmount {
            number: Some(per_unit),
            currency: Some(total.currency.to_string()),
        });
    }
    partial(Some(value))
}

/// The kind of an error, and the plugin of a plugin error
/// (`docs/ledger-json.md`, "Errors").
///
/// A plugin error is one a plugin run gave ([`LedgerError::plugin`]), other
/// than the document discovery Beancount runs as part of its own loader. A
/// port of a bookkeeper plugin is named by its Python module.
fn error_kind(error: &LedgerError) -> (ErrorKind, Option<String>) {
    let code = error.code.as_str();
    if let Some(name) = &error.plugin
        && name != rustledger_plugin::DOCUMENT_DISCOVERY_NAME
    {
        let module = PORTED_PLUGINS
            .iter()
            .find(|(native, _)| native == name)
            .map_or(name.as_str(), |(_, module)| module);
        return (ErrorKind::Plugin, Some(module.to_string()));
    }
    let kind = match code.as_bytes() {
        _ if code == "LOAD" || error.phase == "parse" => ErrorKind::Parse,
        _ if code == "BOOK" || code == "E3002" => ErrorKind::Booking,
        _ if code == "E2001" || code == "E2002" => ErrorKind::Balance,
        _ if code == "PLUGIN" || error.phase == "plugin" => ErrorKind::Plugin,
        [b'P', ..] | [b'E', b'0' | b'7', ..] => ErrorKind::Parse,
        [b'E', b'4', ..] => ErrorKind::Booking,
        _ => ErrorKind::Validation,
    };
    (kind, None)
}

/// The options of the format, in its order.
fn options(ledger: &Ledger, paths: &Paths) -> Options {
    let options = &ledger.options;
    let root = root_options(ledger);
    let mut display_precision: Vec<(String, Decimal)> = root
        .iter()
        .filter(|(key, _)| key == "display_precision")
        .filter_map(|(_, value)| {
            let (currency, example) = value.split_once(':')?;
            let example: Decimal = example.trim().parse().ok()?;
            Some((currency.trim().to_string(), example))
        })
        .collect();
    // The last value for a currency is the one Beancount keeps.
    display_precision.reverse();
    let mut seen = std::collections::HashSet::new();
    display_precision.retain(|(currency, _)| seen.insert(currency.clone()));
    display_precision.sort_by(|a, b| a.0.cmp(&b.0));
    Options {
        title: options
            .title
            .clone()
            .unwrap_or_else(|| "Beancount".to_string()),
        operating_currency: operating_currencies(&root, &options.operating_currency),
        display_precision,
        name_assets: options.name_assets.clone(),
        name_liabilities: options.name_liabilities.clone(),
        name_equity: options.name_equity.clone(),
        name_income: options.name_income.clone(),
        name_expenses: options.name_expenses.clone(),
        documents: options
            .documents
            .iter()
            .map(|d| paths.relative(d))
            .collect(),
        render_commas: options.render_commas,
        booking_method: options
            .booking_method
            .to_uppercase()
            .parse()
            .unwrap_or_default(),
        account_current_conversions: options
            .account_current_conversions
            .clone()
            .unwrap_or_else(|| "Conversions:Current".to_string()),
        conversion_currency: options
            .conversion_currency
            .clone()
            .unwrap_or_else(|| "NOTHING".to_string()),
    }
}

/// The `option` lines of the root file, as written, in source order.
fn root_options(ledger: &Ledger) -> Vec<(String, String)> {
    let Some(root) = ledger.source_map.files().first() else {
        return Vec::new();
    };
    // Only the `option` lines: the root file can be the whole ledger.
    let lines: String = root
        .source
        .as_str()
        .lines()
        .filter(|line| line.starts_with("option"))
        .flat_map(|line| [line, "\n"])
        .collect();
    rustledger_parser::parse_without_occurrences(&lines)
        .options
        .into_iter()
        .map(|(key, value, _)| (key, value))
        .collect()
}

/// The root file's operating currencies in source order, then the ones only
/// in included files, sorted.
fn operating_currencies(root: &[(String, String)], all: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (key, value) in root {
        if key == "operating_currency" && !out.contains(value) {
            out.push(value.clone());
        }
    }
    let mut rest: Vec<String> = all.iter().filter(|c| !out.contains(c)).cloned().collect();
    rest.sort();
    rest.dedup();
    out.extend(rest);
    out
}

/// Every file the load parsed, as paths, sorted.
fn includes(source_map: &SourceMap, paths: &Paths) -> Vec<String> {
    let mut files: Vec<String> = source_map
        .files()
        .iter()
        .map(|f| paths.relative_path(&f.opened_path))
        .collect();
    files.sort();
    files.dedup();
    files
}
