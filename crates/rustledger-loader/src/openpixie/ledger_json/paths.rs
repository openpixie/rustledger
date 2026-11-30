//! Paths made relative to the ledger directory (`docs/ledger-json.md`,
//! "Values", Path).

use std::path::{Component, Path, PathBuf};

/// The ledger directory, as written and with its symbolic links resolved.
pub struct Paths {
    /// The directory, absolute, with its links resolved.
    real: PathBuf,
    /// The prefixes a path under the directory starts with: the absolute
    /// path and the resolved one, longest first.
    bases: Vec<String>,
    /// For a ledger in memory, the directory as the file system names it,
    /// relative (`VirtualFileSystem` drops the leading `/`).
    in_memory: Option<String>,
}

impl Paths {
    /// The paths of the ledger whose root file is `root`.
    pub fn new(root: &Path) -> Self {
        let absolute = absolute(root);
        let dir = absolute
            .parent()
            .map_or_else(|| absolute.clone(), Path::to_path_buf);
        let real = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        let mut bases = vec![text(&dir), text(&real)];
        bases.sort_by_key(|b| std::cmp::Reverse(b.len()));
        bases.dedup();
        Self {
            real,
            bases,
            in_memory: None,
        }
    }

    /// The paths of a ledger in memory whose root file the file system
    /// names `root`: a path under its directory, relative or not, made
    /// relative to it.
    pub fn in_memory(root: &Path) -> Self {
        let dir = root.parent().map(text).unwrap_or_default();
        let mut paths = Self::new(root);
        paths.in_memory = Some(dir);
        paths
    }

    /// `name` relative to the ledger directory; a name that is not an
    /// absolute path as it is.
    pub fn relative(&self, name: &str) -> String {
        if let Some(dir) = &self.in_memory {
            let rest = if dir.is_empty() {
                Some(name)
            } else {
                name.strip_prefix(dir.as_str())
                    .and_then(|rest| rest.strip_prefix(std::path::MAIN_SEPARATOR))
            };
            if let Some(rest) = rest {
                return slashes(rest);
            }
        }
        if !Path::new(name).is_absolute() {
            return name.to_string();
        }
        for base in &self.bases {
            if let Some(rest) = name.strip_prefix(base.as_str())
                && let Some(rest) = rest.strip_prefix(std::path::MAIN_SEPARATOR)
            {
                return slashes(rest);
            }
        }
        let resolved = std::fs::canonicalize(name).unwrap_or_else(|_| PathBuf::from(name));
        slashes(&text(&relative_path(&resolved, &self.real)))
    }

    /// `path` relative to the ledger directory.
    pub fn relative_path(&self, path: &Path) -> String {
        self.relative(&text(path))
    }

    /// The text with every absolute path in it made relative: a path between
    /// quotes as a whole, a bare one up to the next space or delimiter, after
    /// the start, a space, `(`, `[` or `=`.
    pub fn message(&self, message: &str) -> String {
        let chars: Vec<char> = message.chars().collect();
        let quote = |c: char| c == '"' || c == '\'';
        let stop = |c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';')
        };
        let mut out = String::with_capacity(message.len());
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '/' {
                let before = i.checked_sub(1).map(|b| chars[b]);
                let end = if before.is_some_and(quote) {
                    chars[i..].iter().position(|&c| quote(c)).map(|n| i + n)
                } else if before.is_none_or(|b| b.is_whitespace() || matches!(b, '(' | '[' | '=')) {
                    let n = chars[i + 1..].iter().position(|&c| stop(c));
                    let end = n.map_or(chars.len(), |n| i + 1 + n);
                    (end > i + 1).then_some(end)
                } else {
                    None
                };
                if let Some(end) = end {
                    let path: String = chars[i..end].iter().collect();
                    out.push_str(&self.relative(&path));
                    i = end;
                    continue;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn slashes(text: &str) -> String {
    if std::path::MAIN_SEPARATOR == '/' {
        text.to_string()
    } else {
        text.replace(std::path::MAIN_SEPARATOR, "/")
    }
}

/// `path` made absolute against the working directory, `.` and `..` removed
/// as text, links not resolved (Python's `os.path.abspath`).
fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The relative path from `base` to `path`, both absolute, with `..` steps
/// (Python's `os.path.relpath`).
fn relative_path(path: &Path, base: &Path) -> PathBuf {
    let path: Vec<Component> = path.components().collect();
    let base: Vec<Component> = base.components().collect();
    let common = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    for part in &path[common..] {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_path_steps_up() {
        assert_eq!(
            relative_path(Path::new("/a/b/c.txt"), Path::new("/a/d")),
            PathBuf::from("../b/c.txt")
        );
        assert_eq!(
            relative_path(Path::new("/a"), Path::new("/a")),
            PathBuf::from(".")
        );
    }
}
