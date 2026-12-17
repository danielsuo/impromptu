use super::resolve_path_with_roots;
use std::path::{Component, Path, PathBuf};

pub fn resolve_path(raw: &str) -> Option<PathBuf> {
    resolve_path_with_roots(raw, &[])
}

/// Lexically folds `.` and `..` components on `path`.
///
/// When `jail_root` is `Some(root)`, confines traversal inside canonical `root`, canonicalizing
/// existing prefixes and rejecting `..` past `root` or after a missing segment.
pub fn fold_lex_path(path: &Path, jail_root: Option<&Path>) -> Result<PathBuf, String> {
    let cr = jail_root
        .map(|r| std::fs::canonicalize(r).map_err(|e| format!("root: {e}")))
        .transpose()?;
    let raw = path.to_string_lossy();
    let esc = || format!("Path '{raw}' escapes root");
    let (rel, mut cur) = match (&cr, jail_root) {
        (Some(cr), Some(r)) => {
            if path.is_absolute() && !path.starts_with(r) && !path.starts_with(cr) {
                return Err(esc());
            }
            (path.strip_prefix(r).or_else(|_| path.strip_prefix(cr)).unwrap_or(path), cr.clone())
        }
        _ => (path, PathBuf::new()),
    };
    let mut miss = cr.is_none();
    for c in rel.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(root) = &cr {
                    if miss || &cur == root {
                        return Err(esc());
                    }
                    cur.pop();
                } else if cur
                    .components()
                    .next_back()
                    .is_some_and(|x| matches!(x, Component::Normal(_)))
                {
                    cur.pop();
                } else {
                    cur.push(c);
                }
            }
            Component::Normal(s) => {
                cur.push(s);
                if !miss {
                    match std::fs::symlink_metadata(&cur) {
                        Ok(_) => {
                            cur = std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                            if cr.as_ref().is_some_and(|root| !cur.starts_with(root)) {
                                return Err(esc());
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => miss = true,
                        Err(e) => return Err(format!("{raw}: {e}")),
                    }
                }
            }
            _ if cr.is_some() => {}
            _ => cur.push(c),
        }
    }
    if cr.as_ref().is_some_and(|root| !cur.starts_with(root)) {
        return Err(esc());
    }
    Ok(cur)
}
