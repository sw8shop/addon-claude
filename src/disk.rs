//! The addon's files in a project. A project can come from somebody else, and its agent can change the folder
//! at any time, also from a sandbox. So below `.sw8shop` each name is opened on its own, and a link is never
//! followed.

use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use sw8_platform::folder::{Folder, Info, Kind};

/// The project of a path in its `.sw8shop`.
fn project(path: &Path) -> Option<&Path> {
    path.ancestors().find(|above| above.ends_with(".sw8shop"))?.parent()
}

/// Opens a folder, with `make` also a missing one.
fn open(path: &Path, make: bool) -> io::Result<Folder> {
    let Some(root) = project(path) else {
        if make {
            fs::create_dir_all(path)?;
        }
        return Folder::open(path);
    };
    let mut folder = Folder::open(root)?;
    for name in path.strip_prefix(root).unwrap_or(path) {
        let name = name.to_string_lossy();
        folder = if make { child(&folder, &name)? } else { folder.folder(&name)? };
    }
    Ok(folder)
}

/// The folder, made if it is missing.
pub fn folder(path: &Path) -> io::Result<Folder> {
    open(path, true).map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

pub fn child(folder: &Folder, name: &str) -> io::Result<Folder> {
    match folder.make(name) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
        _ => folder.folder(name),
    }
}

/// The folder of a file, and the file's name in it.
fn place(path: &Path, make: bool) -> io::Result<(Folder, String)> {
    let (Some(above), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ErrorKind::InvalidInput.into());
    };
    Ok((open(above, make)?, name.to_string_lossy().into_owned()))
}

/// `None`: nothing is there. Whatever else is no plain file is an error.
pub fn file(path: &Path) -> io::Result<Option<(File, Info)>> {
    match place(path, false).and_then(|(folder, name)| folder.file(&name)) {
        Ok((file, info)) if info.kind == Kind::File => Ok(Some((file, info))),
        Ok(_) => Err(io::Error::other(format!("{} is not a file", path.display()))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io::Error::new(error.kind(), format!("{}: {error}", path.display()))),
    }
}

pub fn text(path: &Path) -> io::Result<Option<String>> {
    let Some((mut file, _)) = file(path)? else { return Ok(None) };
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Some(text))
}

/// Fails if the name has something already.
pub fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (folder, name) = place(path, true)?;
    folder.create(&name, None)?.write_all(bytes)
}

/// Puts a new file in the place of the old one, which can also be a hard link to a file outside.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (folder, name) = place(path, true)?;
    let new = format!("{name}.new");
    match folder.remove(&new) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    folder.create(&new, None)?.write_all(bytes)?;
    folder.rename(&new, &name, true)
}

pub fn remove(path: &Path) -> io::Result<()> {
    match place(path, false).and_then(|(folder, name)| folder.remove(&name)) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The path without links. One in `.sw8shop` stays there, wherever a link in it leads.
pub fn real(path: &Path) -> io::Result<PathBuf> {
    match project(path) {
        Some(root) => Ok(root.canonicalize()?.join(path.strip_prefix(root).unwrap_or(path))),
        None => path.canonicalize(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_link_in_the_project_leads_nowhere() {
        let dir =
            std::env::temp_dir().canonicalize().unwrap().join(format!("sw8-disk-{}", uuid::Uuid::new_v4()));
        let data = dir.join("shop/.sw8shop/data");
        let outside = dir.join("outside");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("a"), "theirs").unwrap();
        symlink(&outside, data.join("folder")).unwrap();
        symlink(outside.join("a"), data.join("a")).unwrap();
        fs::hard_link(outside.join("a"), data.join("hard")).unwrap();

        assert!(folder(&data.join("folder")).is_err() && folder(&data.join("folder/new")).is_err());
        for path in [data.join("folder/a"), data.join("a")] {
            assert!(text(&path).is_err() && create(&path, b"ours").is_err());
            assert!(!real(&path).unwrap().starts_with(&outside));
        }
        assert!(write(&data.join("folder/a"), b"ours").is_err() && remove(&data.join("folder/a")).is_err());
        write(&data.join("a"), b"ours").unwrap();
        write(&data.join("hard"), b"ours").unwrap();
        assert_eq!(text(&data.join("a")).unwrap().as_deref(), Some("ours"));
        assert_eq!(fs::read_to_string(outside.join("a")).unwrap(), "theirs");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
