//! The files that a CLAUDE.md imports from outside the agent's folder. Claude asks about them only in its
//! terminal, and a chat starts without them until the user allowed them there.

use crate::{
    transcript::{config, plain},
    trust,
};
use anyhow::Result;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Component, Path, PathBuf, Prefix},
};

/// How many imports Claude follows from one file to the next.
const HOPS: usize = 4;

/// The outside files that wait for the user's first answer. After it Claude never asks again.
pub fn waiting(folder: &Path) -> Result<BTreeSet<PathBuf>> {
    let folder = folder.canonicalize()?;
    let mut outside = BTreeSet::new();
    if trust::imports_answered(&folder)? {
        return Ok(outside);
    }
    let folder = PathBuf::from(plain(&folder)?);
    let own = config()?.canonicalize().ok();
    let mut files = vec![];
    for dir in folder.ancestors() {
        files.extend([dir.join("CLAUDE.md"), dir.join("CLAUDE.local.md")]);
        // Claude does not ask about the user's own files.
        let claude = dir.join(".claude");
        if claude.canonicalize().ok() != own {
            files.push(claude.join("CLAUDE.md"));
            rules(&claude.join("rules"), &mut files);
        }
    }
    let mut seen: BTreeSet<PathBuf> = files.iter().cloned().collect();
    for _ in 0..HOPS {
        let mut next = vec![];
        for file in files.iter().filter(|file| file.is_file()) {
            let Ok(bytes) = fs::read(file) else { continue };
            for path in imports(&String::from_utf8_lossy(&bytes), file) {
                let inside = path.starts_with(&folder);
                // A look at another computer's file would send it the user's Windows login.
                if (inside || !remote(&path)) && !path.is_file() {
                    continue;
                }
                if !inside {
                    outside.insert(path);
                } else if seen.insert(path.clone()) {
                    next.push(path);
                }
            }
        }
        files = next;
    }
    Ok(outside)
}

/// A Windows path that is not on a drive, such as `//host/share/a.md`.
fn remote(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
}

/// Follows no linked folder, because it could lead back to itself.
fn rules(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            rules(&path, files);
        } else if path.extension().is_some_and(|end| end == "md") {
            files.push(path);
        }
    }
}

/// The paths after an `@` in the text of `file`, except in code and in HTML comments.
fn imports(text: &str, file: &Path) -> Vec<PathBuf> {
    let text = prose(text);
    let mut found = vec![];
    for (at, _) in text.match_indices('@') {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| !c.is_whitespace() && c != '*') {
            continue;
        }
        let mut path = String::new();
        let mut chars = text[at + 1..].chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.next_if_eq(&' ').is_some() => path.push(' '),
                c if c.is_whitespace() => break,
                c => path.push(c),
            }
        }
        let path = if before == Some('*') { path.split('*').next().unwrap_or_default() } else { &path };
        let full = match path.strip_prefix("~/") {
            Some(rest) => env::home_dir().map(|home| home.join(rest)),
            None => file.parent().map(|dir| dir.join(path)),
        };
        // By the written path, as Claude decides what is outside: it follows no link.
        found.extend(full.map(|full| {
            full.components().fold(PathBuf::new(), |mut path, part| {
                if part == Component::ParentDir {
                    path.pop();
                } else {
                    path.push(part);
                }
                path
            })
        }));
    }
    found
}

/// The text without fenced blocks, code spans and HTML comments.
fn prose(text: &str) -> String {
    let mut prose = String::new();
    let mut fence = None;
    let mut comment = false;
    for line in text.lines() {
        let start = line.trim_start();
        let mark = ["```", "~~~"].into_iter().find(|mark| start.starts_with(mark));
        if !comment && mark.is_some() && (fence.is_none() || fence == mark) {
            fence = if fence.is_none() { mark } else { None };
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let mut rest = line;
        loop {
            if comment {
                let Some((_, after)) = rest.split_once("-->") else { break };
                (rest, comment) = (after, false);
            }
            let Some(at) = rest.find(['`', '<']) else {
                prose.push_str(rest);
                break;
            };
            prose.push_str(&rest[..at]);
            rest = &rest[at..];
            if let Some(after) = rest.strip_prefix("<!--") {
                (rest, comment) = (after, true);
            } else {
                let ticks = &rest[..rest.len() - rest.trim_start_matches('`').len()];
                let span = (!ticks.is_empty()).then(|| rest[ticks.len()..].split_once(ticks)).flatten();
                // One character stands for the code, so that an @ after it does not begin a word.
                prose.push(rest.chars().next().unwrap_or_default());
                rest = span.map_or(&rest[ticks.len().max(1)..], |(_, after)| after);
            }
        }
        prose.push('\n');
    }
    prose
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_import_is_a_word_with_an_at_outside_of_code() {
        let text = "@a.md see @../b\\ c.md, **@d.md** me@x.md `@no.md` ``@no.md``\n```\n@no.md\n```\n\
            <!-- @no.md\n@no.md --> @e.md\n~~~\n```\n@no.md\n~~~\na < b @/f.md";
        let found = imports(text, Path::new("/p/q/CLAUDE.md"));
        let expected = ["/p/q/a.md", "/p/b c.md,", "/p/q/d.md", "/p/q/e.md", "/f.md"];
        assert_eq!(found, expected.map(PathBuf::from));
    }

    #[test]
    fn a_path_of_another_computer_is_remote() {
        let found = imports("@//host/share/a.md @b.md", Path::new("C:/p/CLAUDE.md"));
        assert_eq!(found.iter().map(|path| remote(path)).collect::<Vec<_>>(), [cfg!(windows), false]);
    }
}
