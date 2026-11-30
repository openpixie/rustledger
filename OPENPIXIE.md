# openpixie fork of rustledger

A fork of [rustledger/rustledger](https://github.com/rustledger/rustledger) that adds two native plugins and the `rledger dump` command for [openpixie/bookkeeper](https://github.com/openpixie/bookkeeper). Everything else is upstream.

## Branches

- `main`: upstream's `main`, unchanged. Never commit to it. Update it with "Sync fork" on GitHub or `git push origin upstream/main:main`.
- `openpixie`: upstream's `main` at one commit, plus the commits of this fork, on top. bookkeeper builds `rledger` from a commit of this branch (`deploy/rledger/build.sh` in bookkeeper pins it).

## What the fork adds

| Path | Change |
|---|---|
| `crates/rustledger-plugin/src/native/plugins/entity_balance.rs` | New file: the plugin and its unit tests. |
| `crates/rustledger-plugin/src/native/plugins/recurring.rs` | New file: the plugin and its unit tests. |
| `crates/rustledger-plugin/src/native/plugins/mod.rs` | Two lines per plugin: its `mod` and its `pub use`. |
| `crates/rustledger-plugin/src/native/mod.rs` | One line per plugin in `build_global_registry`. |
| `crates/rustledger-loader/tests/native_plugin_determinism.rs` | One fixture per plugin: upstream's test needs one per native plugin. |
| `crates/rustledger/src/cmd/dump.rs` | New: `rledger dump`, a serializer over `ledger_json`. |
| `crates/rustledger/tests/openpixie_dump_test.rs`, `crates/rustledger/tests/fixtures/dump/` | New: its tests and fixture ledgers, each with the document `bk ledger dump` writes for it. |
| `crates/rustledger-core/src/openpixie.rs` | New: Beancount mode (a scoped, per-thread flag), Beancount's arithmetic and posting order, and the `openpixie_return!` and `openpixie_continue!` macros of the hooks. |
| `crates/rustledger-loader/src/openpixie.rs` | New: Beancount's load order (relative file name), root-file plugins only, hidden files out of include globs, entries with a parse error left out, compound costs with a left-out part, categorisation and booking failures, the plugin of an error, metadata order after a plugin. |
| `crates/rustledger-loader/src/openpixie/booking.rs` | New: Beancount's booking of one transaction where rledger books otherwise: categorisation, reduction and interpolation failures, compound costs, `AVERAGE` and `NONE`. |
| `crates/rustledger-loader/src/openpixie/ledger_json.rs`, `ledger_json/` | New: the ledger JSON format for a library caller: `ledger_json::load` returns the document as typed values, `ledger_json::to_string` writes its bytes. |
| `crates/rustledger-core/src/lib.rs`, `decimal.rs` | The module; Beancount's sum in `add_python_scale` and `checked_add_python_scale`. |
| `crates/rustledger-booking/src/lib.rs`, `interpolate.rs`, `book.rs` | Beancount's weights, residual sums and quotients; no date on a lot whose units were interpolated. |
| `crates/rustledger-loader/src/lib.rs`, `process.rs` | The module; `LoadOptions::beancount_mode` and `LedgerError::plugin`; the scope of the mode in `load`, `load_with_fs`, `process` and the parallel parse; the hooks of the load order, glob, categorisation, booking failures, posting order, error plugin and metadata order. |
| `crates/rustledger-parser/src/cst/convert.rs` | `+`, `-` and `*` of a number expression as Python computes them. |
| `crates/rustledger-plugin/src/native/plugins/document_discovery.rs` | A found document beside a `document` entry naming it. |
| `crates/rustledger/src/cmd/mod.rs`, `src/bin/rledger.rs`, `skills/rledger/references/commands.md` | The `dump` subcommand, and its line in the skill (`skill_drift_test`). |
| `scripts/openpixie-dump-parity.py` | New: `rledger dump` against `bk ledger dump` on bookkeeper's fixture ledgers. |
| `OPENPIXIE.md` | This file. |

Each added line in an upstream file ends with `// openpixie (OPENPIXIE.md)`; no upstream line is changed or removed. No `Cargo.toml` or `Cargo.lock` change: the plugins and the command use crates their crate already depends on (`recurring.rs` has its own SHA-256 for that reason).

`entity_balance` requires each transaction to balance per entity (the second account component) and per currency. It is the port of the Python plugin `bookkeeper.plugins.entity_balance`, which stays the reference: change the Python plugin first, then this one, and compare the two with bookkeeper's shadow run (`bk shadow check`).

Run it with `rledger check --native-plugin entity_balance FILE` or a `plugin "entity_balance"` line.

`recurring` detects the recurring series of the ledger: one `custom "recurring-series"` entry per series and a link on each charge. It is the port of `bookkeeper.plugins.recurring` and the modules it calls (`recurring.rows`, `merchants`, `detect`, `bills`, `store.marks`), which stay the reference. It reads no YAML: its config is the path of one JSON file that bookkeeper writes from the ledger's config files (`bookkeeper.shadow.rledger.recurring_config`). Run it with a `plugin "recurring" "/path/recurring.json"` line. The file's head says where it can differ from Python (the last digit of a 28-digit quotient, Unicode tables).

## `rledger dump`

`rledger dump FILE [--native-plugin NAME]...` prints the loaded ledger as one JSON document, in the ledger JSON format of bookkeeper (`docs/ledger-json.md` and `docs/ledger-json.schema.json` there; `bk ledger dump` is the reference). Two documents of one ledger are byte-equal once every error message is blank. Exit 0 also when the ledger has errors; exit 1 when the file does not exist or the ledger sets a tolerance option to a value other than Beancount's default. Warnings (a tie between files) go to stderr.

The command loads with `LoadOptions { beancount_mode: true, .. }`, through `ledger_json::load` (below); a load without it computes as upstream does, also beside a Beancount-mode load on another thread. The mode is a per-thread flag that the loader sets for the time of one load (`rustledger_core::openpixie::scope`), on the thread that loads and on the threads it parses on; no state outlives the load. In that mode the engine, as Beancount does:

- sorts by Beancount's key and the file's path relative to the root file's directory before booking;
- runs the root file's `plugin` lines only, and leaves hidden files out of an include glob;
- leaves out an entry that holds a parse error;
- weighs a posting at its per-unit cost or price times its units, and adds, multiplies and divides with Python `decimal` at precision 28, number expressions included;
- solves a compound cost with a left-out part (`{1.2 # EUR}`) as Beancount does (the part from the balance, then `(total + per × |units|) / |units|`), and on a reduction matches it as `{EUR}`, whatever the written part;
- leaves a lot whose units were interpolated without a date;
- orders a transaction's postings by currency group;
- leaves out a transaction with a posting it cannot put in a currency group (`-1 HOOL {}` with no lot to take the cost currency from), with units whose currency it cannot resolve, or with more than one auto-posting (one error, at the last), and the currency group of a failed reduction or interpolation; a reducing posting on an account with no position against it, or under `NONE`, is an augmentation; a reduction under `AVERAGE` fails ("AVERAGE method is not supported", as Beancount 3);
- keeps a found document beside a `document` entry naming it.

`rustledger_loader::load` with `beancount_mode` gives Beancount's entries, but not the whole document. `rustledger_loader::openpixie::ledger_json::load` (features `plugins` and `validation`, both in `full`) adds the rest: one error per parse error (the loader folds a file's parse errors into one) with the directives that failed to parse left out, the option diagnostics (upstream keeps them in `Options::warnings`), Beancount's failing pad step on a `custom` entry with no values, the padding transactions, `diff_amount`, the kind of each error, the Python module of a ported plugin, the ties between files (typed, `ledger_json::Tie`), and the refusal of a tolerance option as a `Failure` value. Each entry names the index of its directive in the `Ledger` that `load_with_ledger` returns, and says whether it is a padding transaction. `load_with_fs` loads a ledger through a `FileSystem`, such as a `VirtualFileSystem` in memory. The module re-exports the types its values hold, so a caller depends on `rustledger-loader` only; its doc gives the Cargo line. `rledger dump` is `load` and `ledger_json::to_string`:

```rust
use rustledger_loader::openpixie::ledger_json;

let doc = ledger_json::load(path, &rustledger_loader::LoadOptions::default())?;
let text = ledger_json::to_string(&doc); // the bytes `rledger dump` prints
```

Compare it with the reference on bookkeeper's fixture ledgers:

```bash
cargo build --release -p rustledger
uv run --project ../bookkeeper scripts/openpixie-dump-parity.py ../bookkeeper
cargo test -p rustledger --test openpixie_dump_test
OPENPIXIE_BOOKKEEPER_DIR=../bookkeeper cargo test -p rustledger --test openpixie_dump_test the_library
```

The last line also compares the library's document with `rledger dump`'s on bookkeeper's fixture ledgers.

When the format changes in bookkeeper, regenerate each `expected.json` with `bk ledger dump` (every error message blank).

## Take upstream's changes

```bash
git remote add upstream https://github.com/rustledger/rustledger   # once
git fetch upstream
git switch openpixie
git rebase upstream/main            # or a release tag, such as v0.25.0
cargo test -p rustledger-plugin --lib entity_balance
cargo test -p rustledger-plugin --lib recurring
cargo test -p rustledger-loader --test native_plugin_determinism
cargo test -p rustledger --test openpixie_dump_test
git push --force-with-lease origin openpixie
```

A conflict can only be in the added lines, when upstream changes the line next to one. Keep both sides. When upstream changes the plugin types (`PluginInput`, `PostingData`, `CostNumberData`), the compiler names what to change in `entity_balance.rs` and `recurring.rs`.

Then, in bookkeeper: put the new commit of `openpixie` in `deploy/rledger/build.sh`, run it, deploy the binary and read the `shadow` lines. `error_diffs=0`, `series_diffs=0` and `link_diffs=0` say the plugins still agree with their Python references.
