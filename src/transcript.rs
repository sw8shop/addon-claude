//! Claude keeps a conversation in `~/.claude/projects/<folder of the root>/<id>.jsonl` and
//! `<id>/`, or in `$CLAUDE_CONFIG_DIR/projects/`. Here both live in the project and Claude's
//! folder only has links to them, so the project is complete at each moment and the login stays
//! with the computer. On Windows a link to a file needs Developer Mode, so there Claude's whole folder
//! of the root is a directory junction to the project's, unless the user's own conversations are in it.
//! A hard link would stay on one drive, and it splits when git replaces either file.

use crate::disk;
use anyhow::{Context, Result, bail};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process,
    time::SystemTime,
};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

/// Claude shortens a longer name with a hash of its own, so the addon would look in the wrong folder.
pub const LONGEST: usize = 200;

/// The portable data of this addon in a project.
pub struct Store(pub PathBuf);

impl Store {
    pub fn file(&self, id: Uuid) -> PathBuf {
        self.0.join(format!("transcripts/{id}.jsonl"))
    }

    /// How long the turns of the conversation took, see `times`.
    pub fn times(&self, id: Uuid) -> PathBuf {
        self.0.join(format!("times/{id}.jsonl"))
    }

    /// Claude's own memory of the project, which moves with it like its conversations.
    pub fn memory(&self) -> Result<PathBuf> {
        let memory = self.0.join("memory");
        disk::folder(&memory)?;
        Ok(memory)
    }

    fn mark_file(&self, id: Uuid) -> PathBuf {
        self.0.join(format!("empty/{id}"))
    }

    pub fn has(&self, id: Uuid) -> Result<bool> {
        Ok(disk::file(&self.file(id))?.is_some())
    }

    /// The conversation that Claude opens for `id`: itself, or before its first message the one that it
    /// forks, because until then Claude has written nothing of a fork.
    pub fn source(&self, id: Uuid) -> Result<Option<Uuid>> {
        if self.has(id)? {
            return Ok(Some(id));
        }
        let from = disk::text(&self.fork_file(id))?.and_then(|from| from.parse().ok());
        Ok(match from {
            Some(from) if self.has(from)? => Some(from),
            _ => None,
        })
    }

    /// A copy of the conversation as it is now, under an id of its own, for a fork: the agent that it comes
    /// from can go on, and Claude writes the fork only at its first message.
    pub fn snapshot(&self, id: Uuid) -> Result<Uuid> {
        let kept = Uuid::new_v4();
        let text = disk::text(&self.file(id))?.context("the conversation to copy is gone")?;
        // Claude may be writing the last line.
        let whole = text.rfind('\n').map_or(0, |end| end + 1);
        disk::create(&self.file(kept), &text.as_bytes()[..whole])?;
        // Without them only the times of the old turns are missing.
        if let Ok(Some(times)) = disk::text(&self.times(id)) {
            let _ = disk::write(&self.times(kept), times.as_bytes());
        }
        Ok(kept)
    }

    pub fn forks(&self, id: Uuid, from: Uuid) -> Result<()> {
        // Without them the agent still starts, and only the times of the old turns are missing.
        if let Ok(Some(times)) = disk::text(&self.times(from)) {
            let _ = disk::write(&self.times(id), times.as_bytes());
        }
        // The id is new, so nothing has this place.
        Ok(disk::create(&self.fork_file(id), from.to_string().as_bytes())?)
    }

    fn fork_file(&self, id: Uuid) -> PathBuf {
        self.0.join(format!("forks/{id}"))
    }

    /// Claude writes no transcript before the first message. Without this mark, text that somebody
    /// only typed looks like a lost conversation.
    pub fn is_empty(&self, id: Uuid) -> bool {
        matches!(disk::file(&self.mark_file(id)), Ok(Some(_)))
    }

