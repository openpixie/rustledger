//! A [`LedgerJson`] as the JSON value of the document: each part and entry
//! type with its keys in the format's order.

use rustledger_core::{Amount, Decimal, NaiveDate};

use super::json::{Json, Object};
use super::{
    Body, Cost, CustomValue, Entry, Error, LedgerJson, Meta, MetaValue, Options, PartialAmount,
    Posting, SCHEMA,
};

/// The document.
pub fn document(doc: &LedgerJson) -> Json {
    Object::new()
        .with("schema", Json::Int(SCHEMA))
        .with(
            "entries",
            Json::Array(super::build::par_map(&doc.entries, entry)),
        )
        .with(
            "errors",
            Json::Array(doc.errors.iter().map(error).collect()),
        )
        .with("options", options(&doc.options))
        .with("includes", Json::strings(doc.includes.iter().cloned()))
        .build()
}

/// A decimal number in plain notation with its scale; a zero has no sign.
pub fn number(value: Decimal) -> String {
    let text = value.to_string();
    if value.is_zero() {
        text.trim_start_matches('-').to_string()
    } else {
        text
    }
}

/// A date as `YYYY-MM-DD`.
fn date(value: NaiveDate) -> String {
    value.to_string()
}

fn amount(value: &Amount) -> Json {
    Object::with_capacity(2)
        .with("number", Json::Str(number(value.number)))
        .with("currency", Json::str(value.currency.as_str()))
        .build()
}

fn partial(value: Option<&PartialAmount>) -> Json {
    let Some(value) = value else {
        return Json::Null;
    };
    Object::with_capacity(2)
        .with("number", Json::opt_str(value.number.map(number)))
        .with("currency", Json::opt_str(value.currency.as_deref()))
        .build()
}

fn meta(meta: &Meta) -> Json {
    let mut out = Object::with_capacity(2 + meta.values.len());
    out.put("filename", Json::opt_str(meta.filename.as_deref()));
    out.put("lineno", meta.lineno.map_or(Json::Null, Json::Int));
    for (key, value) in &meta.values {
        out.put(key.clone(), meta_value(value));
    }
    out.build()
}

fn meta_value(value: &MetaValue) -> Json {
    match value {
        MetaValue::String(s) => Json::str(s),
        MetaValue::Bool(b) => Json::Bool(*b),
        MetaValue::Number(n) => Object::new().with("number", Json::Str(number(*n))).build(),
        MetaValue::Date(d) => Object::new().with("date", Json::Str(date(*d))).build(),
        MetaValue::Amount(a) => amount(a),
        MetaValue::None => Json::Null,
    }
}

fn custom_value(value: &CustomValue) -> Json {
    let (kind, value) = match value {
        CustomValue::String(s) => ("string", Json::opt_str(s.as_deref())),
        CustomValue::Account(a) => ("account", Json::str(a)),
        CustomValue::Number(n) => ("number", Json::Str(number(*n))),
        CustomValue::Amount(a) => ("amount", amount(a)),
        CustomValue::Date(d) => ("date", Json::Str(date(*d))),
        CustomValue::Boolean(b) => ("boolean", Json::Bool(*b)),
    };
    Object::with_capacity(2)
        .with("type", Json::str(kind))
        .with("value", value)
        .build()
}

fn cost(cost: Option<&Cost>) -> Json {
    let Some(cost) = cost else {
        return Json::Null;
    };
    Object::with_capacity(4)
        .with("number", Json::opt_str(cost.number.map(number)))
        .with("currency", Json::opt_str(cost.currency.as_deref()))
        .with("date", Json::opt_str(cost.date.map(date)))
        .with("label", Json::opt_str(cost.label.as_deref()))
        .build()
}

fn posting(posting: &Posting) -> Json {
    Object::with_capacity(6)
        .with("account", Json::str(&posting.account))
        .with("units", partial(posting.units.as_ref()))
        .with("cost", cost(posting.cost.as_ref()))
        .with("price", partial(posting.price.as_ref()))
        .with("flag", Json::opt_str(posting.flag.map(String::from)))
        .with("meta", meta(&posting.meta))
        .build()
}

fn strings(items: &[String]) -> Json {
    Json::strings(items.iter().cloned())
}

