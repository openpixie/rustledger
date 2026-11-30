//! `rledger dump` (openpixie fork only, `OPENPIXIE.md`): the ledger JSON
//! format of openpixie/bookkeeper (`docs/ledger-json.md`).
//!
//! Each directory of `fixtures/dump` holds a ledger and `expected.json`, the
//! document `bk ledger dump` (the Python reference) writes for it, every
//! error message blank. The two must be byte-equal once rledger's messages
//! are blank too ("Equality").

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dump")
}

fn root(name: &str) -> PathBuf {
    fixtures().join(name).join("main.beancount")
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rledger"))
        .args(args)
        .output()
        .expect("run rledger")
}

fn dump(name: &str) -> Output {
    let path = root(name);
    run(&["dump", path.to_str().expect("utf-8 path")])
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("UTF-8")
}

/// The document with every error message set to "": an error's keys are at
/// an indent of 6 spaces, and no other `message` key is.
fn comparable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("      \"message\": ") {
            out.push_str("      \"message\": \"\"");
            if rest.trim_end().ends_with(',') {
                out.push(',');
            }
            out.push('\n');
        } else {
            out.push_str(line);
        }
    }
    out
}

fn parsed(name: &str) -> Value {
    serde_json::from_str(&stdout(&dump(name))).expect("JSON")
}

fn entry<'a>(doc: &'a Value, kind: &str, lineno: i64) -> &'a Value {
    doc["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["type"] == kind && e["meta"]["lineno"] == lineno)
        .unwrap_or_else(|| panic!("no {kind} on line {lineno}"))
}

#[test]
fn each_fixture_equals_the_python_reference() {
    let mut names: Vec<String> = std::fs::read_dir(fixtures())
        .expect("fixtures")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        // A directory without `expected.json` holds files another fixture
        // includes.
        .filter(|name| fixtures().join(name).join("expected.json").is_file())
        .collect();
    names.sort();
    assert!(names.len() >= 14, "{names:?}");
    for name in names {
        let expected = std::fs::read_to_string(fixtures().join(&name).join("expected.json"))
            .expect("expected.json");
        let got = comparable(&stdout(&dump(&name)));
        assert!(
            got == expected,
            "{name}: rledger dump differs from bk ledger dump"
        );
    }
}

#[test]
fn two_runs_give_the_same_bytes() {
    for name in ["every-requirement", "numbers", "cross-file-tie"] {
        let first = dump(name);
        for _ in 0..3 {
            let again = dump(name);
            assert_eq!(first.stdout, again.stdout, "{name}");
            assert_eq!(first.stderr, again.stderr, "{name}");
        }
    }
}

#[test]
fn text_is_python_json_with_indent_2() {
    let text = stdout(&dump("every-requirement"));
    assert!(text.starts_with("{\n  \"schema\": 1,\n  \"entries\": [\n    {\n"));
    assert!(text.ends_with("}\n") && !text.ends_with("\n\n"));
    assert!(!text.contains('\t') && !text.contains(" \n"));
    assert!(
        !text.contains(env!("CARGO_MANIFEST_DIR")),
        "an absolute path"
    );
    // Empty array and object on one line.
    assert!(text.contains("\"tags\": [],"));
}

#[test]
fn every_entry_type_with_its_keys_in_order() {
    let text = stdout(&dump("every-requirement"));
    let doc: Value = serde_json::from_str(&text).expect("JSON");
    let mut types: Vec<&str> = doc["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["type"].as_str().expect("type"))
        .collect();
    types.sort_unstable();
    types.dedup();
    assert_eq!(
        types,
        [
            "balance",
            "close",
            "commodity",
            "custom",
            "document",
            "event",
            "note",
            "open",
            "pad",
            "price",
            "query",
            "transaction"
        ]
    );
    // Keys in the format's order: serde_json sorts them, so read the text.
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle}"));
    assert!(at("\"schema\"") < at("\"entries\""));
    assert!(at("\"errors\": [") < at("\"options\": {"));
    assert!(at("\"options\": {") < at("\"includes\": ["));
    let open = &text[at("\"type\": \"open\"")..];
    let keys = [
        "\"date\"",
        "\"meta\"",
        "\"account\"",
        "\"currencies\"",
        "\"booking\"",
    ];
    let places: Vec<usize> = keys.iter().map(|k| open.find(k).expect(k)).collect();
    assert!(places.windows(2).all(|w| w[0] < w[1]), "{places:?}");
}

