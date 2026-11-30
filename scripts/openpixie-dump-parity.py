#!/usr/bin/env python3
"""`rledger dump` against `bk ledger dump`, the reference (openpixie fork only).

Runs both programs on each fixture ledger of a bookkeeper checkout and compares
the two documents after every error message is set to "" (bookkeeper
`docs/ledger-json.md`, "Equality"). Prints one line per ledger and mode, and a
unified diff for each that differs. Exit 0 when all are equal.

    uv run --project BOOKKEEPER_DIR scripts/openpixie-dump-parity.py BOOKKEEPER_DIR \
        [RLEDGER] [--ledger DIR]... [--diff-lines N]

BOOKKEEPER_DIR is a checkout of openpixie/bookkeeper with `uv sync` done: the
reference runs as `uv run bk ledger dump` in it, and its environment gives
`jsonschema`, with which each rledger document is validated against
`docs/ledger-json.schema.json`. RLEDGER defaults to `target/release/rledger`.

The ledgers: bookkeeper's `ledger/` and every `main.beancount` under its
`tests/`, the fork's `crates/rustledger/tests/fixtures/dump/*`, and each
`--ledger DIR` (a directory with a `main.beancount`).

Each ledger runs in two modes:

- `bare`: the root file's `plugin` lines made comments (same line numbers), for
  both programs.
- `plugins`: Beancount with the root file as it is; rledger with each
  bookkeeper plugin line replaced by its native port (`entity_balance`;
  `recurring` with the JSON config bookkeeper's shadow run writes). Only for a
  ledger that has a plugin line.

A ledger is copied to a temporary directory first, without `journal/`.
"""

import argparse
import difflib
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

PLUGIN = re.compile(r'^(\s*)plugin\s+"([^"]+)"(.*)$')
PORTS = {
    "bookkeeper.plugins.entity_balance": "entity_balance",
    "bookkeeper.plugins.recurring": "recurring",
}


def fixtures(bookkeeper: Path) -> list[Path]:
    """Every committed ledger: bookkeeper's `ledger/` and each `main.beancount`
    under `tests/` (the list `tests/ledger/test_dump.py` keeps)."""
    roots = {bookkeeper / "ledger"}
    roots |= {path.parent for path in (bookkeeper / "tests").rglob("main.beancount")}
    return sorted(roots)


FORK_FIXTURES = Path(__file__).resolve().parent.parent / "crates/rustledger/tests/fixtures/dump"


def comparable(text: str) -> str:
    doc = json.loads(text)
    for error in doc["errors"]:
        error["message"] = ""
    return json.dumps(doc, ensure_ascii=False, indent=2) + "\n"


def copy(source: Path, target: Path) -> Path:
    shutil.copytree(
        source, target, ignore=shutil.ignore_patterns("journal", "expected.json")
    )
    return target


def rewrite_plugins(root: Path, replace) -> bool:
    """Each `plugin` line of `root` given to `replace`; True when there was one."""
    lines = root.read_text(encoding="utf-8").split("\n")
    found = False
    for i, line in enumerate(lines):
        match = PLUGIN.match(line)
        if match:
            found = True
            lines[i] = replace(match)
    root.write_text("\n".join(lines), encoding="utf-8")
    return found


def recurring_config(bookkeeper: Path, ledger_dir: Path, target: Path) -> None:
    code = (
        "import json, sys; from pathlib import Path; "
        "from bookkeeper.shadow.rledger import recurring_config; "
        "print(json.dumps(recurring_config(Path(sys.argv[1]))))"
    )
    done = subprocess.run(
        ["uv", "run", "--quiet", "python", "-c", code, str(ledger_dir)],
        cwd=bookkeeper,
        capture_output=True,
        text=True,
        check=True,
    )
    target.write_text(done.stdout, encoding="utf-8")


def bk_dump(bookkeeper: Path, ledger_dir: Path) -> str:
    done = subprocess.run(
        ["uv", "run", "--quiet", "bk", "ledger", "dump"],
        cwd=bookkeeper,
        env={**_env(), "BK_LEDGER_DIR": str(ledger_dir)},
        capture_output=True,
        text=True,
        check=False,
    )
    if done.returncode:
        raise RuntimeError(f"bk ledger dump failed: {done.stderr}")
    return done.stdout


