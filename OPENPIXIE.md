# openpixie fork of rustledger

A fork of [rustledger/rustledger](https://github.com/rustledger/rustledger) that adds one native plugin for [openpixie/bookkeeper](https://github.com/openpixie/bookkeeper). Everything else is upstream.

## Branches

- `main`: upstream's `main`, unchanged. Never commit to it. Update it with "Sync fork" on GitHub or `git push origin upstream/main:main`.
- `openpixie`: one upstream commit plus the commits of this fork, on top. bookkeeper builds `rledger` from a commit of this branch (`deploy/rledger/build.sh` in bookkeeper pins it).

## What the fork adds

| Path | Change |
|---|---|
| `crates/rustledger-plugin/src/native/plugins/entity_balance.rs` | New file: the plugin and its unit tests. |
| `crates/rustledger-plugin/src/native/plugins/mod.rs` | Two lines: `mod entity_balance;` and its `pub use`. |
| `crates/rustledger-plugin/src/native/mod.rs` | One line in `build_global_registry`. |
| `crates/rustledger-loader/tests/native_plugin_determinism.rs` | One fixture: upstream's test needs one per native plugin. |
| `OPENPIXIE.md` | This file. |

Each added line in an upstream file ends with `// openpixie (OPENPIXIE.md)`. No `Cargo.toml` or `Cargo.lock` change: the plugin uses crates `rustledger-plugin` already depends on.

`entity_balance` requires each transaction to balance per entity (the second account component) and per currency. It is the port of the Python plugin `bookkeeper.plugins.entity_balance`, which stays the reference: change the Python plugin first, then this one, and compare the two with bookkeeper's shadow run (`bk shadow check`).

Run it with `rledger check --native-plugin entity_balance FILE` or a `plugin "entity_balance"` line.

## Take upstream's changes

```bash
git remote add upstream https://github.com/rustledger/rustledger   # once
git fetch upstream
git switch openpixie
git rebase upstream/main            # or a release tag, such as v0.25.0
cargo test -p rustledger-plugin --lib entity_balance
git push --force-with-lease origin openpixie
```

A conflict can only be in the added lines, when upstream changes the line next to one. Keep both sides. When upstream changes the plugin types (`PluginInput`, `PostingData`, `CostNumberData`), the compiler names what to change in `entity_balance.rs`.

Then, in bookkeeper: put the new commit of `openpixie` in `deploy/rledger/build.sh`, run it, deploy the binary and read the `shadow` lines. `error_diffs=0` says the two plugins still agree.
