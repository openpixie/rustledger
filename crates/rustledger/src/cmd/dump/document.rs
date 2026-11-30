//! The document of a loaded ledger (`docs/ledger-json.md`): one function per
//! part and per entry type, each writing the keys in the format's order.

use std::collections::HashMap;
use std::path::Path;

use rustledger_core::{
    Amount, CostNumber, CostSpec, Decimal, Directive, IncompleteAmount, MetaValue, Metadata,
    NaiveDate, Posting, PriceKind,
};
use rustledger_loader::{ErrorSeverity, Ledger, LedgerError, SourceMap};
use rustledger_parser::Spanned;

use super::json::{Json, Object, compact};
use super::paths::Paths;

/// The format version.
const SCHEMA: i64 = 1;

/// The options that change how Beancount computes numbers, set to a value
/// other than Beancount's default: format version 1 specifies the defaults
/// only (`docs/ledger-json.md`, "Command").
pub fn changed_tolerance_options(options: &rustledger_loader::Options) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if !options.inferred_tolerance_default.is_empty() {
        changed.push("inferred_tolerance_default");
    }
    if options.inferred_tolerance_multiplier != Decimal::new(5, 1) {
        changed.push(
            if options
                .set_options
                .contains("inferred_tolerance_multiplier")
            {
                "tolerance_multiplier (or inferred_tolerance_multiplier)"
            } else {
                "tolerance_multiplier"
            },
        );
    }
    if options.infer_tolerance_from_cost {
        changed.push("infer_tolerance_from_cost");
    }
    if options.use_precise_interpolation {
        changed.push("use_precise_interpolation");
    }
    changed
}

/// The bookkeeper plugins this fork ports, by their native name: an error of
/// the port names the Python module, as Beancount names the plugin of an
/// error (`OPENPIXIE.md`).
const PORTED_PLUGINS: &[(&str, &str)] = &[
    ("entity_balance", "bookkeeper.plugins.entity_balance"),
    ("recurring", "bookkeeper.plugins.recurring"),
];