def rledger_dump(rledger: Path, ledger_dir: Path) -> str:
    done = subprocess.run(
        [str(rledger), "dump", str(ledger_dir / "main.beancount")],
        capture_output=True,
        text=True,
        check=False,
    )
    if done.returncode:
        raise RuntimeError(f"rledger dump failed: {done.stderr}")
    return done.stdout


def _env() -> dict:
    import os

    return {k: v for k, v in os.environ.items() if not k.startswith("BK_")}


def compare(name: str, expected: str, got: str, diff_lines: int) -> bool:
    expected, got = comparable(expected), comparable(got)
    if expected == got:
        print(f"equal   {name}")
        return True
    print(f"DIFFER  {name}")
    diff = difflib.unified_diff(
        expected.splitlines(), got.splitlines(), "bk ledger dump", "rledger dump", lineterm="", n=2
    )
    for i, line in enumerate(diff):
        if i >= diff_lines:
            print("    ...")
            break
        print(f"    {line}")
    return False


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("bookkeeper", type=Path)
    parser.add_argument("rledger", type=Path, nargs="?", default=Path("target/release/rledger"))
    parser.add_argument("--diff-lines", type=int, default=60)
    parser.add_argument("--only", help="only the ledgers whose path contains this text")
    parser.add_argument("--ledger", type=Path, action="append", default=[])
    args = parser.parse_args()
    bookkeeper = args.bookkeeper.resolve()
    rledger = args.rledger.resolve()
    schema = json.loads((bookkeeper / "docs/ledger-json.schema.json").read_text(encoding="utf-8"))
    try:
        import jsonschema
    except ImportError:
        jsonschema = None
        print("jsonschema not found: documents not validated (run with uv run --project)")
    ledgers = [(s, f"bookkeeper/{s.relative_to(bookkeeper)}") for s in fixtures(bookkeeper)]
    fork = [d for d in sorted(FORK_FIXTURES.iterdir()) if (d / "expected.json").is_file()]
    ledgers += [(d.resolve(), str(d)) for d in args.ledger]
    total = equal = valid = 0

    def rledger_checked(ledger_dir: Path) -> str:
        nonlocal valid
        text = rledger_dump(rledger, ledger_dir)
        if jsonschema is not None:
            jsonschema.validate(json.loads(text), schema)
            valid += 1
        return text

    with tempfile.TemporaryDirectory() as tmp:
        # The fork's fixtures as they are, in one copy (one includes a file
        # beside it): no plugin line to change.
        fork_copy = Path(tmp) / "fork"
        shutil.copytree(FORK_FIXTURES, fork_copy)
        for source in fork:
            ledger_dir = fork_copy / source.name
            total += 1
            equal += compare(
                f"fork/{source.name}", bk_dump(bookkeeper, ledger_dir),
                rledger_checked(ledger_dir), args.diff_lines,
            )
        for source, name in ledgers:
            if args.only and args.only not in name:
                continue
            work = Path(tmp) / name.strip("/").replace("/", "_")
            # bare: plugin lines made comments, for both.
            bare = copy(source, work / "bare")
            has_plugins = rewrite_plugins(
                bare / "main.beancount", lambda m: f"{m[1]}; plugin {m[2]!r}"
            )
            total += 1
            equal += compare(
                f"{name} bare", bk_dump(bookkeeper, bare), rledger_checked(bare),
                args.diff_lines,
            )
            if not has_plugins:
                continue
            # plugins: Beancount with the Python plugins, rledger with the ports.
            python = copy(source, work / "python")
            native = copy(source, work / "native")
            config = work / "recurring.json"
            recurring_config(bookkeeper, native, config)

            def port(match):
                module = match[2]
                if module not in PORTS:
                    return match[0]
                if PORTS[module] == "recurring":
                    return f'{match[1]}plugin "recurring" "{config}"'
                return f'{match[1]}plugin "{PORTS[module]}"'

            rewrite_plugins(native / "main.beancount", port)
            total += 1
            equal += compare(
                f"{name} plugins", bk_dump(bookkeeper, python), rledger_checked(native),
                args.diff_lines,
            )
    print(f"{equal} of {total} equal; {valid} rledger documents valid against the schema")
    return 0 if equal == total else 1


if __name__ == "__main__":
    sys.exit(main())