    /// `empty`: Claude wrote no transcript and nobody sent a message.
    pub fn mark(&self, id: Uuid, empty: bool) -> Result<()> {
        let mark = self.mark_file(id);
        if !empty {
            return Ok(disk::remove(&mark)?);
        }
        match disk::create(&mark, b"") {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Makes Claude read and write this conversation in the project. It only adds links. Whatever
    /// else has their place belongs to the user, and then it fails and changes nothing.
    pub fn link(&self, folder: &Path, id: Uuid) -> Result<()> {
        let pairs = self.pairs(folder, id)?;
        let mut missing = vec![];
        for (claude, ours) in &pairs {
            if claude.symlink_metadata().is_err_and(|e| e.kind() == ErrorKind::NotFound) {
                missing.push((claude, ours));
            } else if !leads_to(claude, ours) {
                bail!(
                    "{} is not from this project, so it stays as it is and the agent does not start. \
                     If you do not need it, move it away and start the agent again",
                    claude.display()
                );
            }
        }
        for (claude, ours) in missing {
            fs::create_dir_all(claude.parent().context("Claude's place has no folder")?)?;
            make_link(ours, claude).with_context(|| format!("link {}", claude.display()))?;
        }
        Ok(())
    }

    /// Moves a conversation into the project that the running Claude made after `start`.
    pub fn adopt(&self, folder: &Path, id: Uuid, start: SystemTime) -> Result<()> {
        let (claude, ours) = self.pairs(folder, id)?.swap_remove(0);
        if let Ok(found) = claude.symlink_metadata()
            && found.is_file()
        {
            // An older one is the user's own, not one that this Claude made.
            if found.created()? < start {
                bail!("{} is older than this start of Claude", claude.display());
            }
            if self.has(id)? {
                bail!("{} and {} both exist", claude.display(), ours.display());
            }
            // Claude can have it open. The project can be on another disk.
            if fs::hard_link(&claude, &ours).is_err() {
                disk::create(&ours, &fs::read(&claude)?)?;
            }
            let new = claude.with_extension(format!("sw8shop-{}", process::id()));
            make_link(&ours, &new)?;
            fs::rename(&new, &claude)?;
        }
        self.link(folder, id)
    }

    /// Claude uses the place in this project for the conversation.
    pub fn owns(&self, folder: &Path, id: Uuid) -> bool {
        let (claude, ours) = self.place(folder, id);
        leads_to(&claude, &ours)
    }

    /// The link of Claude that leads to the conversation in the project, and its target.
    fn place(&self, folder: &Path, id: Uuid) -> (PathBuf, PathBuf) {
        match whole(folder) {
            true => (folder.into(), self.0.join("transcripts")),
            false => (folder.join(format!("{id}.jsonl")), self.file(id)),
        }
    }

    /// The places of Claude, each with the one in the project. The first one is the conversation's.
    fn pairs(&self, folder: &Path, id: Uuid) -> Result<Vec<(PathBuf, PathBuf)>> {
        disk::folder(&self.0.join("transcripts"))?;
        let file = self.file(id);
        self.has(id)?;
        if whole(folder) {
            return Ok(vec![self.place(folder, id)]);
        }
        let more = file.with_extension("");
        disk::folder(&more)?;
        Ok(vec![self.place(folder, id), (folder.join(id.to_string()), more)])
    }
}

/// Claude's whole folder of the root is the link.
fn whole(folder: &Path) -> bool {
    cfg!(windows) && !folder.symlink_metadata().is_ok_and(|found| found.is_dir())
}

#[cfg(unix)]
fn make_link(target: &Path, place: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, place)
}

/// A junction needs no Developer Mode, a link to a file does.
#[cfg(windows)]
fn make_link(target: &Path, place: &Path) -> std::io::Result<()> {
    if target.is_dir() {
        return junction::create(target, place);
    }
    std::os::windows::fs::symlink_file(target, place).map_err(|error| match error.raw_os_error() {
        // ERROR_PRIVILEGE_NOT_HELD
        Some(1314) => std::io::Error::other(
            "the user's own conversations of this folder are there, and Windows links one more only in \
             Developer Mode. Turn it on in the settings of Windows, or move the folder away, and start the \
             agent again",
        ),
        _ => error,
    })
}

/// The target does not have to exist yet, but its folder does.
fn leads_to(link: &Path, target: &Path) -> bool {
    let place = |path: &Path| Some((path.parent()?.canonicalize().ok()?, path.file_name()?.to_owned()));
    fs::read_link(link).is_ok_and(|old| place(&old).is_some_and(|old| Some(old) == place(target)))
}

/// Where Claude looks for the conversations of a root.
pub fn folder(root: &Path) -> Result<PathBuf> {
    let name = name(&plain(&root.canonicalize()?)?);
    if name.len() > LONGEST {
        bail!("the path of the project is too long for Claude, use at most {LONGEST} characters");
    }
    Ok(config()?.join("projects").join(name))
}

/// Claude's own folder.
pub fn config() -> Result<PathBuf> {
    match env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(env::home_dir().context("this user has no home folder")?.join(".claude")),
    }
}