#[test]
fn metadata_keeps_its_types_and_source_order() {
    let text = stdout(&dump("every-requirement"));
    let doc: Value = serde_json::from_str(&text).expect("JSON");
    let lunch = entry(&doc, "transaction", 25);
    let meta = &lunch["meta"];
    assert_eq!(meta["filename"], "main.beancount");
    assert_eq!(meta["text"], "plain");
    assert_eq!(meta["yes"], true);
    assert_eq!(meta["count"], serde_json::json!({"number": "12.50"}));
    assert_eq!(meta["day"], serde_json::json!({"date": "2024-01-31"}));
    assert_eq!(
        meta["cost"],
        serde_json::json!({"number": "3.10", "currency": "EUR"})
    );
    assert_eq!(meta["account"], "Assets:Bank");
    assert_eq!(meta["currency"], "EUR");
    assert_eq!(meta["tag"], "lunch");
    assert_eq!(
        meta["ratio"],
        serde_json::json!({"number": "2.333333333333333333333333333"})
    );
    assert_eq!(meta["nothing"], Value::Null);
    // Source order: `zeta` is written first.
    let lunch_text = &text[text.find("\"narration\": \"Lunch\"").expect("lunch") - 600..];
    let zeta = lunch_text.find("\"zeta\"").expect("zeta");
    let text_key = lunch_text.find("\"text\"").expect("text");
    let nothing = lunch_text.find("\"nothing\"").expect("nothing");
    assert!(zeta < text_key && text_key < nothing);
    assert_eq!(lunch["tags"], serde_json::json!(["a", "food"]));
    assert_eq!(lunch["links"], serde_json::json!(["receipt-1"]));
}

#[test]
fn every_posting_has_its_line() {
    let doc = parsed("every-requirement");
    let lunch = entry(&doc, "transaction", 25);
    let postings = lunch["postings"].as_array().expect("postings");
    assert_eq!(postings[0]["meta"]["lineno"], 37);
    assert_eq!(postings[0]["meta"]["note"], "posting meta");
    // The interpolated posting keeps its own line.
    assert_eq!(postings[1]["meta"]["lineno"], 39);
    assert_eq!(postings[1]["units"]["number"], "12.50");
}

#[test]
fn numbers_are_plain_with_their_scale_and_computed_as_beancount() {
    let doc = parsed("every-requirement");
    let buy = entry(&doc, "transaction", 41);
    let broker = &buy["postings"][0];
    assert_eq!(broker["units"]["number"], "3");
    assert_eq!(broker["cost"]["number"], "100.00");
    assert_eq!(broker["cost"]["date"], "2024-01-06");
    assert_eq!(broker["cost"]["label"], "lot1");
    assert_eq!(broker["price"]["number"], "100.3333333333333333333333333");
    let total = entry(&doc, "transaction", 46);
    assert_eq!(
        total["postings"][0]["cost"]["number"],
        "3.333333333333333333333333333"
    );
    assert_eq!(
        total["postings"][1]["units"]["number"],
        "-9.999999999999999999999999999"
    );
    let numbers = parsed("numbers");
    let compound = entry(&numbers, "transaction", 16);
    assert_eq!(
        compound["postings"][1]["units"]["number"],
        "-14.50000000000000000000000000"
    );
    let solved = entry(&numbers, "transaction", 30);
    assert_eq!(
        solved["postings"][0]["units"]["number"],
        "3.333333333333333333333333333"
    );
    assert_eq!(solved["postings"][0]["cost"]["date"], Value::Null);
}

#[test]
fn a_failed_balance_has_its_difference() {
    let doc = parsed("every-requirement");
    let failed = entry(&doc, "balance", 61);
    assert_eq!(
        failed["diff_amount"],
        serde_json::json!({"number": "-332.5000000000000000000000000", "currency": "EUR"})
    );
    let passed = entry(&doc, "balance", 22);
    assert_eq!(passed["diff_amount"], Value::Null);
    assert_eq!(passed["tolerance"], Value::Null);
    assert_eq!(entry(&doc, "balance", 63)["tolerance"], "0.01");
}

