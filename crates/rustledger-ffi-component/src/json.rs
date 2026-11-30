//! `load-file-json`: a load result written out as one JSON string.
//!
//! A host that lifts a `load-result` through the Component Model pays per
//! value: every record, variant, option and string of every directive becomes
//! a host object. For a Python host (`wasmtime-py`) that cost dominates the
//! load — tens of seconds for a ledger the engine itself loads in under a
//! second. A single `string` crosses the boundary as one value, and the host's
//! JSON parser does the rest in native code.
//!
//! The JSON is not a new format. It is the shape the JSON-RPC surface gave
//! (`rustledger-ffi-wasi`), which is also what hosts already build from the
//! typed `load-result`:
//!
//! - a record is an object with `snake_case` keys, in WIT field order;
//! - a variant is an object tagged by `"type"`: a record payload is spread
//!   into it, any other payload sits under `"value"`;
//! - `list<tuple<string, V>>` is an object (`display_precision`, posting
//!   metadata);
//! - `meta.user` is flattened into the `meta` object;
//! - a metadata value is bare: a string, a boolean, `{number, currency}` for
//!   an amount, `{}` for null;
//! - a `typed-value` is `{"type": <value-type>, "value": <bare value>}`;
//! - a `cost-number` is `{"type": <case>, "value": ...}`, a pair as an array;
//! - `option` is the value or `null`.
//!
//! Keys are written in the order above, so a host that keeps object order
//! sees the order it gets from the typed result. A metadata key may repeat a
//! key already written (`filename` as a user key, or one key twice); the
//! later one is the value, as when the typed result is flattened.

use std::fmt::Write as _;

use crate::exports::rustledger::ledger::ledger as out;
use crate::rustledger::ledger::types as wit;

/// Serialize a load result. See the module docs for the shape.
pub fn load_result(result: &out::LoadResult) -> String {
    // ~600 bytes per directive on a bank-import ledger; one allocation up
    // front beats doubling a multi-megabyte buffer a dozen times.
    let mut w = Writer(String::with_capacity(result.entries.len() * 640 + 4096));
    w.raw("{\"entries\":");
    w.list(&result.entries, directive);
    w.raw(",\"errors\":");
    w.list(&result.errors, error);
    w.raw(",\"options\":");
    options(&mut w, &result.options);
    w.raw(",\"plugins\":");
    w.list(&result.plugins, |w, p| {
        w.raw("{\"name\":");
        w.string(&p.name);
        w.raw(",\"config\":");
        w.opt_string(p.config.as_deref());
        w.raw("}");
    });
    w.raw(",\"includes\":");
    w.list(&result.includes, |w, i| {
        w.raw("{\"path\":");
        w.string(&i.path);
        w.raw(",\"lineno\":");
        w.number(i.lineno);
        w.raw("}");
    });
    w.raw("}");
    w.0
}

struct Writer(String);

impl Writer {
    fn raw(&mut self, text: &str) {
        self.0.push_str(text);
    }

    fn number(&mut self, n: u32) {
        // Writing to a `String` cannot fail.
        let _ = write!(self.0, "{n}");
    }

    fn boolean(&mut self, b: bool) {
        self.raw(if b { "true" } else { "false" });
    }

    /// A JSON string: quotes, backslashes and control characters escaped,
    /// everything else (including non-ASCII) as it is.
    fn string(&mut self, s: &str) {
        self.0.push('"');
        let mut rest = s;
        while let Some(at) = rest.find(|c: char| c == '"' || c == '\\' || c < ' ') {
            self.0.push_str(&rest[..at]);
            // The match is one ASCII byte, so `at + 1` is a char boundary.
            let c = rest.as_bytes()[at];
            match c {
                b'"' => self.0.push_str("\\\""),
                b'\\' => self.0.push_str("\\\\"),
                b'\n' => self.0.push_str("\\n"),
                b'\r' => self.0.push_str("\\r"),
                b'\t' => self.0.push_str("\\t"),
                _ => {
                    let _ = write!(self.0, "\\u{c:04x}");
                }
            }
            rest = &rest[at + 1..];
        }
        self.0.push_str(rest);
        self.0.push('"');
    }

    fn opt_string(&mut self, s: Option<&str>) {
        match s {
            Some(s) => self.string(s),
            None => self.raw("null"),
        }
    }

    fn opt_number(&mut self, n: Option<u32>) {
        match n {
            Some(n) => self.number(n),
            None => self.raw("null"),
        }
    }

    fn list<T>(&mut self, items: &[T], mut item: impl FnMut(&mut Self, &T)) {
        self.0.push('[');
        for (i, value) in items.iter().enumerate() {
            if i > 0 {
                self.0.push(',');
            }
            item(self, value);
        }
        self.0.push(']');
    }