/// The path as Claude knows it: on Windows without the verbatim prefix of `canonicalize`, and with `/`.
pub fn plain(path: &Path) -> Result<String> {
    let text = path.to_str().with_context(|| format!("{} is not UTF-8", path.display()))?;
    let text = match text.strip_prefix(r"\\?\") {
        Some(rest) => rest.strip_prefix(r"UNC\").map_or_else(|| rest.into(), |share| format!(r"\\{share}")),
        None => text.into(),
    };
    Ok(if cfg!(windows) { text.replace('\\', "/") } else { text })
}

/// JavaScript counts an emoji as two characters.
pub fn name(root: &str) -> String {
    let dashes = |c: char| "-".repeat(c.len_utf16());
    root.nfc().map(|c| if c.is_ascii_alphanumeric() { c.to_string() } else { dashes(c) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude 2.1.348 made these folders.
    #[test]
    fn a_root_has_the_folder_that_claude_uses() {
        assert_eq!(name("/lab/prüf2 🧭 ş.x"), "-lab-pr-f2------x");
        assert_eq!(name("/lab/de\u{301}"), "-lab-d-");
    }

    #[test]
    fn claude_writes_into_the_project_and_a_foreign_place_stays() {
        let dir = env::temp_dir().canonicalize().unwrap().join(format!("sw8-link-{}", Uuid::new_v4()));
        let (store, id) = (Store(dir.join("data")), Uuid::new_v4());
        let folder = dir.join("claude/projects/root");
        store.link(&folder, id).unwrap();
        fs::write(folder.join(format!("{id}.jsonl")), "{}\n").unwrap();
        assert!(store.has(id).unwrap() && store.owns(&folder, id));
        store.link(&folder, id).unwrap();

        // The user's own conversations stay, and this one comes into the project.
        let shared = dir.join("claude/projects/shared");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("theirs.jsonl"), "theirs").unwrap();
        let other = Uuid::new_v4();
        store.link(&shared, other).unwrap();
        fs::write(shared.join(format!("{other}.jsonl")), "{}\n").unwrap();
        assert!(store.has(other).unwrap() && store.owns(&shared, other));
        assert!(fs::symlink_metadata(shared.join("theirs.jsonl")).unwrap().is_file());

        let foreign = dir.join("claude/projects/other");
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join(format!("{id}.jsonl")), "theirs").unwrap();
        assert!(store.link(&foreign, id).is_err() && !store.owns(&foreign, id));
        assert_eq!(fs::read_to_string(foreign.join(format!("{id}.jsonl"))).unwrap(), "theirs");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_path_is_the_one_that_claude_knows() {
        let path = |text: &str| plain(Path::new(text)).unwrap();
        if cfg!(windows) {
            assert_eq!(path(r"\\?\D:\Projects\shop"), "D:/Projects/shop");
            assert_eq!(path(r"\\?\UNC\server\share\shop"), "//server/share/shop");
        } else {
            assert_eq!(path("/Users/a/shop"), "/Users/a/shop");
        }
    }
}