/// An entry.
pub fn entry(entry: &Entry) -> Json {
    let mut out = Object::with_capacity(10);
    out.put("type", Json::str(entry.type_name()));
    out.put("date", Json::Str(date(entry.date)));
    out.put("meta", meta(&entry.meta));
    match &entry.body {
        Body::Transaction(t) => {
            out.put("flag", Json::Str(t.flag.to_string()));
            out.put("payee", Json::opt_str(t.payee.as_deref()));
            out.put("narration", Json::str(&t.narration));
            out.put("tags", strings(&t.tags));
            out.put("links", strings(&t.links));
            out.put(
                "postings",
                Json::Array(t.postings.iter().map(posting).collect()),
            );
        }
        Body::Open {
            account,
            currencies,
            booking,
        } => {
            out.put("account", Json::str(account));
            out.put("currencies", strings(currencies));
            out.put("booking", Json::opt_str(booking.map(|b| b.to_string())));
        }
        Body::Close { account } => {
            out.put("account", Json::str(account));
        }
        Body::Balance {
            account,
            amount: value,
            tolerance,
            diff_amount,
        } => {
            out.put("account", Json::str(account));
            out.put("amount", amount(value));
            out.put("tolerance", Json::opt_str(tolerance.map(number)));
            out.put(
                "diff_amount",
                diff_amount.as_ref().map_or(Json::Null, amount),
            );
        }
        Body::Pad {
            account,
            source_account,
        } => {
            out.put("account", Json::str(account));
            out.put("source_account", Json::str(source_account));
        }
        Body::Commodity { currency } => {
            out.put("currency", Json::str(currency));
        }
        Body::Price {
            currency,
            amount: value,
        } => {
            out.put("currency", Json::str(currency));
            out.put("amount", amount(value));
        }
        Body::Event {
            event_type,
            description,
        } => {
            out.put("event_type", Json::str(event_type));
            out.put("description", Json::str(description));
        }
        Body::Note {
            account,
            comment,
            tags,
            links,
        } => {
            out.put("account", Json::str(account));
            out.put("comment", Json::str(comment));
            out.put("tags", strings(tags));
            out.put("links", strings(links));
        }
        Body::Document {
            account,
            filename,
            tags,
            links,
        } => {
            out.put("account", Json::str(account));
            out.put("filename", Json::str(filename));
            out.put("tags", strings(tags));
            out.put("links", strings(links));
        }
        Body::Query { name, query_string } => {
            out.put("name", Json::str(name));
            out.put("query_string", Json::str(query_string));
        }
        Body::Custom {
            custom_type,
            values,
        } => {
            out.put("custom_type", Json::str(custom_type));
            out.put(
                "values",
                Json::Array(values.iter().map(custom_value).collect()),
            );
        }
    }
    out.build()
}

fn error(error: &Error) -> Json {
    let mut out = Object::with_capacity(5);
    out.put("kind", Json::str(error.kind.as_str()));
    out.put("filename", Json::opt_str(error.filename.as_deref()));
    out.put("lineno", Json::Int(error.lineno));
    out.put("message", Json::str(&error.message));
    if let Some(plugin) = &error.plugin {
        out.put("plugin", Json::str(plugin));
    }
    out.build()
}

fn options(options: &Options) -> Json {
    let mut precision = Object::new();
    for (currency, example) in &options.display_precision {
        precision.put(currency.clone(), Json::Str(number(*example)));
    }
    Object::new()
        .with("title", Json::str(&options.title))
        .with("operating_currency", strings(&options.operating_currency))
        .with("display_precision", precision.build())
        .with("name_assets", Json::str(&options.name_assets))
        .with("name_liabilities", Json::str(&options.name_liabilities))
        .with("name_equity", Json::str(&options.name_equity))
        .with("name_income", Json::str(&options.name_income))
        .with("name_expenses", Json::str(&options.name_expenses))
        .with("documents", strings(&options.documents))
        .with("render_commas", Json::Bool(options.render_commas))
        .with(
            "booking_method",
            Json::Str(options.booking_method.to_string()),
        )
        .with(
            "account_current_conversions",
            Json::str(&options.account_current_conversions),
        )
        .with(
            "conversion_currency",
            Json::str(&options.conversion_currency),
        )
        .build()
}