    fn strings(&mut self, items: &[String]) {
        self.list(items, |w, s| w.string(s));
    }

    /// `"key":` for a key that is a fixed identifier (no escaping needed).
    fn key(&mut self, key: &str) {
        self.0.push('"');
        self.0.push_str(key);
        self.0.push_str("\":");
    }

    /// `,"key":"value"`.
    fn field(&mut self, key: &str, value: &str) {
        self.0.push(',');
        self.key(key);
        self.string(value);
    }

    /// `,"key":"value"` or `,"key":null`.
    fn opt_field(&mut self, key: &str, value: Option<&str>) {
        self.0.push(',');
        self.key(key);
        self.opt_string(value);
    }
}

fn amount(w: &mut Writer, a: &wit::Amount) {
    w.raw("{\"number\":");
    w.string(&a.number);
    w.raw(",\"currency\":");
    w.string(&a.currency);
    w.raw("}");
}

fn opt_amount(w: &mut Writer, a: Option<&wit::Amount>) {
    match a {
        Some(a) => amount(w, a),
        None => w.raw("null"),
    }
}

/// A metadata value, bare (no `"type"` tag).
fn meta_value(w: &mut Writer, v: &wit::MetaValue) {
    match v {
        wit::MetaValue::Text(s) | wit::MetaValue::Number(s) => w.string(s),
        wit::MetaValue::Boolean(b) => w.boolean(*b),
        wit::MetaValue::Amount(a) => amount(w, a),
        // What a host gets from unwrapping `{"type": "null"}`.
        wit::MetaValue::Null => w.raw("{}"),
    }
}

/// `"key":value` pairs for metadata entries, each preceded by a comma when
/// `comma` is set (that is, when the object already has a member).
fn meta_entries(w: &mut Writer, entries: &[(String, wit::MetaValue)], mut comma: bool) {
    for (key, value) in entries {
        if comma {
            w.0.push(',');
        }
        comma = true;
        w.string(key);
        w.0.push(':');
        meta_value(w, value);
    }
}

/// `,"meta":{filename, lineno, hash, ...user}`.
fn meta_field(w: &mut Writer, m: &wit::Meta) {
    w.raw(",\"meta\":{\"filename\":");
    w.string(&m.filename);
    w.raw(",\"lineno\":");
    w.number(m.lineno);
    w.raw(",\"hash\":");
    w.string(&m.hash);
    meta_entries(w, &m.user, true);
    w.raw("}");
}

fn cost(w: &mut Writer, c: &wit::Cost) {
    w.raw("{\"number\":");
    match &c.number {
        None => w.raw("null"),
        Some(n) => {
            let (tag, single, pair) = match n {
                wit::CostNumber::PerUnit(v) => ("per_unit", Some(v), None),
                wit::CostNumber::Total(v) => ("total", Some(v), None),
                wit::CostNumber::PerUnitFromTotal(p) => ("per_unit_from_total", None, Some(p)),
                wit::CostNumber::Compound(p) => ("compound", None, Some(p)),
            };
            w.raw("{\"type\":\"");
            w.raw(tag);
            w.raw("\",\"value\":");
            if let Some(v) = single {
                w.string(v);
            }
            if let Some((a, b)) = pair {
                w.raw("[");
                w.string(a);
                w.raw(",");
                w.string(b);
                w.raw("]");
            }
            w.raw("}");
        }
    }
    w.opt_field("currency", c.currency.as_deref());
    w.opt_field("date", c.date.as_deref());
    w.opt_field("label", c.label.as_deref());
    w.raw("}");
}

fn posting(w: &mut Writer, p: &wit::Posting) {
    w.raw("{\"account\":");
    w.string(&p.account);
    w.raw(",\"units\":");
    opt_amount(w, p.units.as_ref());
    w.raw(",\"cost\":");
    match &p.cost {
        Some(c) => cost(w, c),
        None => w.raw("null"),
    }
    w.raw(",\"price\":");
    opt_amount(w, p.price.as_ref());
    w.opt_field("flag", p.flag.as_deref());
    w.raw(",\"meta\":{");
    meta_entries(w, &p.meta, false);
    w.raw("}}");
}

/// `{"type":"<tag>","date":"<date>"` — every directive starts this way.
fn open_directive(w: &mut Writer, tag: &str, date: &str) {
    w.raw("{\"type\":\"");
    w.raw(tag);
    w.raw("\",\"date\":");
    w.string(date);
}