#[test]
fn padding_is_the_pad_and_the_transaction_beancount_inserts() {
    let doc = parsed("every-requirement");
    let pad = entry(&doc, "pad", 19);
    assert_eq!(pad["source_account"], "Equity:Opening");
    let padding = doc["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["flag"] == "P")
        .expect("padding");
    assert_eq!(padding["meta"]["lineno"], 19);
    assert_eq!(padding["meta"]["why"], "opening");
    assert_eq!(
        padding["narration"],
        "(Padding inserted for Balance of 50.00 EUR for difference 50.00 EUR)"
    );
    assert_eq!(padding["postings"][0]["meta"]["lineno"], 22);
    assert_eq!(padding["postings"][1]["meta"]["checked"], true);
}

#[test]
fn errors_are_the_ones_check_reports() {
    let doc = parsed("every-requirement");
    let dumped: Vec<(String, i64, String)> = doc["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .map(|e| {
            (
                e["filename"].as_str().expect("filename").to_string(),
                e["lineno"].as_i64().expect("lineno"),
                e["kind"].as_str().expect("kind").to_string(),
            )
        })
        .collect();
    assert_eq!(
        dumped,
        [
            ("main.beancount".to_string(), 57, "validation".to_string()),
            ("main.beancount".to_string(), 61, "balance".to_string()),
        ]
    );
    let path = root("every-requirement");
    let check = run(&["check", "--format", "json", path.to_str().expect("path")]);
    let report: Value = serde_json::from_slice(&check.stdout).expect("check JSON");
    let mut checked: Vec<(String, i64)> = report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter(|d| d["severity"] == "error")
        .map(|d| {
            let file = d["file"].as_str().expect("file");
            let name = Path::new(file).file_name().expect("name");
            (
                name.to_string_lossy().into_owned(),
                d["line"].as_i64().expect("line"),
            )
        })
        .collect();
    checked.sort();
    let places: Vec<(String, i64)> = dumped.into_iter().map(|(f, l, _)| (f, l)).collect();
    assert_eq!(places, checked);
}

#[test]
fn options_are_the_root_files_and_display_precision_is_the_option() {
    let doc = parsed("every-requirement");
    let options = &doc["options"];
    assert_eq!(options["title"], "Every requirement");
    assert_eq!(
        options["operating_currency"],
        serde_json::json!(["EUR", "USD"])
    );
    assert_eq!(
        options["display_precision"],
        serde_json::json!({"EUR": "0.01"})
    );
    assert_eq!(options["documents"], serde_json::json!(["docs"]));
    assert_eq!(options["booking_method"], "STRICT");
    assert_eq!(
        doc["includes"],
        serde_json::json!(["main.beancount", "other.beancount"])
    );
    let document = entry(&doc, "document", 53);
    assert_eq!(document["filename"], "docs/receipt.pdf");
}

#[test]
fn a_tie_between_files_books_by_filename_with_a_warning() {
    let output = dump("cross-file-tie");
    let doc: Value = serde_json::from_str(&stdout(&output)).expect("JSON");
    let sell = doc["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["narration"] == "Sell")
        .expect("sell");
    assert_eq!(sell["postings"][0]["cost"]["number"], "10");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "warning: 2024-01-02 line 4: entries in a.beancount, main.beancount have one sort \
         key; the dump books them in this file order, Beancount in the order it read the files\n"
    );
}

#[test]
fn a_tolerance_option_is_outside_the_format() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (line, name) in [
        (
            "option \"inferred_tolerance_default\" \"EUR:0.01\"",
            "inferred_tolerance_default",
        ),
        (
            "option \"tolerance_multiplier\" \"0.6\"",
            "tolerance_multiplier",
        ),
        (
            "option \"infer_tolerance_from_cost\" \"TRUE\"",
            "infer_tolerance_from_cost",
        ),
        (
            "option \"use_precise_interpolation\" \"TRUE\"",
            "use_precise_interpolation",
        ),
    ] {
        let path = dir.path().join("main.beancount");
        std::fs::write(&path, format!("{line}\n")).expect("write");
        let output = run(&["dump", path.to_str().expect("path")]);
        assert_eq!(output.status.code(), Some(1), "{line}");
        assert!(output.stdout.is_empty(), "{line}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(name),
            "{line}"
        );
    }
    // The default value is no change.
    let path = dir.path().join("main.beancount");
    std::fs::write(&path, "option \"tolerance_multiplier\" \"0.5\"\n").expect("write");
    assert!(
        run(&["dump", path.to_str().expect("path")])
            .status
            .success()
    );
}