/// The document of `ledger`, loaded from the root file `root`, and the
/// warnings of its load ([`Writer::ties`]). `padding`: whether the padding
/// transactions are made (not when Beancount's pad step failed).
pub fn document(ledger: &Ledger, root: &Path, padding: bool) -> (Json, Vec<String>) {
    let paths = Paths::new(root);
    let writer = Writer {
        paths: &paths,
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
    let mut entries = writer.entries(&ledger.directives, &diffs);
    if padding {
        for padding in writer.paddings(ledger) {
            entries.push((EntryKey::of(&padding), padding));
        }
    }
    sort_entries(&mut entries);

    let mut errors: Vec<(ErrorKey, Json)> = ledger
        .errors
        .iter()
        .filter(|e| {
            e.severity == ErrorSeverity::Error
                && !rustledger_validate::is_advisory_only_code(&e.code)
        })
        .map(|e| writer.error(e))
        .collect();
    // Stable: errors with one key keep the order they were found in.
    errors.sort_by(|a, b| a.0.cmp(&b.0));

    let doc = Object::new()
        .with("schema", Json::Int(SCHEMA))
        .with(
            "entries",
            Json::Array(entries.into_iter().map(|(_, e)| e).collect()),
        )
        .with(
            "errors",
            Json::Array(errors.into_iter().map(|(_, e)| e).collect()),
        )
        .with("options", options(ledger, &paths))
        .with("includes", includes(&ledger.source_map, &paths))
        .build();
    (doc, warnings)
}

/// A decimal number in plain notation with its scale; a zero has no sign.
pub fn number(value: Decimal) -> String {
    let text = value.to_string();
    if value.is_zero() {
        text.trim_start_matches('-').to_string()
    } else {
        text
    }
}

/// A date as `YYYY-MM-DD`.
fn date(value: NaiveDate) -> String {
    value.to_string()
}

fn amount(value: &Amount) -> Json {
    Object::with_capacity(2)
        .with("number", Json::Str(number(value.number)))
        .with("currency", Json::str(value.currency.as_str()))
        .build()
}

fn incomplete_amount(value: Option<&IncompleteAmount>) -> Json {
    let (n, c) = match value {
        None => return Json::Null,
        Some(IncompleteAmount::Complete(a)) => (Some(a.number), Some(a.currency.as_str())),
        Some(IncompleteAmount::NumberOnly(n)) => (Some(*n), None),
        Some(IncompleteAmount::CurrencyOnly(c)) => (None, Some(c.as_str())),
    };
    Object::with_capacity(2)
        .with("number", Json::opt_str(n.map(number)))
        .with("currency", Json::opt_str(c))
        .build()
}

/// The place of an entry or posting: its file and line, or none.
struct Place {
    filename: Option<String>,
    lineno: Option<i64>,
    /// The source file, for a path written in it.
    file_id: Option<u16>,
}

/// The type rank of Beancount's `SORT_ORDER`.
fn rank(kind: &str) -> i8 {
    match kind {
        "open" => -2,
        "balance" => -1,
        "document" => 1,
        "close" => 2,
        _ => 0,
    }
}

/// The entry order (`docs/ledger-json.md`, "Entry order") but its last item,
/// the compact form, which only a tie needs ([`sort_entries`]).
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct EntryKey {
    date: String,
    rank: i8,
    lineno: i64,
    filename: String,
}

/// Sort by [`EntryKey`], then the entries of one key by their compact form.
fn sort_entries(entries: &mut [(EntryKey, Json)]) {
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut start = 0;
    while start < entries.len() {
        let end = start
            + entries[start..]
                .iter()
                .take_while(|(key, _)| *key == entries[start].0)
                .count();
        if end - start > 1 {
            entries[start..end].sort_by_cached_key(|(_, entry)| compact(entry));
        }
        start = end;
    }
}

impl EntryKey {
    fn of(entry: &Json) -> Self {
        let field = |key: &str| match entry {
            Json::Object(members) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        };
        let text = |value: Option<&Json>| match value {
            Some(Json::Str(s)) => s.clone(),
            _ => String::new(),
        };
        let meta = field("meta");
        let meta_field = |key: &str| match meta {
            Some(Json::Object(members)) => members.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        };
        Self {
            date: text(field("date")),
            rank: rank(&text(field("type"))),
            lineno: match meta_field("lineno") {
                Some(Json::Int(n)) => *n,
                _ => 0,
            },
            filename: text(meta_field("filename")),
        }
    }
}

/// The error order (`docs/ledger-json.md`, "Errors"): not by message.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ErrorKey {
    filename: String,
    lineno: i64,
    kind: &'static str,
    plugin: String,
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
    /// The entries of `directives` with their keys, built on every core:
    /// each entry is built on its own.
    fn entries(&self, directives: &[Spanned<Directive>], diffs: &Diffs) -> Vec<(EntryKey, Json)> {
        let build = |chunk: &[Spanned<Directive>]| -> Vec<(EntryKey, Json)> {
            chunk
                .iter()
                .map(|spanned| {
                    let place = self.place(spanned.file_id, spanned.span.start);
                    let entry = self.entry(&spanned.value, &place, diffs);
                    (EntryKey::of(&entry), entry)
                })
                .collect()
        };
        let threads = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8);
        if threads < 2 || directives.len() < 4096 {
            return build(directives);
        }
        let size = directives.len().div_ceil(threads);
        std::thread::scope(|scope| {
            let handles: Vec<_> = directives
                .chunks(size)
                .map(|chunk| scope.spawn(move || build(chunk)))
                .collect();
            let mut out = Vec::with_capacity(directives.len() + 8);
            for handle in handles {
                out.extend(handle.join().expect("an entry builder panicked"));
            }
            out
        })
    }

    /// The warnings of the ties between files.
    ///
    /// One per group of entries with one Beancount sort key (date, type rank,
    /// line) in different files, with a transaction or a pad among them:
    /// Beancount books such a group in the order it read the files, the dump
    /// in the order of their names (`docs/ledger-json.md`, "Ties between
    /// files").
    fn ties(&self, ledger: &Ledger) -> Vec<String> {
        type Group<'n> = (Vec<&'n str>, bool);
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
            group.1 |= matches!(spanned.value, Directive::Transaction(_) | Directive::Pad(_));
        }
        groups
            .into_iter()
            .filter(|(_, (files, booked))| files.len() > 1 && *booked)
            .map(|((date, _, line), (mut files, _))| {
                files.sort_unstable();
                format!(
                    "warning: {date} line {line}: entries in {} have one sort key; the dump \
                     books them in this file order, Beancount in the order it read the files",
                    files.join(", ")
                )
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

    fn meta(&self, place: &Place, meta: &Metadata) -> Json {
        let mut out = Object::with_capacity(2 + meta.len());
        out.put("filename", Json::opt_str(place.filename.clone()));
        out.put("lineno", place.lineno.map_or(Json::Null, Json::Int));
        for (key, value) in meta {
            let key: &str = key;
            if key == "filename" || key == "lineno" || key.starts_with("__") {
                continue;
            }
            out.put(key.to_string(), meta_value(value));
        }
        out.build()
    }

    fn entry(&self, directive: &Directive, place: &Place, diffs: &Diffs) -> Json {
        let mut out = Object::with_capacity(10);
        out.put("type", Json::str(directive.type_name()));
        out.put("date", Json::Str(date(directive.date())));
        out.put("meta", self.meta(place, directive.meta()));
        match directive {
            Directive::Transaction(t) => {
                out.put("flag", Json::Str(t.flag.to_string()));
                out.put("payee", Json::opt_str(t.payee.as_deref()));
                out.put("narration", Json::str(&*t.narration));
                out.put(
                    "tags",
                    sorted(t.tags.iter().map(rustledger_core::Tag::as_str)),
                );
                out.put(
                    "links",
                    sorted(t.links.iter().map(rustledger_core::Link::as_str)),
                );
                out.put(
                    "postings",
                    Json::Array(t.postings.iter().map(|p| self.posting(p)).collect()),
                );
            }
            Directive::Open(o) => {
                out.put("account", Json::str(o.account.as_str()));
                out.put(
                    "currencies",
                    Json::strings(o.currencies.iter().map(rustledger_core::Currency::as_str)),
                );
                out.put("booking", Json::opt_str(o.booking.as_deref()));
            }
            Directive::Close(c) => {
                out.put("account", Json::str(c.account.as_str()));
            }
            Directive::Balance(b) => {
                let diff = diffs.get(&(
                    b.date,
                    b.account.as_str().to_string(),
                    b.amount.currency.as_str().to_string(),
                    b.amount.number,
                ));
                out.put("account", Json::str(b.account.as_str()));
                out.put("amount", amount(&b.amount));
                out.put("tolerance", Json::opt_str(b.tolerance.map(number)));
                out.put("diff_amount", diff.map_or(Json::Null, amount));
            }
            Directive::Pad(p) => {
                out.put("account", Json::str(p.account.as_str()));
                out.put("source_account", Json::str(p.source_account.as_str()));
            }
            Directive::Commodity(c) => {
                out.put("currency", Json::str(c.currency.as_str()));
            }
            Directive::Price(p) => {
                out.put("currency", Json::str(p.currency.as_str()));
                out.put("amount", amount(&p.amount));
            }
            Directive::Event(e) => {
                out.put("event_type", Json::str(&e.event_type));
                out.put("description", Json::str(&e.value));
            }
            Directive::Note(n) => {
                out.put("account", Json::str(n.account.as_str()));
                out.put("comment", Json::str(&n.comment));
                out.put(
                    "tags",
                    sorted(n.tags.iter().map(rustledger_core::Tag::as_str)),
                );
                out.put(
                    "links",
                    sorted(n.links.iter().map(rustledger_core::Link::as_str)),
                );
            }
            Directive::Document(d) => {
                out.put("account", Json::str(d.account.as_str()));
                out.put("filename", Json::Str(self.document_path(&d.path, place)));
                out.put(
                    "tags",
                    sorted(d.tags.iter().map(rustledger_core::Tag::as_str)),
                );
                out.put(
                    "links",
                    sorted(d.links.iter().map(rustledger_core::Link::as_str)),
                );
            }
            Directive::Query(q) => {
                out.put("name", Json::str(&q.name));
                out.put("query_string", Json::str(&q.query));
            }
            Directive::Custom(c) => {
                out.put("custom_type", Json::str(&c.custom_type));
                out.put(
                    "values",
                    Json::Array(c.values.iter().map(custom_value).collect()),
                );
            }
        }
        out.build()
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

    fn posting(&self, spanned: &Spanned<Posting>) -> Json {
        let posting = &spanned.value;
        // A posting a plugin made has no place, as in Beancount.
        let place = self.place(spanned.file_id, spanned.span.start);
        let mut out = Object::with_capacity(6);
        out.put("account", Json::str(posting.account.as_str()));
        out.put("units", incomplete_amount(posting.units.as_ref()));
        out.put("cost", cost(posting.cost.as_deref()));
        out.put("price", price(posting));
        out.put("flag", Json::opt_str(posting.flag.map(|f| f.to_string())));
        out.put("meta", self.meta(&place, &posting.meta));
        out.build()
    }

    /// The padding transactions Beancount inserts, one per `pad` a later
    /// `balance` uses (`docs/ledger-json.md`, "Padding").
    fn paddings(&self, ledger: &Ledger) -> Vec<Json> {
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
            let balance_meta = self.meta(&balance_place, &b.meta);
            let leg = |account: &str, units: &Amount| {
                Object::with_capacity(6)
                    .with("account", Json::str(account))
                    .with("units", amount(units))
                    .with("cost", Json::Null)
                    .with("price", Json::Null)
                    .with("flag", Json::Null)
                    .with("meta", balance_meta.clone())
                    .build()
            };
            let narration = format!(
                "(Padding inserted for Balance of {} {} for difference {} {})",
                // Beancount reads a written `-0.00` as `0.00`.
                number(b.amount.number),
                b.amount.currency,
                signed_number(difference.number),
                difference.currency
            );
            let negated = Amount::new(-difference.number, difference.currency.clone());
            out.push(
                Object::with_capacity(10)
                    .with("type", Json::str("transaction"))
                    .with("date", Json::Str(date(p.date)))
                    .with("meta", self.meta(&pad_place, &p.meta))
                    .with("flag", Json::str("P"))
                    .with("payee", Json::Null)
                    .with("narration", Json::Str(narration))
                    .with("tags", Json::Array(Vec::new()))
                    .with("links", Json::Array(Vec::new()))
                    .with(
                        "postings",
                        Json::Array(vec![
                            leg(p.account.as_str(), &difference),
                            leg(p.source_account.as_str(), &negated),
                        ]),
                    )
                    .build(),
            );
        }
        out
    }

    fn error(&self, error: &LedgerError) -> (ErrorKey, Json) {
        let (kind, plugin) = error_kind(error);
        // Beancount's loader reports an include and a plugin it cannot load
        // at `<load>`, line 0.
        let loader =
            error.code.starts_with("E000") || (kind == "plugin" && error.location.is_none());
        let (filename, lineno) = match &error.location {
            _ if loader => (Some("<load>".to_string()), 0),
            Some(location) => (
                Some(self.paths.relative_path(&location.file)),
                i64::try_from(location.line).unwrap_or(0),
            ),
            None => (None, 0),
        };
        let mut out = Object::with_capacity(5);
        out.put("kind", Json::str(kind));
        out.put("filename", Json::opt_str(filename.clone()));
        out.put("lineno", Json::Int(lineno));
        out.put("message", Json::Str(self.paths.message(&error.message)));
        if let Some(plugin) = &plugin {
            out.put("plugin", Json::str(plugin));
        }
        (
            ErrorKey {
                filename: filename.unwrap_or_default(),
                lineno,
                kind,
                plugin: plugin.unwrap_or_default(),
            },
            out.build(),
        )
    }
}

/// A number written as `format(d, "f")`, a negative zero with its sign.
fn signed_number(value: Decimal) -> String {
    let text = number(value);
    if value.is_zero() && value.is_sign_negative() {
        format!("-{text}")
    } else {
        text
    }
}

/// Strings sorted by code point.
fn sorted<'a>(items: impl Iterator<Item = &'a str>) -> Json {
    let mut items: Vec<&str> = items.map(|s| s.trim_start_matches(['#', '^'])).collect();
    items.sort_unstable();
    Json::strings(items)
}

