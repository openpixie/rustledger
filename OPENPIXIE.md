# openpixie fork of rustledger

A fork of [rustledger/rustledger](https://github.com/rustledger/rustledger) that adds two native plugins for [openpixie/bookkeeper](https://github.com/openpixie/bookkeeper). Everything else is upstream.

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
| `OPENPIXIE.md` | This file. |

Each added line in an upstream file ends with `// openpixie (OPENPIXIE.md)`. No `Cargo.toml` or `Cargo.lock` change: the plugins use crates `rustledger-plugin` already depends on (`recurring.rs` has its own SHA-256 for that reason).

`entity_balance` requires each transaction to balance per entity (the second account component) and per currency. It is the port of the Python plugin `bookkeeper.plugins.entity_balance`, which stays the reference: change the Python plugin first, then this one, and compare the two with bookkeeper's shadow run (`bk shadow check`).

Run it with `rledger check --native-plugin entity_balance FILE` or a `plugin "entity_balance"` line.

`recurring` detects the recurring series of the ledger: one `custom "recurring-series"` entry per series and a link on each charge. It is the port of `bookkeeper.plugins.recurring` and the modules it calls (`recurring.rows`, `merchants`, `detect`, `bills`, `store.marks`), which stay the reference. It reads no YAML: its config is the path of one JSON file that bookkeeper writes from the ledger's config files (`bookkeeper.shadow.rledger.recurring_config`). Run it with a `plugin "recurring" "/path/recurring.json"` line. The file's head says where it can differ from Python (the last digit of a 28-digit quotient, Unicode tables).

## Take upstream's changes

```bash
git remote add upstream https://github.com/rustledger/rustledger   # once
git fetch upstream
git switch openpixie
git rebase upstream/main            # or a release tag, such as v0.25.0
cargo test -p rustledger-plugin --lib entity_balance
cargo test -p rustledger-plugin --lib recurring
cargo test -p rustledger-loader --test native_plugin_determinism
git push --force-with-lease origin openpixie
```

A conflict can only be in the added lines, when upstream changes the line next to one. Keep both sides. When upstream changes the plugin types (`PluginInput`, `PostingData`, `CostNumberData`), the compiler names what to change in `entity_balance.rs` and `recurring.rs`.

Then, in bookkeeper: put the new commit of `openpixie` in `deploy/rledger/build.sh`, run it, deploy the binary and read the `shadow` lines. `error_diffs=0`, `series_diffs=0` and `link_diffs=0` say the plugins still agree with their Python references.