fn directive(w: &mut Writer, d: &wit::Directive) {
    match d {
        wit::Directive::Transaction(t) => {
            open_directive(w, "transaction", &t.date);
            w.field("flag", &t.flag);
            w.opt_field("payee", t.payee.as_deref());
            w.opt_field("narration", t.narration.as_deref());
            w.raw(",\"tags\":");
            w.strings(&t.tags);
            w.raw(",\"links\":");
            w.strings(&t.links);
            w.raw(",\"postings\":");
            w.list(&t.postings, posting);
            meta_field(w, &t.meta);
        }
        wit::Directive::Open(o) => {
            open_directive(w, "open", &o.date);
            w.field("account", &o.account);
            w.raw(",\"currencies\":");
            w.strings(&o.currencies);
            w.opt_field("booking", o.booking.as_deref());
            meta_field(w, &o.meta);
        }
        wit::Directive::Close(c) => {
            open_directive(w, "close", &c.date);
            w.field("account", &c.account);
            meta_field(w, &c.meta);
        }
        wit::Directive::Balance(b) => {
            open_directive(w, "balance", &b.date);
            w.field("account", &b.account);
            w.raw(",\"amount\":");
            amount(w, &b.amount);
            w.opt_field("tolerance", b.tolerance.as_deref());
            w.raw(",\"diff\":");
            opt_amount(w, b.diff.as_ref());
            meta_field(w, &b.meta);
        }
        wit::Directive::Pad(p) => {
            open_directive(w, "pad", &p.date);
            w.field("account", &p.account);
            w.field("source_account", &p.source_account);
            meta_field(w, &p.meta);
        }
        wit::Directive::Commodity(c) => {
            open_directive(w, "commodity", &c.date);
            w.field("currency", &c.currency);
            meta_field(w, &c.meta);
        }
        wit::Directive::Price(p) => {
            open_directive(w, "price", &p.date);
            w.field("currency", &p.currency);
            w.raw(",\"amount\":");
            amount(w, &p.amount);
            meta_field(w, &p.meta);
        }
        wit::Directive::Event(e) => {
            open_directive(w, "event", &e.date);
            w.field("event_type", &e.event_type);
            w.field("value", &e.value);
            meta_field(w, &e.meta);
        }
        wit::Directive::Note(n) => {
            open_directive(w, "note", &n.date);
            w.field("account", &n.account);
            w.field("comment", &n.comment);
            meta_field(w, &n.meta);
        }
        wit::Directive::Document(d) => {
            open_directive(w, "document", &d.date);
            w.field("account", &d.account);
            w.field("path", &d.path);
            w.raw(",\"tags\":");
            w.strings(&d.tags);
            w.raw(",\"links\":");
            w.strings(&d.links);
            meta_field(w, &d.meta);
        }
        wit::Directive::Query(q) => {
            open_directive(w, "query", &q.date);
            w.field("name", &q.name);
            w.field("query_string", &q.query_string);
            meta_field(w, &q.meta);
        }
        wit::Directive::Custom(c) => {
            open_directive(w, "custom", &c.date);
            w.field("custom_type", &c.custom_type);
            w.raw(",\"values\":");
            w.list(&c.values, |w, v| {
                w.raw("{\"type\":");
                w.string(&v.value_type);
                w.raw(",\"value\":");
                meta_value(w, &v.value);
                w.raw("}");
            });
            meta_field(w, &c.meta);
        }
    }
    w.raw("}");
}

fn error(w: &mut Writer, e: &wit::Error) {
    w.raw("{\"message\":");
    w.string(&e.message);
    w.raw(",\"line\":");
    w.opt_number(e.line);
    w.raw(",\"column\":");
    w.opt_number(e.column);
    w.opt_field("field", e.field.as_deref());
    w.raw(",\"entry_index\":");
    w.opt_number(e.entry_index);
    w.field("severity", &e.severity);
    w.field("phase", &e.phase);
    w.raw("}");
}

