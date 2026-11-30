//! The ledger JSON format version 1 of openpixie/bookkeeper
//! (`docs/ledger-json.md`), for a library caller. openpixie fork only
//! (`OPENPIXIE.md`).
//!
//! The format is a contract: `bk ledger dump` writes it from Beancount,
//! `rledger dump` from rustledger, and the two give the same bytes once every
//! error message is blank. [`load`] returns everything the document holds as
//! typed values ([`LedgerJson`]); [`to_string`] writes the document, the
//! bytes `rledger dump` prints. `rledger dump` is these two calls.
//!
//! # Dependency
//!
//! The module needs the loader's features `plugins` and `validation`, both
//! in `full` (a default feature). A caller names only `rustledger-loader`:
//! this module re-exports every type its values hold ([`Amount`],
//! [`Currency`], [`Decimal`], [`NaiveDate`], [`BookingMethod`]).
//!
//! ```toml
//! [dependencies]
//! rustledger-loader = { git = "https://github.com/openpixie/rustledger", rev = "<commit>", default-features = false, features = ["full"] }
//! ```
//!
//! ```no_run
//! use rustledger_loader::openpixie::ledger_json;
//!
//! let options = ledger_json::LoadOptions::default();
//! let doc = ledger_json::load(std::path::Path::new("main.beancount"), &options)?;
//! for entry in &doc.entries {
//!     if entry.is_padding() {
//!         continue;
//!     }
//! }
//! let text = ledger_json::to_string(&doc); // the bytes `rledger dump` prints
//! # Ok::<(), ledger_json::Failure>(())
//! ```
//!
//! # What the load changes
//!
//! [`load`] loads in Beancount mode (`LoadOptions::beancount_mode`, set
//! whatever its value), in which the engine computes as Beancount does
//! (`OPENPIXIE.md`, "`rledger dump`"): Beancount's load order and sort key,
//! the root file's plugins only, hidden files out of include globs, Python
//! `decimal` arithmetic at precision 28, Beancount's posting order and
//! booking failures. It adds what the loader alone does not keep:
//!
//! - one error per parse error, at its file and line (the loader folds the
//!   parse errors of a file into one), and the directives that failed to
//!   parse left out;
//! - the option diagnostics, a deprecated option as an error;
//! - Beancount's failing pad step on a `custom` entry with no values;
//! - the padding transactions, `diff_amount`, the kind of each error, the
//!   Python module of each ported plugin, the ties between files ([`Tie`]);
//! - the refusal of a ledger that sets a tolerance option to a value other
//!   than Beancount's default ([`Failure::OutsideFormat`]).
//!
//! The mode is a per-thread flag held for the time of the call
//! (`rustledger_core::openpixie::scope`): two calls on two threads, or a call
//! beside a load without the mode, do not affect each other. There is no
//! process-wide state.

mod build;
pub mod json;
mod paths;
mod write;

use std::path::{Path, PathBuf};

pub use crate::{FileSystem, Ledger, LoadOptions, ProcessError, VirtualFileSystem};
pub use rustledger_core::{Amount, BookingMethod, Currency, Decimal, NaiveDate};

use crate::{ErrorSeverity, LedgerError};

pub use build::document;

/// The format version, the document's `schema`.
pub const SCHEMA: i64 = 1;

/// Everything the document of one ledger holds, and the warnings of its load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerJson {
    /// The entries in the format's order ("Entry order"), the padding
    /// transactions among them.
    pub entries: Vec<Entry>,
    /// The errors in the format's order ("Errors").
    pub errors: Vec<Error>,
    /// The options ("Options").
    pub options: Options,
    /// Every file the load parsed, as a path, sorted.
    pub includes: Vec<String>,
    /// The ties between files ("Ties between files"); not in the document.
    /// `rledger dump` prints each one's [`Display`](std::fmt::Display) on
    /// stderr.
    pub warnings: Vec<Tie>,
}

/// Entries in different files with one Beancount sort key, a transaction or
/// a pad among them: Beancount books them in the order it read the files,
/// the document in the order of the file names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tie {
    /// The entries' date.
    pub date: NaiveDate,
    /// The entries' types (one type rank), sorted.
    pub types: Vec<&'static str>,
    /// The entries' line.
    pub line: usize,
    /// The files, as paths, sorted.
    pub files: Vec<String>,
}