/// A metadata value, typed (`docs/ledger-json.md`, "Metadata").
fn meta_value(value: &MetaValue) -> Json {
    match value {
        MetaValue::String(s) => Json::str(s),
        MetaValue::Account(a) => Json::str(a.as_str()),
        MetaValue::Currency(c) => Json::str(c.as_str()),
        MetaValue::Tag(t) => Json::str(t.as_str().trim_start_matches('#')),
        MetaValue::Link(l) => Json::str(l.as_str().trim_start_matches('^')),
        MetaValue::Bool(b) => Json::Bool(*b),
        MetaValue::Number(n) => Object::new().with("number", Json::Str(number(*n))).build(),
        MetaValue::Int(n) => Object::new()
            .with("number", Json::Str(n.to_string()))
            .build(),
        MetaValue::Date(d) => Object::new().with("date", Json::Str(date(*d))).build(),
        MetaValue::Amount(a) => amount(a),
        MetaValue::None => Json::Null,
    }
}

/// A value of a `custom` entry, with its type.
fn custom_value(value: &MetaValue) -> Json {
    let (kind, value) = match value {
        MetaValue::String(s) => ("string", Json::str(s)),
        MetaValue::Account(a) => ("account", Json::str(a.as_str())),
        MetaValue::Number(n) => ("number", Json::Str(number(*n))),
        MetaValue::Int(n) => ("number", Json::Str(n.to_string())),
        MetaValue::Amount(a) => ("amount", amount(a)),
        MetaValue::Date(d) => ("date", Json::Str(date(*d))),
        MetaValue::Bool(b) => ("boolean", Json::Bool(*b)),
        MetaValue::Currency(c) => ("string", Json::str(c.as_str())),
        MetaValue::Tag(t) => ("string", Json::str(t.as_str())),
        MetaValue::Link(l) => ("string", Json::str(l.as_str())),
        MetaValue::None => ("string", Json::Null),
    };
    Object::with_capacity(2)
        .with("type", Json::str(kind))
        .with("value", value)
        .build()
}