#[test]
fn a_missing_file_exits_1() {
    let output = run(&["dump", "/nonexistent/main.beancount"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

/// The root file of each ledger to compare: every fixture here, and with
/// `OPENPIXIE_BOOKKEEPER_DIR` set to a bookkeeper checkout, its `ledger/` and
/// each `main.beancount` under its `tests/`.
fn every_root() -> Vec<PathBuf> {
    fn under(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                under(&path, out);
            } else if path.file_name().is_some_and(|n| n == "main.beancount") {
                out.push(path);
            }
        }
    }
    let mut roots = Vec::new();
    under(&fixtures(), &mut roots);
    if let Some(bookkeeper) = std::env::var_os("OPENPIXIE_BOOKKEEPER_DIR") {
        let bookkeeper = PathBuf::from(bookkeeper);
        let ledger = bookkeeper.join("ledger/main.beancount");
        if ledger.is_file() {
            roots.push(ledger);
        }
        under(&bookkeeper.join("tests"), &mut roots);
    }
    roots.sort();
    roots
}

/// The document a library caller gets: `ledger_json::load` with the
/// loader's default options, no process.
fn library_document(root: &Path) -> String {
    use rustledger_loader::openpixie::ledger_json;
    let doc = ledger_json::load(root, &rustledger_loader::LoadOptions::default())
        .unwrap_or_else(|e| panic!("{}: {e}", root.display()));
    ledger_json::to_string(&doc)
}

#[test]
fn the_library_gives_the_bytes_rledger_dump_prints() {
    let roots = every_root();
    assert!(roots.len() >= 16, "{roots:?}");
    for root in roots {
        let path = root.to_str().expect("utf-8 path");
        let printed = stdout(&run(&["dump", path]));
        assert!(
            library_document(&root) == printed,
            "{path}: the library's document differs from rledger dump"
        );
    }
}

#[test]
fn the_library_returns_the_documents_values() {
    use rustledger_loader::openpixie::ledger_json::{self, Body, ErrorKind};
    let doc = ledger_json::load(
        &root("categorisation-failure"),
        &rustledger_loader::LoadOptions::default(),
    )
    .expect("load");
    // Beancount leaves out the transactions it cannot categorise, and the
    // error is at the posting's line.
    let lines: Vec<i64> = doc
        .entries
        .iter()
        .filter(|e| matches!(e.body, Body::Transaction(_)))
        .filter_map(|e| e.meta.lineno)
        .collect();
    assert_eq!(lines, [6, 20]);
    let errors: Vec<(ErrorKind, i64)> = doc.errors.iter().map(|e| (e.kind, e.lineno)).collect();
    assert_eq!(
        errors,
        [
            (ErrorKind::Booking, 13),
            (ErrorKind::Booking, 17),
            (ErrorKind::Booking, 21)
        ]
    );
    assert_eq!(doc.options.title, "Beancount");
    assert_eq!(doc.includes, ["main.beancount"]);

    // A tolerance option is a failure value, not an exit.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("main.beancount");
    std::fs::write(&path, "option \"tolerance_multiplier\" \"0.6\"\n").expect("write");
    match ledger_json::load(&path, &rustledger_loader::LoadOptions::default()) {
        Err(ledger_json::Failure::OutsideFormat(options)) => {
            assert_eq!(options, ["tolerance_multiplier"]);
        }
        other => panic!("not refused: {other:?}"),
    }
    assert!(matches!(
        ledger_json::load(
            &dir.path().join("none.beancount"),
            &rustledger_loader::LoadOptions::default()
        ),
        Err(ledger_json::Failure::NotFound(_))
    ));
}

#[test]
fn loads_on_two_threads_with_different_options_do_not_affect_each_other() {
    // Beancount's numbers differ from rledger's on this ledger, so a mode
    // that leaked from one thread to the other would change a result.
    let root = root("computed-numbers");
    let upstream = |root: &Path| {
        let ledger = rustledger_loader::load(root, &rustledger_loader::LoadOptions::default())
            .expect("load");
        format!("{:?}", ledger.directives)
    };
    let expected_doc = library_document(&root);
    let expected_upstream = upstream(&root);
    assert_ne!(
        expected_upstream,
        {
            let options = rustledger_loader::LoadOptions {
                beancount_mode: true,
                ..rustledger_loader::LoadOptions::default()
            };
            let ledger = rustledger_loader::load(&root, &options).expect("load");
            format!("{:?}", ledger.directives)
        },
        "the two modes give one result: the test would prove nothing"
    );
    std::thread::scope(|scope| {
        let beancount = scope.spawn(|| {
            for _ in 0..20 {
                assert_eq!(library_document(&root), expected_doc);
            }
        });
        let plain = scope.spawn(|| {
            for _ in 0..20 {
                assert_eq!(upstream(&root), expected_upstream);
            }
        });
        beancount.join().expect("the Beancount-mode thread");
        plain.join().expect("the upstream thread");
    });
    // The calling thread is not left in Beancount mode.
    assert!(!rustledger_core::openpixie::beancount_mode());
}

#[test]
fn an_entry_says_whether_it_is_padding_and_names_its_directive() {
    use rustledger_loader::openpixie::ledger_json::{self, Body};
    let (doc, ledger) = ledger_json::load_with_ledger(
        &root("padding-negative-zero"),
        &ledger_json::LoadOptions::default(),
    )
    .expect("load");
    assert!(doc.entries.iter().any(ledger_json::Entry::is_padding));
    for entry in &doc.entries {
        match entry.directive {
            None => assert!(entry.is_padding()),
            Some(index) => {
                let directive = &ledger.directives[index].value;
                assert_eq!(directive.type_name(), entry.type_name());
                assert_eq!(directive.date(), entry.date);
            }
        }
        if let Body::Transaction(t) = &entry.body {
            assert_eq!(t.padding, entry.is_padding());
            assert_eq!(t.padding, t.flag == 'P' && entry.directive.is_none());
        }
    }
}

#[test]
fn a_tie_is_typed_and_prints_the_warning_text() {
    use rustledger_loader::openpixie::ledger_json;
    let doc = ledger_json::load(
        &root("cross-file-tie"),
        &ledger_json::LoadOptions::default(),
    )
    .expect("load");
    let [tie] = doc.warnings.as_slice() else {
        panic!("{:?}", doc.warnings);
    };
    assert_eq!(tie.files, ["a.beancount", "main.beancount"]);
    assert_eq!(tie.line, 4);
    assert!(tie.types.contains(&"transaction"));
    assert_eq!(
        tie.to_string(),
        "warning: 2024-01-02 line 4: entries in a.beancount, main.beancount have one sort \
         key; the dump books them in this file order, Beancount in the order it read the files"
    );
}

#[test]
fn a_ledger_in_memory_gives_the_document_of_the_same_files_on_disk() {
    use rustledger_loader::openpixie::ledger_json;
    // Ledgers without a `document` entry: whether its file exists is a
    // question for the disk.
    for name in [
        "cross-file-tie",
        "numbers",
        "compound-augmentation",
        "padding-negative-zero",
    ] {
        let dir = fixtures().join(name);
        let mut fs = ledger_json::VirtualFileSystem::new();
        for entry in std::fs::read_dir(&dir).expect("dir").flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "beancount") {
                fs.add_file(&path, std::fs::read_to_string(&path).expect("read"));
            }
        }
        let (doc, _) = ledger_json::load_with_fs(
            &dir.join("main.beancount"),
            &ledger_json::LoadOptions::default(),
            Box::new(fs),
        )
        .expect("load");
        let on_disk = library_document(&dir.join("main.beancount"));
        let in_memory = ledger_json::to_string(&doc);
        let first = in_memory
            .lines()
            .zip(on_disk.lines())
            .position(|(a, b)| a != b);
        assert!(
            in_memory == on_disk,
            "{name}: line {first:?}: {:?}",
            first.map(|n| (in_memory.lines().nth(n), on_disk.lines().nth(n)))
        );
    }
}
