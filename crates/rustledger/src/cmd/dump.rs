//! `rledger dump`: the loaded ledger as one JSON document, in the ledger JSON
//! format version 1 of openpixie/bookkeeper (`docs/ledger-json.md`).
//!
//! The format is a contract: `bk ledger dump` writes it from Beancount, this
//! command from rustledger, and the two must give the same bytes once every
//! error message is blank. The rules are in that document; this file follows
//! its sections. openpixie fork only (`OPENPIXIE.md`).

use anyhow::{Context, Result};
use clap::Parser;
use rustledger_loader::openpixie::ledger_json::{self, Failure};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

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

/// Run the command: [`ledger_json::load`], then [`ledger_json::to_string`].
///
/// The document goes to stdout: exit 0, also when the ledger has errors (they
/// are in the document). Exit 1 when the file does not exist or
/// the ledger is outside format version 1. Warnings go to stderr.
///
/// # Errors
///
/// When the ledger cannot be loaded or stdout cannot be written.
pub fn run(args: &Args) -> Result<ExitCode> {
    let (doc, ledger) =
        match ledger_json::load_with_ledger(&args.file, &options(&args.native_plugins)) {
            Ok(loaded) => loaded,
            Err(failure @ (Failure::NotFound(_) | Failure::OutsideFormat(_))) => {
                eprintln!("error: {failure}");
                return Ok(ExitCode::from(1));
            }
            Err(Failure::Load(e)) => {
                return Err(e).with_context(|| format!("loading {}", args.file.display()));
            }
        };
    for warning in &doc.warnings {
        eprintln!("{warning}");
    }
    let text = ledger_json::to_string(&doc);
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .context("writing the document")?;
    // Freeing a ledger and its document of many thousand entries takes longer
    // than writing them; the process ends here.
    std::mem::forget(doc);
    std::mem::forget(ledger);
    Ok(ExitCode::SUCCESS)
}

/// The load options of `rledger dump`: `native_plugins` run as
/// `--native-plugin`, with the host's plugin budget.
pub fn options(native_plugins: &[String]) -> rustledger_loader::LoadOptions {
    rustledger_loader::LoadOptions {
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
    }
}

/// The document of the ledger whose root file is `file` and the warnings of
/// its load, as `rledger dump` writes them.
///
/// # Errors
///
/// [`Failure`], as [`ledger_json::load`].
pub fn dump(file: &Path, native_plugins: &[String]) -> Result<ledger_json::LedgerJson, Failure> {
    ledger_json::load(file, &options(native_plugins))
}