/// The cost per unit, its currency, date and label; `null` without a cost.
fn cost(spec: Option<&CostSpec>) -> Json {
    let Some(spec) = spec else {
        return Json::Null;
    };
    let per_unit = match &spec.number {
        Some(CostNumber::PerUnit { value }) => Some(*value),
        Some(CostNumber::PerUnitFromTotal(booked)) => Some(booked.per_unit),
        Some(CostNumber::Compound { per_unit, .. }) => Some(*per_unit),
        Some(CostNumber::Total { .. }) | None => None,
    };
    Object::with_capacity(4)
        .with("number", Json::opt_str(per_unit.map(number)))
        .with(
            "currency",
            Json::opt_str(
                spec.currency
                    .as_ref()
                    .map(rustledger_core::Currency::as_str),
            ),
        )
        .with("date", Json::opt_str(spec.date.map(date)))
        .with("label", Json::opt_str(spec.label.as_deref()))
        .build()
}

/// The price per unit, also for `@@`; `null` without a price.
fn price(posting: &Posting) -> Json {
    let Some(annotation) = posting.price.as_deref() else {
        return Json::Null;
    };
    let Some(value) = annotation.amount.as_ref() else {
        return Json::Null;
    };
    if annotation.kind == PriceKind::Total
        && let IncompleteAmount::Complete(total) = value
        && let Some(units) = posting.units.as_ref().and_then(IncompleteAmount::as_amount)
    {
        let per_unit = if units.number.is_zero() {
            Decimal::ZERO
        } else {
            rustledger_core::py_div(total.number, units.number.abs()).unwrap_or(total.number)
        };
        return amount(&Amount::new(per_unit, total.currency.clone()));
    }
    incomplete_amount(Some(value))
}

