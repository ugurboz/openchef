//! What a file pattern on a command line (`cat src/*.rs`) matches now, so that a command
//! that only reads is judged by the files it reads (D-148).

use std::path::Path;

use crate::rule::segment_match;

/// Most matches, and most folder entries looked at for them; more asks.
const MAX_FILES: usize = 1000;
const MAX_ENTRIES: usize = 20_000;

/// The paths `pattern` matches from `dir`, written as the shell would; empty when it
/// matches nothing. Names that begin with a dot are among them, which only some shells
/// match. `None` when this cannot tell: `**`, `..` after a pattern, a folder that is
/// not `ours`, too many files.
/// shortcut: compares case as written; a shell with `nocaseglob` set matches more.
pub(crate) fn expand(
    pattern: &str,
    dir: &Path,
    ours: impl Fn(&Path) -> bool,
) -> Option<Vec<String>> {
    let is_pattern = |part: &str| part.contains(['*', '?']);
    let (pattern, folders_only) = match pattern.strip_suffix('/') {
        Some(p) => (p, true),
        None => (pattern, false),
    };
    let first = pattern.find(['*', '?'])?;
    let (head, rest) = pattern.split_at(pattern[..first].rfind('/').map_or(0, |i| i + 1));
    let parts: Vec<&str> = rest.split('/').collect();
    if rest.contains("**") || parts.iter().any(|p| p.is_empty() || *p == "..") {
        return None;
    }
    if !ours(&dir.join(head)) {
        return None;
    }
    let mut paths = vec![head.to_owned()];
    let mut looked_at = 0;
    for (i, part) in parts.iter().enumerate() {
        let mut next = Vec::new();
        for path in &paths {
            let folder = dir.join(path);
            if !is_pattern(part) {
                if folder.join(part).symlink_metadata().is_ok() {
                    next.push(format!("{path}{part}"));
                }
                continue;
            }
            // What is no readable folder matches nothing, for the shell too.
            for entry in std::fs::read_dir(&folder).into_iter().flatten() {
                looked_at += 1;
                let name = entry.ok()?.file_name().into_string().ok()?;
                if segment_match(part, &name) {
                    next.push(format!("{path}{name}"));
                }
                if looked_at > MAX_ENTRIES || next.len() > MAX_FILES {
                    return None;
                }
            }
        }
        if folders_only || i + 1 < parts.len() {
            next.retain(|p| dir.join(p).is_dir());
            for p in &mut next {
                p.push('/');
            }
        }
        paths = next;
    }
    Some(paths)
}