impl std::fmt::Display for Tie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "warning: {} line {}: entries in {} have one sort key; the dump books them in \
             this file order, Beancount in the order it read the files",
            self.date,
            self.line,
            self.files.join(", ")
        )
    }
}

/// An entry: its date, metadata and the keys of its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// `date`.
    pub date: NaiveDate,
    /// `meta`.
    pub meta: Meta,
    /// `type` and the keys after `meta`.
    pub body: Body,
    /// The index of the directive this entry was made from in the
    /// `directives` of the [`Ledger`] [`load_with_ledger`] returns; `None`
    /// for a padding transaction, which has no directive there.
    pub directive: Option<usize>,
}

impl Entry {
    /// The entry's `type`.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        self.body.type_name()
    }

    /// Whether the entry is a padding transaction the load inserted for a
    /// `pad` ("Padding"), not a transaction of the ledger, whatever its flag.
    #[must_use]
    pub const fn is_padding(&self) -> bool {
        matches!(&self.body, Body::Transaction(t) if t.padding)
    }
}

/// The metadata of an entry or a posting ("Metadata").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Meta {
    /// `filename`: a path, or `None` with no metadata at all.
    pub filename: Option<String>,
    /// `lineno`.
    pub lineno: Option<i64>,
    /// The user keys in source order, without the `__` ones.
    pub values: Vec<(String, MetaValue)>,
}

/// A metadata value, typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaValue {
    /// A string, account or currency; a tag without its `#`.
    String(String),
    /// `TRUE` or `FALSE`.
    Bool(bool),
    /// A number, `{"number": …}`.
    Number(Decimal),
    /// A date, `{"date": …}`.
    Date(NaiveDate),
    /// An amount.
    Amount(Amount),
    /// No value (`key:`), `null`.
    None,
}

/// A number with or without a currency: a posting's units or price as
/// written, a missing part `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialAmount {
    /// `number`.
    pub number: Option<Decimal>,
    /// `currency`.
    pub currency: Option<String>,
}

/// A posting's cost: per unit, also for `{{…}}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cost {
    /// `number`, per unit.
    pub number: Option<Decimal>,
    /// `currency`.
    pub currency: Option<String>,
    /// `date`.
    pub date: Option<NaiveDate>,
    /// `label`.
    pub label: Option<String>,
}

/// A posting ("Posting").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posting {
    /// `account`.
    pub account: String,
    /// `units`.
    pub units: Option<PartialAmount>,
    /// `cost`.
    pub cost: Option<Cost>,
    /// `price`, per unit, also for `@@`.
    pub price: Option<PartialAmount>,
    /// `flag`.
    pub flag: Option<char>,
    /// `meta`.
    pub meta: Meta,
}

/// A transaction, also a padding transaction (flag `P`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// `flag`: one character. Not an enum: Beancount takes any of
    /// `*!&#?%PSTCURM`, and `P` is also a flag a ledger can write.
    pub flag: char,
    /// Whether the load inserted this transaction for a `pad` (flag `P`).
    pub padding: bool,
    /// `payee`.
    pub payee: Option<String>,
    /// `narration`.
    pub narration: String,
    /// `tags`, sorted, without `#`.
    pub tags: Vec<String>,
    /// `links`, sorted, without `^`.
    pub links: Vec<String>,
    /// `postings`, in Beancount's booked order.
    pub postings: Vec<Posting>,
}

/// A value of a `custom` entry, with its `type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomValue {
    /// `string`; `None` for a value Beancount holds as `None`.
    String(Option<String>),
    /// `account`.
    Account(String),
    /// `number`.
    Number(Decimal),
    /// `amount`.
    Amount(Amount),
    /// `date`.
    Date(NaiveDate),
    /// `boolean`.
    Boolean(bool),
}