/// The kind of an error, and the plugin of a plugin error
/// (`docs/ledger-json.md`, "Errors").
///
/// A plugin error is one a plugin run gave ([`LedgerError::plugin`]), other
/// than the document discovery Beancount runs as part of its own loader. A
/// port of a bookkeeper plugin is named by its Python module.
fn error_kind(error: &LedgerError) -> (&'static str, Option<String>) {
    let code = error.code.as_str();
    if let Some(name) = &error.plugin
        && name != rustledger_plugin::DOCUMENT_DISCOVERY_NAME
    {
        let module = PORTED_PLUGINS
            .iter()
            .find(|(native, _)| native == name)
            .map_or(name.as_str(), |(_, module)| module);
        return ("plugin", Some(module.to_string()));
    }
    let kind = match code.as_bytes() {
        _ if code == "LOAD" || error.phase == "parse" => "parse",
        _ if code == "BOOK" || code == "E3002" => "booking",
        _ if code == "E2001" || code == "E2002" => "balance",
        _ if code == "PLUGIN" || error.phase == "plugin" => "plugin",
        [b'P', ..] | [b'E', b'0' | b'7', ..] => "parse",
        [b'E', b'4', ..] => "booking",
        _ => "validation",
    };
    (kind, None)
}

/// The options of the format, in its order.
fn options(ledger: &Ledger, paths: &Paths) -> Json {
    let options = &ledger.options;
    let root = root_options(ledger);
    let mut precision: Vec<(String, String)> = root
        .iter()
        .filter(|(key, _)| key == "display_precision")
        .filter_map(|(_, value)| {
            let (currency, example) = value.split_once(':')?;
            let example: Decimal = example.trim().parse().ok()?;
            Some((currency.trim().to_string(), number(example)))
        })
        .collect();
    // The last value for a currency is the one Beancount keeps.
    precision.reverse();
    let mut seen = std::collections::HashSet::new();
    precision.retain(|(currency, _)| seen.insert(currency.clone()));
    precision.sort();
    let mut precision_object = Object::new();
    for (currency, example) in precision {
        precision_object.put(currency, Json::Str(example));
    }
    Object::new()
        .with(
            "title",
            Json::str(
                options
                    .title
                    .clone()
                    .unwrap_or_else(|| "Beancount".to_string()),
            ),
        )
        .with(
            "operating_currency",
            Json::strings(operating_currencies(&root, &options.operating_currency)),
        )
        .with("display_precision", precision_object.build())
        .with("name_assets", Json::str(&options.name_assets))
        .with("name_liabilities", Json::str(&options.name_liabilities))
        .with("name_equity", Json::str(&options.name_equity))
        .with("name_income", Json::str(&options.name_income))
        .with("name_expenses", Json::str(&options.name_expenses))
        .with(
            "documents",
            Json::strings(options.documents.iter().map(|d| paths.relative(d))),
        )
        .with("render_commas", Json::Bool(options.render_commas))
        .with(
            "booking_method",
            Json::str(options.booking_method.to_uppercase()),
        )
        .with(
            "account_current_conversions",
            Json::str(
                options
                    .account_current_conversions
                    .clone()
                    .unwrap_or_else(|| "Conversions:Current".to_string()),
            ),
        )
        .with(
            "conversion_currency",
            Json::str(
                options
                    .conversion_currency
                    .clone()
                    .unwrap_or_else(|| "NOTHING".to_string()),
            ),
        )
        .build()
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
fn includes(source_map: &SourceMap, paths: &Paths) -> Json {
    let mut files: Vec<String> = source_map
        .files()
        .iter()
        .map(|f| paths.relative_path(&f.opened_path))
        .collect();
    files.sort();
    files.dedup();
    Json::strings(files)
}
