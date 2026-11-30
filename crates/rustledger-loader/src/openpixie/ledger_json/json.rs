//! The JSON values of the ledger JSON document and their two renderings
//! (bookkeeper `docs/ledger-json.md`, "Text").
//!
//! An object keeps its keys in the order they were added. The pretty form is
//! Python's `json.dumps(value, ensure_ascii=False, indent=2)`; the compact
//! form is `json.dumps(value, ensure_ascii=False, separators=(",", ":"))`.

use std::borrow::Cow;
use std::fmt::Write as _;

/// An object key: a key of the format is a `&'static str`, a metadata key a
/// `String`.
pub type Key = Cow<'static, str>;

/// A JSON value. There are no floats: numbers of the ledger are strings, and
/// the only JSON numbers are integers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// An integer: `schema` and `lineno` only.
    Int(i64),
    /// A string; every decimal number of the ledger is one.
    Str(String),
    /// An array.
    Array(Vec<Self>),
    /// An object, its keys in the order they were added.
    Object(Vec<(Key, Self)>),
}

impl Json {
    /// A string value.
    pub fn str(text: impl Into<String>) -> Self {
        Self::Str(text.into())
    }

    /// A string value, or `null`.
    pub fn opt_str(text: Option<impl Into<String>>) -> Self {
        text.map_or(Self::Null, |t| Self::Str(t.into()))
    }

    /// An array of strings.
    pub fn strings<I, S>(items: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::Array(items.into_iter().map(|s| Self::Str(s.into())).collect())
    }
}

/// An object, built key by key in the order of the format.
#[derive(Debug, Default)]
pub struct Object(Vec<(Key, Json)>);

impl Object {
    /// An empty object.
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// An empty object with room for `capacity` keys.
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    /// Add `key` with `value` at the end.
    pub fn put(&mut self, key: impl Into<Key>, value: Json) -> &mut Self {
        self.0.push((key.into(), value));
        self
    }

    /// Add `key` with `value` at the end, and return the object.
    #[must_use]
    pub fn with(mut self, key: impl Into<Key>, value: Json) -> Self {
        self.put(key, value);
        self
    }

    /// The object as a value.
    pub fn build(self) -> Json {
        Json::Object(self.0)
    }
}

/// The pretty form, with the final newline.
pub fn pretty(value: &Json) -> String {
    let mut out = String::with_capacity(1 << 16);
    write_pretty(&mut out, value, 0);
    out.push('\n');
    out
}

/// The compact form.
pub fn compact(value: &Json) -> String {
    let mut out = String::with_capacity(256);
    write_compact(&mut out, value);
    out
}

fn indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

fn write_pretty(out: &mut String, value: &Json, level: usize) {
    match value {
        Json::Array(items) if items.len() >= PARALLEL_ITEMS => {
            write_items_in_parallel(out, items, level);
        }
        Json::Array(items) if !items.is_empty() => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                indent(out, level + 1);
                write_pretty(out, item, level + 1);
            }
            out.push('\n');
            indent(out, level);
            out.push(']');
        }
        Json::Object(members) if !members.is_empty() => {
            out.push('{');
            for (i, (key, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('\n');
                indent(out, level + 1);
                write_string(out, key);
                out.push_str(": ");
                write_pretty(out, item, level + 1);
            }
            out.push('\n');
            indent(out, level);
            out.push('}');
        }
        other => write_compact(out, other),
    }
}

/// An array this long is written on every core: the entries of a ledger.
const PARALLEL_ITEMS: usize = 4096;

/// A long array, its items written in chunks on scoped threads and joined in
/// order: the same text as one thread writes.
fn write_items_in_parallel(out: &mut String, items: &[Json], level: usize) {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    let size = items.len().div_ceil(threads.max(1));
    let parts: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut part = String::with_capacity(chunk.len() * 512);
                    for item in chunk {
                        part.push_str(",\n");
                        indent(&mut part, level + 1);
                        write_pretty(&mut part, item, level + 1);
                    }
                    part
                })
            })
            .collect();
        // Every thread is started above, before the first is joined.
        let mut parts = Vec::with_capacity(handles.len());
        for handle in handles {
            match handle.join() {
                Ok(part) => parts.push(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        parts
    });
    out.push('[');
    for (i, part) in parts.iter().enumerate() {
        // Each part starts with the separator; the first item has none.
        out.push_str(if i == 0 { &part[1..] } else { part });
    }
    out.push('\n');
    indent(out, level);
    out.push(']');
}

fn write_compact(out: &mut String, value: &Json) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(n) => {
            // Writing to a `String` cannot fail.
            let _ = write!(out, "{n}");
        }
        Json::Str(text) => write_string(out, text),
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        Json::Object(members) => {
            out.push('{');
            for (i, (key, item)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_compact(out, item);
            }
            out.push('}');
        }
    }
}

/// A JSON string: `"` and `\` escaped, the control characters below U+0020
/// escaped (`\b \t \n \f \r`, else `\u00xx`), every other character as is.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    let mut rest = text;
    while let Some(at) = rest.find(|c: char| c == '"' || c == '\\' || c < ' ') {
        out.push_str(&rest[..at]);
        // The match is one ASCII byte, so `at + 1` is a char boundary.
        match rest.as_bytes()[at] {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\x08' => out.push_str("\\b"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\x0c' => out.push_str("\\f"),
            b'\r' => out.push_str("\\r"),
            c => {
                let _ = write!(out, "\\u{c:04x}");
            }
        }
        rest = &rest[at + 1..];
    }
    out.push_str(rest);
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_is_python_indent_2() {
        let value = Object::new()
            .with("a", Json::Int(1))
            .with("b", Json::Array(vec![]))
            .with("c", Object::new().build())
            .with("d", Json::strings(["x", "y"]))
            .build();
        assert_eq!(
            pretty(&value),
            "{\n  \"a\": 1,\n  \"b\": [],\n  \"c\": {},\n  \"d\": [\n    \"x\",\n    \"y\"\n  ]\n}\n"
        );
        assert_eq!(
            compact(&value),
            "{\"a\":1,\"b\":[],\"c\":{},\"d\":[\"x\",\"y\"]}"
        );
    }

    #[test]
    fn a_long_array_is_written_as_one_thread_writes_it() {
        let items: Vec<Json> = (0..PARALLEL_ITEMS * 2 + 7)
            .map(|i| {
                Object::new()
                    .with("n", Json::Int(i64::try_from(i).unwrap()))
                    .build()
            })
            .collect();
        let value = Object::new()
            .with("items", Json::Array(items.clone()))
            .build();
        let mut serial = String::from("{\n  \"items\": [");
        for (i, item) in items.iter().enumerate() {
            serial.push_str(if i == 0 { "\n" } else { ",\n" });
            serial.push_str("    ");
            write_pretty(&mut serial, item, 2);
        }
        serial.push_str("\n  ]\n}\n");
        assert_eq!(pretty(&value), serial);
    }

    #[test]
    fn strings_escape_as_python() {
        let mut out = String::new();
        write_string(&mut out, "q\"b\\\u{8}\t\n\u{c}\r\u{1}\u{1f}/é\u{7f}");
        assert_eq!(out, "\"q\\\"b\\\\\\b\\t\\n\\f\\r\\u0001\\u001f/é\u{7f}\"");
    }
}
