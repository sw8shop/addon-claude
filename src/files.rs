//! The files that the user sends with a message. Claude gets each path, and a picture also as a picture.
//! The paths stand in a block of their own in the message, so Claude's transcript keeps them for the chat.

use crate::{disk, transcript::plain};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

const START: &str = "<attached-files>\n";
const END: &str = "\n</attached-files>";

/// A picture is whole in memory, here and in Claude, which makes a large one smaller itself. A larger file
/// goes only as a path.
const LARGEST: u64 = 32 << 20;

/// The content of Claude's message.
pub fn content(text: &str, paths: &[PathBuf]) -> Value {
    if paths.is_empty() {
        return text.into();
    }
    let mut blocks = vec![];
    // Claude's API refuses an empty text.
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    blocks.extend(paths.iter().filter_map(|path| picture(path)));
    let names: Vec<_> = paths.iter().map(|path| path.to_string_lossy()).collect();
    blocks.push(json!({ "type": "text", "text": format!("{START}{}{END}", names.join("\n")) }));
    blocks.into()
}

/// The text and the paths of a message, from its content.
pub fn split(content: &Value) -> (String, Vec<PathBuf>) {
    let mut text = content.as_str().unwrap_or_default().to_string();
    let mut paths = vec![];
    for block in content.as_array().into_iter().flatten().filter_map(|block| block["text"].as_str()) {
        match block.strip_prefix(START).and_then(|rest| rest.strip_suffix(END)) {
            Some(names) => paths.extend(names.lines().map(PathBuf::from)),
            None => text.push_str(block),
        }
    }
    (text, paths)
}

/// The picture formats that Claude takes, by their first bytes: Claude's API refuses a wrong name.
fn picture(path: &Path) -> Option<Value> {
    // Sent files lie in the project. Another path is the user's own, and can be a link.
    let (mut file, info) = disk::file(&disk::real(path).ok()?).ok()??;
    if info.size > LARGEST {
        return None;
    }
    let mut bytes = vec![];
    file.by_ref().take(12).read_to_end(&mut bytes).ok()?;
    let kind = match &bytes[..] {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => "image/webp",
        _ => return None,
    };
    file.read_to_end(&mut bytes).ok()?;
    let data = BASE64_STANDARD.encode(bytes);
    Some(json!({ "type": "image", "source": { "type": "base64", "media_type": kind, "data": data } }))
}

/// Claude's rules that let it read exactly this file, or what is below this folder, without a question. Also
/// where a link of the user leads, because Claude checks both.
pub fn rules(path: &Path) -> BTreeSet<String> {
    let real = disk::real(path).ok();
    [Some(path), real.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|path| plain(path).ok())
        .map(rule)
        .collect()
}

fn rule(path: String) -> String {
    // Claude writes C:/a as /c/a.
    let path = match path.split_once(':') {
        Some((drive, rest)) if cfg!(windows) => format!("/{}{rest}", drive.to_lowercase()),
        _ => path,
    };
    let mut rule = String::from("Read(/");
    for c in path.chars() {
        // A rule is a pattern, so a name such as "[1].txt" would allow other files.
        if matches!(c, '\\' | '[' | ']' | '*' | '?') {
            rule.push('\\');
        }
        rule.push(c);
    }
    rule.push(')');
    rule
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_message_keeps_its_files() {
        assert_eq!(content("hi", &[]), json!("hi"));
        let picture = std::env::temp_dir().join(format!("sw8-{}.txt", uuid::Uuid::new_v4()));
        fs::write(&picture, b"\x89PNG\r\n\x1a\nrest of it").unwrap();
        let paths = [picture.clone(), PathBuf::from("/gone/a b.pdf")];
        let sent = content("look", &paths);
        fs::remove_file(picture).unwrap();
        assert_eq!(sent[1]["source"]["media_type"], "image/png");
        assert_eq!(sent.as_array().unwrap().len(), 3);
        assert_eq!(split(&sent), ("look".into(), paths.to_vec()));
        let only = content("", &paths[1..]);
        assert_eq!(only.as_array().unwrap().len(), 1);
        assert_eq!(split(&only), (String::new(), paths[1..].to_vec()));
    }

    #[cfg(unix)]
    #[test]
    fn a_rule_allows_only_its_path() {
        assert_eq!(rule("/a/x[1]*.txt".into()), r"Read(//a/x\[1\]\*.txt)");
    }
}
