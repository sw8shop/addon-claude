//! `history` and `import`: the conversations that Claude keeps for a folder outside sw8shop, and a copy
//! of one in a project. The originals are only read.

use crate::{
    disk,
    items::{Items, seconds},
    known, request,
    transcript::{LONGEST, Store, config, name, plain},
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use sw8_contract::agent::{Conversation, History, Import, Imported, Kept};
use sw8_platform::folder::{Folder, Kind};
use uuid::Uuid;

/// The answer must stay within 10 s and 1 MiB, so it has only the newest conversations, and of each file
/// only these many bytes of its start and its end are read.
const MOST: usize = 500;
const START: u64 = 1024 * 1024;
const END: u64 = 512 * 1024;

pub fn history() -> Result<Kept> {
    let ask: History = request()?;
    known(ask.contract, 1)?;
    let folder = plain(&ask.folder.canonicalize()?)?;
    let mut files: Vec<(SystemTime, PathBuf)> = files(&folder)?
        .into_iter()
        .filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file)))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files.truncate(MOST);
    let open = open();
    // One that cannot be read hides only itself.
    let mut conversations: Vec<_> =
        files.iter().filter_map(|(_, file)| read(file, &folder, open.as_ref()).ok().flatten()).collect();
    conversations.sort_by_key(|one| std::cmp::Reverse(one.updated));
    Ok(Kept { conversations })
}

pub fn import() -> Result<Imported> {
    let ask: Import = request()?;
    known(ask.contract, 1)?;
    let id: Uuid = ask.session.parse().context("the id of the conversation")?;
    let folder = plain(&ask.folder.canonicalize()?)?;
    let open = open();
    let (file, conversation) = files(&folder)?
        .into_iter()
        .filter(|file| file.file_stem().is_some_and(|stem| stem == id.to_string().as_str()))
        .find_map(|file| Some((file.clone(), read(&file, &folder, open.as_ref()).ok()??)))
        .with_context(|| format!("Claude has no conversation {id} of {folder} any more"))?;

    let store = Store(ask.data);
    let transcripts = disk::folder(&store.0.join("transcripts"))?;
    // These names are left only by an import that was stopped.
    let (new, more, old) = (format!("{id}.import"), format!("{id}.import-more"), format!("{id}.import-old"));
    for left in [&new, &more, &old] {
        remove(&store.0.join("transcripts").join(left))?;
    }
    // A running Claude can be in the middle of the last line.
    let text = fs::read(&file)?;
    let whole = text.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    transcripts.create(&new, None)?.write_all(&text[..whole])?;
    add(&file.with_extension(""), &disk::child(&transcripts, &more)?)?;
    let place = id.to_string();
    if transcripts.info(&place).is_ok() {
        transcripts.rename(&place, &old, true)?;
    }
    transcripts.rename(&more, &place, true)?;
    transcripts.rename(&new, &format!("{id}.jsonl"), true)?;
    remove(&store.0.join("transcripts").join(&old))?;

    let project = repository(&conversation.folder);
    let project = plain(project.as_deref().unwrap_or(&conversation.folder))?;
    let memory = config()?.join("projects").join(name(&project)).join("memory");
    add(&memory, &disk::folder(&store.memory()?)?)?;
    Ok(Imported { conversation })
}

/// Claude's own transcripts of the folder and of those inside it, and maybe of others: a name of Claude
/// does not say where a folder ends. A link leads into a sw8shop project.
fn files(folder: &str) -> Result<Vec<PathBuf>> {
    let name = name(folder);
    let start = &name[..name.len().min(LONGEST)];
    let all = match fs::read_dir(config()?.join("projects")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        all => all?,
    };
    let mut files = vec![];
    for dir in all {
        let dir = dir?;
        if !dir.file_name().to_string_lossy().starts_with(start) || !dir.file_type()?.is_dir() {
            continue;
        }
        for file in fs::read_dir(dir.path())? {
            let (file, path) = file.map(|file| (file.file_type(), file.path()))?;
            let id =
                path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|id| Uuid::parse_str(id).is_ok());
            if id && file?.is_file() && path.extension().is_some_and(|end| end == "jsonl") {
                files.push(path);
            }
        }
    }
    Ok(files)
}

