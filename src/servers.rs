//! The MCP servers of a project's `.mcp.json`. Claude asks about each new one only in its terminal, so a chat
//! starts without those that the user did not allow yet.

use crate::{import::repository, transcript::config, trust, update::MANAGED};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind::{NotFound, PermissionDenied},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Servers {
    /// All that the chat starts without, also the ones that the user refused.
    pub off: BTreeSet<String>,
    /// Those of them without an answer of the user.
    pub new: BTreeSet<String>,
}

/// `None`: a `.mcp.json` cannot be read here. Claude may still read it.
pub fn of(folder: &Path) -> Result<Option<Servers>> {
    let folder = folder.canonicalize()?;
    let mut names = BTreeSet::new();
    // Claude takes the file of each folder above too.
    for dir in folder.ancestors() {
        let found = match fs::read(dir.join(".mcp.json")) {
            Err(error) if matches!(error.kind(), NotFound | PermissionDenied) => continue,
            Err(_) => None,
            Ok(bytes) => self::names(&bytes),
        };
        let Some(found) = found else { return Ok(None) };
        names.extend(found);
    }
    if names.is_empty() {
        return Ok(Some(Servers::default()));
    }

    let settings: Vec<Value> = settings(&folder)?.into_iter().flatten().collect();
    let all = settings.iter().find_map(|one| one["enableAllProjectMcpServers"].as_bool()) == Some(true);
    let listed = |key: &str, name: &str| {
        settings.iter().filter_map(|one| one[key].as_array()).flatten().any(|one| one == name)
    };
    let refused = |name: &str| listed("disabledMcpjsonServers", name);
    let off: BTreeSet<String> = names
        .into_iter()
        .filter(|name| refused(name) || !(all || listed("enabledMcpjsonServers", name)))
        .collect();
    let new = off.iter().filter(|name| !refused(name)).cloned().collect();
    Ok(Some(Servers { off, new }))
}

/// The settings that Claude takes for a start in this folder, the strongest first. `None`: a file is
/// there, but cannot be read here. Claude may still read it.
pub fn settings(folder: &Path) -> Result<Vec<Option<Value>>> {
    let main = repository(folder);
    let main = main.as_deref().unwrap_or(folder);
    let mut files = vec![MANAGED.into()];
    // Claude does not take a project's word before the user trusted this very project.
    if trust::own(folder)? {
        files.push(main.join(".claude/settings.local.json"));
        files.push(folder.join(".claude/settings.local.json"));
        files.push(folder.join(".claude/settings.json"));
    }
    files.push(config()?.join("settings.json"));
    let read = |file: &PathBuf| match fs::read(file) {
        Err(error) if error.kind() == NotFound => None,
        bytes => Some(bytes.ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())),
    };
    Ok(files.iter().filter_map(read).collect())
}

/// Claude also takes a file with a byte order mark or with wrong UTF-8.
fn names(bytes: &[u8]) -> Option<Vec<String>> {
    let text = String::from_utf8_lossy(bytes);
    let file: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    match &file["mcpServers"] {
        Value::Null => Some(Vec::new()),
        servers => Some(servers.as_object()?.keys().cloned().collect()),
    }
}