/// The `type` of an entry and its keys after `meta`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Body {
    Transaction(Transaction),
    Open {
        account: String,
        currencies: Vec<String>,
        booking: Option<BookingMethod>,
    },
    Close {
        account: String,
    },
    Balance {
        account: String,
        amount: Amount,
        tolerance: Option<Decimal>,
        /// The difference of a failed assertion.
        diff_amount: Option<Amount>,
    },
    Pad {
        account: String,
        source_account: String,
    },
    Commodity {
        currency: String,
    },
    Price {
        currency: String,
        amount: Amount,
    },
    Event {
        event_type: String,
        description: String,
    },
    Note {
        account: String,
        comment: String,
        tags: Vec<String>,
        links: Vec<String>,
    },
    Document {
        account: String,
        /// The document's path.
        filename: String,
        tags: Vec<String>,
        links: Vec<String>,
    },
    Query {
        name: String,
        query_string: String,
    },
    Custom {
        custom_type: String,
        values: Vec<CustomValue>,
    },
}

impl Body {
    /// The entry's `type`.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Transaction(_) => "transaction",
            Self::Open { .. } => "open",
            Self::Close { .. } => "close",
            Self::Balance { .. } => "balance",
            Self::Pad { .. } => "pad",
            Self::Commodity { .. } => "commodity",
            Self::Price { .. } => "price",
            Self::Event { .. } => "event",
            Self::Note { .. } => "note",
            Self::Document { .. } => "document",
            Self::Query { .. } => "query",
            Self::Custom { .. } => "custom",
        }
    }
}

/// The `kind` of an error ("Errors").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum ErrorKind {
    Parse,
    Booking,
    Balance,
    Validation,
    Plugin,
}

impl ErrorKind {
    /// The kind as the document writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Booking => "booking",
            Self::Balance => "balance",
            Self::Validation => "validation",
            Self::Plugin => "plugin",
        }
    }
}

/// An error of the ledger ("Errors").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// `kind`.
    pub kind: ErrorKind,
    /// `filename`: a path, `<load>` for the loader, `None` with no place.
    pub filename: Option<String>,
    /// `lineno`, `0` with no line.
    pub lineno: i64,
    /// `message`, every absolute path in it made relative.
    pub message: String,
    /// `plugin`, for kind `plugin` only: the plugin's module name.
    pub plugin: Option<String>,
}

/// The options of the format ("Options").
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Options {
    pub title: String,
    pub operating_currency: Vec<String>,
    /// Currency and example number, sorted by currency.
    pub display_precision: Vec<(String, Decimal)>,
    pub name_assets: String,
    pub name_liabilities: String,
    pub name_equity: String,
    pub name_income: String,
    pub name_expenses: String,
    pub documents: Vec<String>,
    pub render_commas: bool,
    pub booking_method: BookingMethod,
    pub account_current_conversions: String,
    pub conversion_currency: String,
}

/// Why [`load`] gives no document.
#[derive(Debug)]
pub enum Failure {
    /// The root file does not exist (`rledger dump` exits 1).
    NotFound(PathBuf),
    /// The ledger sets these tolerance options to a value other than
    /// Beancount's default: format version 1 specifies the defaults only
    /// (`rledger dump` exits 1).
    OutsideFormat(Vec<&'static str>),
    /// The loader failed as a whole, not for an error in the ledger
    /// (`rledger dump` exits 2).
    Load(ProcessError),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "{} not found", path.display()),
            Self::OutsideFormat(options) => write!(
                f,
                "option {}: not the default; ledger JSON version 1 specifies the defaults only",
                options.join(", ")
            ),
            Self::Load(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            _ => None,
        }
    }
}

/// Load the ledger whose root file is `file` as Beancount does and return
/// its document.
///
/// `options` are the loader's; `beancount_mode` is set whatever its value.
/// Errors in the ledger are part of the document, not a [`Failure`].
///
/// # Errors
///
/// [`Failure`]: the file does not exist, the ledger is outside format
/// version 1, or the loader fails as a whole.
pub fn load(file: &Path, options: &LoadOptions) -> Result<LedgerJson, Failure> {
    load_with_ledger(file, options).map(|(doc, _)| doc)
}

/// [`load`], and the loaded ledger the document was made from.
///
/// # Errors
///
/// As [`load`].
pub fn load_with_ledger(
    file: &Path,
    options: &LoadOptions,
) -> Result<(LedgerJson, Ledger), Failure> {
    if !file.is_file() {
        return Err(Failure::NotFound(file.to_path_buf()));
    }
    load_from(
        crate::Loader::new(),
        file,
        options,
        &paths::Paths::new(file),
    )
}