/// `None`: it began elsewhere, or it has no message of the user.
fn read(file: &Path, folder: &str, open: Option<&HashSet<String>>) -> Result<Option<Conversation>> {
    let id = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let bytes = file.metadata()?.len();
    let (mut items, mut began, mut message) = (Items::default(), None, None);
    for line in BufReader::new(File::open(file)?.take(START)).split(b'\n') {
        let Ok(line) = serde_json::from_slice::<Value>(&line?) else { continue };
        if began.is_none()
            && let Some(cwd) = line["cwd"].as_str()
        {
            if !Path::new(&plain(Path::new(cwd))?).starts_with(folder) {
                return Ok(None);
            }
            began = Some(PathBuf::from(cwd));
        }
        message = message.or_else(|| items.line(&line).into_iter().find(|item| item.kind == "user"));
        if began.is_some() && message.is_some() {
            break;
        }
    }
    let Some(began) = began else { return Ok(None) };
    if message.is_none() && bytes <= START {
        return Ok(None);
    }

    let mut end = File::open(file)?;
    end.seek(SeekFrom::Start(bytes.saturating_sub(END)))?;
    let mut text = vec![];
    end.take(END).read_to_end(&mut text)?;
    let (mut own, mut given, mut model, mut effort, mut updated) = (None, None, None, None, None);
    let string = |value: &Value| value.as_str().filter(|text| !text.is_empty()).map(String::from);
    for line in text.split(|byte| *byte == b'\n').rev() {
        let Ok(line) = serde_json::from_slice::<Value>(line) else { continue };
        updated = updated.or_else(|| line["timestamp"].as_str().and_then(seconds));
        match line["type"].as_str() {
            Some("custom-title") => given = given.or_else(|| string(&line["customTitle"])),
            Some("ai-title") => own = own.or_else(|| string(&line["aiTitle"])),
            // Claude writes its own errors as answers of a model "<synthetic>".
            Some("assistant") if model.is_none() && line["message"]["model"] != "<synthetic>" => {
                model = string(&line["message"]["model"]);
                effort = string(&line["effort"]);
            }
            _ => {}
        }
    }
    let changed = file.metadata()?.modified()?.duration_since(UNIX_EPOCH)?.as_secs();
    let title = given.or(own).or(message.map(|item| item.text)).unwrap_or_else(|| id.clone());
    // The answer has room for many.
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
    let running = open.map(|open| open.contains(&id));
    let updated = updated.unwrap_or(changed);
    Ok(Some(Conversation { id, title, model, effort, folder: began, updated, bytes, running }))
}

/// The conversations that a Claude has open now. A Claude that was killed leaves its file, and another
/// program can have its pid since, so the start time must be the same.
#[cfg(unix)]
fn open() -> Option<HashSet<String>> {
    let all = match fs::read_dir(config().ok()?.join("sessions")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(HashSet::new()),
        all => all.ok()?,
    };
    let output = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,lstart="])
        .envs([("LC_ALL", "C"), ("TZ", "UTC")])
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let alive: HashSet<String> = String::from_utf8_lossy(&output.stdout).lines().map(words).collect();
    let sessions = all.filter_map(|file| {
        let session: Value = serde_json::from_slice(&fs::read(file.ok()?.path()).ok()?).ok()?;
        let start = words(&format!("{} {}", session["pid"], session["procStart"].as_str()?));
        alive.contains(&start).then(|| session["sessionId"].as_str().map(String::from))?
    });
    Some(sessions.collect())
}

/// The format of the start time on Windows is unknown, so no conversation counts as open or closed.
#[cfg(windows)]
fn open() -> Option<HashSet<String>> {
    None
}

/// The git repository of the folder, for a worktree the main one. Claude keeps one memory and one trust for
/// it. Without git both belong to the folder.
pub fn repository(folder: &Path) -> Option<PathBuf> {
    for dir in folder.ancestors() {
        let git = dir.join(".git");
        if git.is_dir() {
            return Some(dir.into());
        }
        let Ok(text) = fs::read_to_string(&git) else { continue };
        return Some(main_of(dir, &text).unwrap_or(dir.into()));
    }
    None
}

/// The main repository of a worktree, from "gitdir: MAIN/.git/worktrees/NAME" in its `.git`. Anybody can write
/// such a file, so the main repository must name the worktree too. A submodule has .git/modules/NAME, and it is
/// a repository of its own.
fn main_of(worktree: &Path, git: &str) -> Option<PathBuf> {
    let kept = worktree.join(git.trim().strip_prefix("gitdir: ")?).canonicalize().ok()?;
    let back = kept.join(fs::read_to_string(kept.join("gitdir")).ok()?.trim()).canonicalize().ok()?;
    let main = kept.parent().filter(|all| all.ends_with(".git/worktrees"))?.ancestors().nth(2)?;
    (back == worktree.join(".git").canonicalize().ok()?).then(|| main.into())
}

/// Copies the files that are not there yet. It follows no link, because one could lead to a login.
fn add(from: &Path, to: &Folder) -> Result<()> {
    match Folder::open(from) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        from_folder => fill(&from_folder.with_context(|| from.display().to_string())?, to),
    }
}

fn fill(from: &Folder, to: &Folder) -> Result<()> {
    for (name, info) in from.entries()? {
        if info.kind == Kind::Folder {
            fill(&from.folder(&name)?, &disk::child(to, &name)?)?;
        } else if info.kind == Kind::File && to.info(&name).is_err() {
            let (mut file, _) = from.file(&name)?;
            let new = format!("{}.import", Uuid::new_v4());
            let mut copy = to.create(&new, Some(&file))?;
            io::copy(&mut file, &mut copy)?;
            to.rename(&new, &name, false)?;
        }
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(found) if found.is_dir() => Ok(fs::remove_dir_all(path)?),
        Ok(_) => Ok(fs::remove_file(path)?),
        Err(_) => Ok(()),
    }
}
