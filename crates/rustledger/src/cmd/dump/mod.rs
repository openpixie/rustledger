//! `rledger dump`: the loaded ledger as one JSON document, in the ledger JSON
//! format version 1 of openpixie/bookkeeper (`docs/ledger-json.md`).
//!
//! The format is a contract: `bk ledger dump` writes it from Beancount, this
//! command from rustledger, and the two must give the same bytes once every
//! error message is blank. The rules are in that document; this file follows
//! its sections. openpixie fork only (`OPENPIXIE.md`).

mod document;
pub mod json;
mod paths;

use anyhow::{Context, Result};
use clap::Parser;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub use document::{changed_tolerance_options, document};

/// Print the loaded ledger as one JSON document (ledger JSON format 1).
#[derive(Parser, Debug)]
#[command(about = "Print the loaded ledger as one JSON document (ledger JSON format 1)")]
pub struct Args {
    /// The root file of the ledger.
    #[arg(value_name = "FILE")]
    pub file: PathBuf,

    /// Run a built-in native plugin as well, as `check --native-plugin` does
    /// (repeatable).
    #[arg(long = "native-plugin", value_name = "NAME")]
    pub native_plugins: Vec<String>,
}

/// [`run`] for `rledger dump`: an error that stops the command is printed
/// and exits 2, as `rledger check` exits for one.
pub fn main(args: &Args) -> ExitCode {
    run(args).unwrap_or_else(|e| {
        if crate::pager::is_broken_pipe(&e) {
            return ExitCode::SUCCESS;
        }
        eprintln!("error: {e:#}");
        ExitCode::from(2)
    })
}

/// Run the command.
///
/// The document goes to stdout: exit 0, also when the ledger has errors (they
/// are in the document). Exit 1 when the file does not exist or
/// the ledger is outside format version 1. Warnings go to stderr.
///
/// # Errors
///
/// When the ledger cannot be loaded or stdout cannot be written.
pub fn run(args: &Args) -> Result<ExitCode> {
    if !args.file.is_file() {
        eprintln!("error: {} not found", args.file.display());
        return Ok(ExitCode::from(1));
    }
    let (dumped, ledger, doc) = match build(&args.file, &args.native_plugins)? {
        Ok(built) => built,
        Err(message) => {
            eprintln!("error: {message}");
            return Ok(ExitCode::from(1));
        }
    };
    for warning in &dumped.warnings {
        eprintln!("{warning}");
    }
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(dumped.text.as_bytes())
        .and_then(|()| stdout.flush())
        .context("writing the document")?;
    // Freeing a ledger and its document of many thousand entries takes longer
    // than writing them; the process ends here.
    std::mem::forget(doc);
    std::mem::forget(ledger);
    Ok(ExitCode::SUCCESS)
}

/// A ledger's document and the warnings of its load.
#[derive(Debug)]
pub struct Dumped {
    /// The document, with its final newline.
    pub text: String,
    /// One line per warning (`docs/ledger-json.md`, "Ties between files").
    pub warnings: Vec<String>,
}

/// The document of the ledger whose root file is `file`, or why the ledger
/// is outside format version 1. `native_plugins` run as `--native-plugin`.
///
/// # Errors
///
/// When the loader fails as a whole (not for errors in the ledger).
pub fn dump(file: &Path, native_plugins: &[String]) -> Result<Result<Dumped, String>> {
    Ok(build(file, native_plugins)?.map(|(dumped, _, _)| dumped))
}

fn build(
    file: &Path,
    native_plugins: &[String],
) -> Result<Result<(Dumped, rustledger_loader::Ledger, json::Json), String>> {
    let options = rustledger_loader::LoadOptions {
        extra_plugins: native_plugins
            .iter()
            .map(|name| rustledger_loader::ExtraPlugin {
                name: name.clone(),
                config: None,
            })
            .collect(),
        plugin_max_time_secs: crate::plugin_budget::max_time_secs(),
        plugin_max_memory_mb: crate::plugin_budget::max_memory_mb(),
        // The format's numbers and orders are Beancount's.
        beancount_mode: true,
        ..rustledger_loader::LoadOptions::default()
    };
    // Parsing, and the padding the document adds, in the same mode.
    let _beancount = rustledger_core::openpixie::scope(true);
    // `rustledger_loader::load` in two steps, as `rledger check` loads: the
    // loader folds the parse errors of a file into one error with no place,
    // and the format has one error per parse error, at its line.
    let mut raw = rustledger_loader::Loader::new()
        .load(file)
        .with_context(|| format!("loading {}", file.display()))?;
    let parse_failures = raw.take_parse_errors();
    let mut parse_errors = Vec::new();
    for failure in &parse_failures {
        parse_errors.extend(rustledger_loader::parse_errors_to_ledger_errors(
            failure,
            &raw.source_map,
        ));
    }
    rustledger_loader::openpixie::drop_unparsed(&mut raw, &parse_failures);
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
    let mut ledger = rustledger_loader::process(raw, &options)
        .with_context(|| format!("loading {}", file.display()))?;
    if pads_fail {
        ledger.directives.extend(pads);
        let mut error = rustledger_loader::LedgerError::error(
            "PLUGIN",
            "Error applying plugin \"beancount.ops.pad\": a custom entry has no values",
        )
        .with_phase("plugin");
        error.plugin = Some("beancount.ops.pad".to_string());
        ledger.errors.push(error);
    }
    // The option diagnostics, as `rledger check` adds them: the errors, and
    // a deprecated option (E7004), which Beancount reports as an error.
    parse_errors.extend(
        rustledger_loader::option_warnings_to_errors(&ledger.options.warnings)
            .into_iter()
            .filter(|e| e.severity == rustledger_loader::ErrorSeverity::Error || e.code == "E7004")
            .map(|mut e| {
                e.severity = rustledger_loader::ErrorSeverity::Error;
                e
            }),
    );
    parse_errors.append(&mut ledger.errors);
    ledger.errors = parse_errors;
    let changed = changed_tolerance_options(&ledger.options);
    if !changed.is_empty() {
        return Ok(Err(format!(
            "option {}: not the default; ledger JSON version 1 specifies the defaults only",
            changed.join(", ")
        )));
    }
    let (doc, warnings) = document(&ledger, file, !pads_fail);
    let text = json::pretty(&doc);
    Ok(Ok((Dumped { text, warnings }, ledger, doc)))
}