/// [`load_with_ledger`], every file read through `fs`: a
/// [`VirtualFileSystem`] loads a ledger held in memory.
///
/// # Errors
///
/// As [`load`]; [`Failure::NotFound`] when `fs` has no `file`.
pub fn load_with_fs(
    file: &Path,
    options: &LoadOptions,
    fs: Box<dyn FileSystem>,
) -> Result<(LedgerJson, Ledger), Failure> {
    if !fs.exists(file) {
        return Err(Failure::NotFound(file.to_path_buf()));
    }
    let paths = paths::Paths::in_memory(&fs.normalize(file));
    load_from(
        crate::Loader::new().with_filesystem(fs),
        file,
        options,
        &paths,
    )
}

fn load_from(
    mut loader: crate::Loader,
    file: &Path,
    options: &LoadOptions,
    paths: &paths::Paths,
) -> Result<(LedgerJson, Ledger), Failure> {
    let options = LoadOptions {
        beancount_mode: true,
        ..options.clone()
    };
    // Parsing, and the padding the document adds, in the same mode.
    let _beancount = rustledger_core::openpixie::scope(true);
    // `crate::load` in two steps, as `rledger check` loads: the loader folds
    // the parse errors of a file into one error with no place, and the format
    // has one error per parse error, at its line.
    if options.path_security {
        loader = loader.with_path_security(true);
    }
    let mut raw = loader
        .load(file)
        .map_err(|e| Failure::Load(ProcessError::from(e)))?;
    let parse_failures = raw.take_parse_errors();
    let mut errors = Vec::new();
    for failure in &parse_failures {
        errors.extend(crate::parse_errors_to_ledger_errors(
            failure,
            &raw.source_map,
        ));
    }
    super::drop_unparsed(&mut raw, &parse_failures);
    // Beancount's pad step raises on a `custom` entry with no values: no pad
    // pads, the `pad` entries stay, and the loader reports the plugin.
    let pads_fail = raw
        .directives
        .iter()
        .any(|d| matches!(&d.value, rustledger_core::Directive::Custom(c) if c.values.is_empty()));
    let pads: Vec<_> = if pads_fail {
        raw.directives
            .extract_if(.., |d| {
                matches!(d.value, rustledger_core::Directive::Pad(_))
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut ledger = crate::process(raw, &options).map_err(Failure::Load)?;
    if pads_fail {
        ledger.directives.extend(pads);
        let mut error = LedgerError::error(
            "PLUGIN",
            "Error applying plugin \"beancount.ops.pad\": a custom entry has no values",
        )
        .with_phase("plugin");
        error.plugin = Some("beancount.ops.pad".to_string());
        ledger.errors.push(error);
    }
    // The option diagnostics, as `rledger check` adds them: the errors, and
    // a deprecated option (E7004), which Beancount reports as an error.
    errors.extend(
        crate::option_warnings_to_errors(&ledger.options.warnings)
            .into_iter()
            .filter(|e| e.severity == ErrorSeverity::Error || e.code == "E7004")
            .map(|mut e| {
                e.severity = ErrorSeverity::Error;
                e
            }),
    );
    errors.append(&mut ledger.errors);
    ledger.errors = errors;
    let changed = changed_tolerance_options(&ledger.options);
    if !changed.is_empty() {
        return Err(Failure::OutsideFormat(changed));
    }
    let doc = build::document_in(&ledger, paths, !pads_fail);
    Ok((doc, ledger))
}

/// The document's text: Python's `json.dumps(…, ensure_ascii=False,
/// indent=2)` and a final newline, the bytes `rledger dump` prints.
#[must_use]
pub fn to_string(doc: &LedgerJson) -> String {
    json::pretty(&to_json(doc))
}

/// The document as a JSON value.
#[must_use]
pub fn to_json(doc: &LedgerJson) -> json::Json {
    write::document(doc)
}

/// The options that change how Beancount computes numbers, set to a value
/// other than Beancount's default: format version 1 specifies the defaults
/// only (`docs/ledger-json.md`, "Command").
#[must_use]
pub fn changed_tolerance_options(options: &crate::Options) -> Vec<&'static str> {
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