fn options(w: &mut Writer, o: &wit::LedgerOptions) {
    w.raw("{\"title\":");
    w.opt_string(o.title.as_deref());
    w.raw(",\"operating_currency\":");
    w.strings(&o.operating_currency);
    w.field("name_assets", &o.name_assets);
    w.field("name_liabilities", &o.name_liabilities);
    w.field("name_equity", &o.name_equity);
    w.field("name_income", &o.name_income);
    w.field("name_expenses", &o.name_expenses);
    w.raw(",\"documents\":");
    w.strings(&o.documents);
    w.raw(",\"commodities\":");
    w.strings(&o.commodities);
    w.field("booking_method", &o.booking_method);
    w.raw(",\"display_precision\":{");
    for (i, (currency, digits)) in o.display_precision.iter().enumerate() {
        if i > 0 {
            w.raw(",");
        }
        w.string(currency);
        w.raw(":");
        w.number(*digits);
    }
    w.raw("},\"render_commas\":");
    w.boolean(o.render_commas);
    w.raw(",\"inferred_tolerance_default\":{");
    for (i, (currency, tolerance)) in o.inferred_tolerance_default.iter().enumerate() {
        if i > 0 {
            w.raw(",");
        }
        w.string(currency);
        w.raw(":");
        w.string(tolerance);
    }
    w.raw("}");
    w.field(
        "inferred_tolerance_multiplier",
        &o.inferred_tolerance_multiplier,
    );
    w.raw(",\"infer_tolerance_from_cost\":");
    w.boolean(o.infer_tolerance_from_cost);
    w.opt_field("account_rounding", o.account_rounding.as_deref());
    w.field("account_previous_balances", &o.account_previous_balances);
    w.field("account_previous_earnings", &o.account_previous_earnings);
    w.field(
        "account_previous_conversions",
        &o.account_previous_conversions,
    );
    w.field("account_current_earnings", &o.account_current_earnings);
    w.opt_field(
        "account_current_conversions",
        o.account_current_conversions.as_deref(),
    );
    w.opt_field(
        "account_unrealized_gains",
        o.account_unrealized_gains.as_deref(),
    );
    w.opt_field("conversion_currency", o.conversion_currency.as_deref());
    w.raw("}");
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const LEDGER: &str = r#"option "title" "JSON"
option "operating_currency" "EUR"
option "inferred_tolerance_default" "EUR:0.005"
2020-01-01 commodity EUR
2020-01-01 open Assets:Bank EUR,USD
  text: "a \"quoted\" string"
  number: 12.50
  flag: TRUE
  amount: 3.50 EUR
  nothing:
2020-01-01 open Assets:Broker
2020-01-01 open Expenses:Food
2020-01-01 open Equity:Opening
2020-01-02 pad Assets:Bank Equity:Opening
2020-01-03 balance Assets:Bank 100.00 EUR
2020-01-05 * "Café" "Lunch" #trip ^link-1
  filename: "user key that shadows a meta field"
  Assets:Bank  -5.00 EUR
    posting_flag: TRUE
  Expenses:Food
2020-01-06 * "Buy"
  Assets:Broker  2 ACME {10.00 EUR}
  Assets:Bank
2020-01-07 * "Buy at a total cost"
  Assets:Broker  3 ACME {{33.00 EUR, 2020-01-07, "lot-a"}}
  Assets:Bank
2020-01-10 * "Convert"
  Assets:Bank  -10.00 EUR @@ 11.00 USD
  ! Assets:Bank  11.00 USD
2020-01-12 price ACME 12.00 EUR
2020-01-13 event "location" "Berlin"
2020-01-14 note Assets:Bank "A note"
2020-01-15 document Assets:Bank "statement.pdf" #doc
2020-01-16 query "holdings" "SELECT account"
2020-01-17 custom "budget" Expenses:Food "monthly" 100.00 EUR TRUE
2020-12-31 close Assets:Broker
"#;

    fn loaded() -> (out::LoadResult, Value) {
        let result = crate::convert::load(LEDGER, "main.beancount", false);
        let parsed = serde_json::from_str(&load_result(&result)).expect("valid JSON");
        (result, parsed)
    }

    fn entries_of<'a>(parsed: &'a Value, kind: &str) -> Vec<&'a Value> {
        parsed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["type"] == kind)
            .collect()
    }

    #[test]
    fn every_directive_type_is_written() {
        let (result, parsed) = loaded();
        assert_eq!(
            parsed["entries"].as_array().unwrap().len(),
            result.entries.len()
        );
        for kind in [
            "transaction",
            "open",
            "close",
            "balance",
            "pad",
            "commodity",
            "price",
            "event",
            "note",
            "document",
            "query",
            "custom",
        ] {
            assert!(!entries_of(&parsed, kind).is_empty(), "no {kind} entry");
        }
        assert_eq!(
            parsed["errors"].as_array().unwrap().len(),
            result.errors.len()
        );
    }

    #[test]
    fn metadata_is_flattened_and_bare() {
        let (_, parsed) = loaded();
        let open = entries_of(&parsed, "open")[0];
        let meta = &open["meta"];
        assert_eq!(meta["filename"], "main.beancount");
        assert!(meta["lineno"].is_u64());
        assert_eq!(meta["text"], "a \"quoted\" string");
        assert_eq!(meta["number"], "12.50");
        assert_eq!(meta["flag"], true);
        assert_eq!(meta["amount"], json!({"number": "3.50", "currency": "EUR"}));
        assert_eq!(meta["nothing"], json!({}));

        // A user key named like a meta field is the value a host ends up with.
        let lunch = entries_of(&parsed, "transaction")[0];
        assert_eq!(
            lunch["meta"]["filename"],
            "user key that shadows a meta field"
        );
        assert_eq!(lunch["payee"], "Café");
        assert_eq!(lunch["tags"], json!(["trip"]));
        assert_eq!(lunch["postings"][0]["meta"], json!({"posting_flag": true}));
        assert_eq!(lunch["postings"][1]["cost"], Value::Null);
    }

    #[test]
    fn costs_prices_and_typed_values() {
        let (_, parsed) = loaded();
        let transactions = entries_of(&parsed, "transaction");
        let cost_types: Vec<&str> = transactions
            .iter()
            .flat_map(|t| t["postings"].as_array().unwrap())
            .filter_map(|p| p["cost"]["number"]["type"].as_str())
            .collect();
        assert!(cost_types.contains(&"per_unit"), "{cost_types:?}");
        let pair = transactions
            .iter()
            .flat_map(|t| t["postings"].as_array().unwrap())
            .find(|p| p["cost"]["number"]["type"] == "per_unit_from_total")
            .expect("a total cost books to per-unit-from-total");
        assert_eq!(pair["cost"]["number"]["value"].as_array().unwrap().len(), 2);
        assert_eq!(pair["cost"]["label"], "lot-a");
        assert!(
            transactions
                .iter()
                .flat_map(|t| t["postings"].as_array().unwrap())
                .any(|p| p["price"]["currency"] == "USD")
        );

        let custom = entries_of(&parsed, "custom")[0];
        assert_eq!(custom["custom_type"], "budget");
        let values = custom["values"].as_array().unwrap();
        assert!(values.iter().all(|v| v["type"].is_string()));
        assert!(
            values
                .iter()
                .any(|v| v["value"] == json!({"number": "100.00", "currency": "EUR"}))
        );
        assert!(values.iter().any(|v| v["value"] == true));
    }

    #[test]
    fn options_plugins_and_includes() {
        let (result, parsed) = loaded();
        let options = &parsed["options"];
        assert_eq!(options["title"], "JSON");
        assert_eq!(options["operating_currency"], json!(["EUR"]));
        assert_eq!(options["name_assets"], "Assets");
        assert!(options["display_precision"].is_object());
        assert_eq!(options["inferred_tolerance_default"]["EUR"], "0.005");
        assert!(options["render_commas"].is_boolean());
        assert_eq!(options.as_object().unwrap().len(), 23);
        assert_eq!(
            parsed["plugins"].as_array().unwrap().len(),
            result.plugins.len()
        );
        assert_eq!(
            parsed["includes"].as_array().unwrap().len(),
            result.includes.len()
        );
    }

    #[test]
    fn strings_are_escaped() {
        let mut w = Writer(String::new());
        w.string("a\"b\\c\nd\te\r\u{1}é\u{2028}\u{1F600}");
        let back: String = serde_json::from_str(&w.0).unwrap();
        assert_eq!(back, "a\"b\\c\nd\te\r\u{1}é\u{2028}\u{1F600}");
        assert!(w.0.contains("\\u0001"));
        assert!(w.0.contains('é'));
    }

    #[test]
    fn errors_and_compound_costs() {
        let mut w = Writer(String::new());
        error(
            &mut w,
            &wit::Error {
                message: "bad".into(),
                line: Some(3),
                column: None,
                field: Some("account".into()),
                entry_index: Some(0),
                severity: "error".into(),
                phase: "validate".into(),
            },
        );
        assert_eq!(
            serde_json::from_str::<Value>(&w.0).unwrap(),
            json!({"message": "bad", "line": 3, "column": null, "field": "account",
                   "entry_index": 0, "severity": "error", "phase": "validate"})
        );

        for (number, expected) in [
            (
                wit::CostNumber::Total("9".into()),
                json!({"type": "total", "value": "9"}),
            ),
            (
                wit::CostNumber::Compound(("1".into(), "2".into())),
                json!({"type": "compound", "value": ["1", "2"]}),
            ),
        ] {
            let mut w = Writer(String::new());
            cost(
                &mut w,
                &wit::Cost {
                    number: Some(number),
                    currency: None,
                    date: None,
                    label: None,
                },
            );
            assert_eq!(
                serde_json::from_str::<Value>(&w.0).unwrap()["number"],
                expected
            );
        }
    }
}
