//! openpixie fork only (`OPENPIXIE.md`): what `rledger dump` needs from the
//! loader that upstream does not keep.

use crate::LedgerError;

/// Name the plugin of each error one plugin run added ([`LedgerError::plugin`]).
///
/// `run` is the run so far: the length of `errors` when it started and the
/// plugin's name, `None` before the first run. Its errors are named, and
/// `run` becomes the run of `next` from now, or `None` after the last run.
pub fn next_plugin<'a>(
    errors: &mut [LedgerError],
    run: &mut Option<(usize, &'a str)>,
    next: Option<&'a str>,
) {
    if let Some((start, name)) = run.take() {
        for error in errors.iter_mut().skip(start) {
            error.plugin.get_or_insert_with(|| name.to_string());
        }
    }
    *run = next.map(|name| (errors.len(), name));
}

/// Give the metadata of `modified`, a plugin's rewrite of `original`, the
/// order of `original`'s keys, then the keys the plugin added.
///
/// A plugin's view of a directive has its metadata keys sorted (the wire
/// type, `rustledger_plugin`'s `meta_to_data`), so without this every entry a
/// plugin rewrites loses its source order, which Beancount keeps. The postings
/// too, one by one, while the plugin keeps their number.
pub fn keep_meta_order(
    original: &rustledger_core::Directive,
    modified: &mut rustledger_core::Directive,
) {
    use rustledger_core::Directive;
    reorder(original.meta(), meta_map_mut(modified));
    if let (Directive::Transaction(before), Directive::Transaction(after)) = (original, modified)
        && before.postings.len() == after.postings.len()
    {
        for (b, a) in before.postings.iter().zip(after.postings.iter_mut()) {
            reorder(&b.value.meta, &mut a.value.meta);
        }
    }
}

fn reorder(original: &rustledger_core::Metadata, meta: &mut rustledger_core::MetaMap) {
    if meta.is_empty() || original.is_empty() {
        return;
    }
    let current = meta.as_map();
    let mut ordered = rustledger_core::Metadata::default();
    for (key, _) in original {
        if let Some(value) = current.get(key) {
            ordered.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in current {
        if original.get(key).is_none() {
            ordered.insert(key.clone(), value.clone());
        }
    }
    *meta = ordered.into();
}

const fn meta_map_mut(directive: &mut rustledger_core::Directive) -> &mut rustledger_core::MetaMap {
    use rustledger_core::Directive;
    match directive {
        Directive::Transaction(d) => &mut d.meta,
        Directive::Balance(d) => &mut d.meta,
        Directive::Open(d) => &mut d.meta,
        Directive::Close(d) => &mut d.meta,
        Directive::Commodity(d) => &mut d.meta,
        Directive::Pad(d) => &mut d.meta,
        Directive::Event(d) => &mut d.meta,
        Directive::Query(d) => &mut d.meta,
        Directive::Note(d) => &mut d.meta,
        Directive::Document(d) => &mut d.meta,
        Directive::Price(d) => &mut d.meta,
        Directive::Custom(d) => &mut d.meta,
    }
}

/// The directives of `raw` in Beancount's load order, in Beancount mode
/// ([`rustledger_core::openpixie::beancount_mode`]); else `raw` as it is.
///
/// Beancount sorts by `(date, type rank, line)`, the line taken from any file,
/// and keeps the order the files were read in on a tie. The ledger JSON
/// format adds the file name (as text) after the line, so the order does not
/// depend on the order a glob lists its files. rledger keeps file order
/// instead (`canonical_sort_key`), and two same-date lots from two files then
/// enter an inventory in another order, which changes a FIFO or LIFO match.
/// The canonical sort is skipped in this mode (`Directives::sort`).
pub fn beancount_order(mut raw: crate::LoadResult) -> crate::LoadResult {
    if !rustledger_core::openpixie::beancount_mode() {
        return raw;
    }
    let source_map = &raw.source_map;
    let mut keyed: Vec<_> = std::mem::take(&mut raw.directives)
        .into_iter()
        .map(|d| {
            let (line, name) = source_map.get(usize::from(d.file_id)).map_or_else(
                || (0, String::new()),
                |file| {
                    (
                        // The line alone: `line_col` counts characters too.
                        file.line_starts()
                            .partition_point(|&start| start <= d.span.start),
                        file.opened_path.to_string_lossy().into_owned(),
                    )
                },
            );
            let rank: i8 = match d.value {
                rustledger_core::Directive::Open(_) => -2,
                rustledger_core::Directive::Balance(_) => -1,
                rustledger_core::Directive::Document(_) => 1,
                rustledger_core::Directive::Close(_) => 2,
                _ => 0,
            };
            ((d.value.date(), rank, line, name), d)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    raw.directives = keyed.into_iter().map(|(_, d)| d).collect();
    raw
}

/// The directives as they are, in Beancount mode: [`beancount_order`] sorted
/// them already, and the canonical sort would undo it.
pub fn presorted(
    directives: &mut crate::Directives<crate::Raw>,
) -> Option<crate::Directives<crate::Sorted>> {
    rustledger_core::openpixie::beancount_mode()
        .then(|| crate::Directives::new_unchecked(std::mem::take(directives.as_vec_mut())))
}
