//! Claude's trust for a folder that sw8shop made itself: the folder of a draft, and a project folder at
//! Create project. Claude keeps it in its own config as `projects[<folder>].hasTrustDialogAccepted`,
//! which it writes itself after its question. The addon writes that one entry first, so that Claude does
//! not ask about a folder of sw8shop, and agents that start together do not each ask.

use crate::{import::repository, transcript::plain};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};
use sw8_platform::Private;

/// How long the addon waits for Claude's lock on its config, which Claude holds for a few
/// milliseconds per write.
const WAIT: Duration = Duration::from_secs(3);

const TRUSTED: &str = "hasTrustDialogAccepted";

/// Trusts exactly `root` for Claude. On an error nothing is written, and Claude asks as usual.
pub fn folder(root: &Path) -> Result<()> {
    // The daemon gives the real path of the folder that it made. A link anywhere on the way, or a
    // folder that is not there any more, makes it another one.
    let folder = root.canonicalize()?;
    if plain(&folder)? != plain(root)? || !folder.is_dir() {
        bail!("{} is not a folder that sw8shop made", root.display());
    }
    let file = config()?.canonicalize().context("Claude has no config yet")?;

    // The lock of Claude's own writes: a folder next to the file.
    let mut lock = OsString::from(&file);
    lock.push(".lock");
    let start = Instant::now();
    while let Err(error) = fs::create_dir(&lock) {
        if error.kind() != ErrorKind::AlreadyExists || start.elapsed() > WAIT {
            bail!("Claude's config stays locked: {error}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let written = write(&file, &folder);
    fs::remove_dir(&lock)?;
    written
}

/// Claude asks nothing about a folder when its own project is trusted, or outside of git a folder above it.
pub fn trusted(root: &Path) -> Result<bool> {
    let root = root.canonicalize()?;
    let above = || root.ancestors().any(|dir| entry(dir, TRUSTED).unwrap_or(false));
    Ok(own(&root)? || (repository(&root).is_none() && above()))
}

/// The user trusted this very project: the folder, or in git its repository or worktree.
pub fn own(folder: &Path) -> Result<bool> {
    let worktree = folder.ancestors().find(|dir| dir.join(".git").exists()).unwrap_or(folder);
    Ok(entry(worktree, TRUSTED)? || entry(repository(folder).as_deref().unwrap_or(folder), TRUSTED)?)
}

/// The user answered Claude's question about imports from outside, with yes or no.
pub fn imports_answered(folder: &Path) -> Result<bool> {
    let project = repository(folder);
    entry(project.as_deref().unwrap_or(folder), "hasClaudeMdExternalIncludesWarningShown")
}

fn entry(folder: &Path, key: &str) -> Result<bool> {
    let Ok(bytes) = fs::read(config()?) else { return Ok(false) };
    let config: Value = serde_json::from_slice(&bytes).context("Claude's config")?;
    Ok(config["projects"][plain(folder)?][key] == true)
}

/// The user told Claude to use the browser and saw its introduction. Claude then shows nothing first.
pub fn browser() -> bool {
    let config = config().ok().and_then(|file| fs::read(file).ok());
    let config = config.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    config.is_some_and(|config| {
        ["claudeInChromeDefaultEnabled", "hasCompletedClaudeInChromeOnboarding"]
            .iter()
            .all(|key| config[key] == true)
    })
}

/// Claude's config file.
fn config() -> Result<PathBuf> {
    let home = env::home_dir().context("this user has no home folder")?;
    let custom = env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    if custom.clone().unwrap_or_else(|| home.join(".claude")).join(".config.json").exists() {
        bail!("Claude may still use its old config file .config.json");
    }
    Ok(custom.unwrap_or(home).join(".claude.json"))
}

/// Adds the one entry and keeps everything else of the file.
fn write(file: &Path, folder: &Path) -> Result<()> {
    let mut config: Value = serde_json::from_slice(&fs::read(file)?)?;
    let key = plain(folder)?;
    let projects = config.as_object_mut().context("Claude's config is not an object")?;
    let projects = projects.entry("projects").or_insert_with(|| json!({}));
    let entry = projects.as_object_mut().context("its projects are not an object")?;
    let entry = entry.entry(key).or_insert_with(|| json!({}));
    let entry = entry.as_object_mut().context("the entry of the folder is not an object")?;
    if entry.get(TRUSTED) == Some(&Value::Bool(true)) {
        return Ok(());
    }
    entry.insert(TRUSTED.into(), Value::Bool(true));

    // Like Claude: a new file next to it, then one rename, so that no reader sees half of it.
    let mut temp = OsString::from(file);
    temp.push(format!(".sw8shop-{}", process::id()));
    let temp = PathBuf::from(temp);
    // Private from the start, like Claude's own file. A file of that name that is already there stays.
    let mut out = OpenOptions::new().write(true).create_new(true).private().open(&temp)?;
    let done = (|| -> Result<()> {
        out.write_all(serde_json::to_string_pretty(&config)?.as_bytes())?;
        out.sync_all()?;
        Ok(fs::rename(&temp, file)?)
    })();
    if done.is_err() {
        let _ = fs::remove_file(&temp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_config_is_private_and_a_file_in_the_way_stays() {
        let dir = env::temp_dir().canonicalize().unwrap().join(format!("sw8-trust-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join(".claude.json");
        fs::write(&file, r#"{"theme":"dark"}"#).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();

        let mut temp = OsString::from(&file);
        temp.push(format!(".sw8shop-{}", process::id()));
        fs::write(&temp, "not ours").unwrap();
        assert!(write(&file, Path::new("/new")).is_err());
        assert_eq!(fs::read_to_string(&temp).unwrap(), "not ours");
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"theme":"dark"}"#);

        fs::remove_file(&temp).unwrap();
        write(&file, Path::new("/new")).unwrap();
        let config: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            config,
            json!({ "theme": "dark", "projects": { "/new": { "hasTrustDialogAccepted": true } } })
        );
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&file).unwrap().permissions()) & 0o777,
            0o600
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
