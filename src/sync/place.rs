//! Where the paths that someone types lead, on the computer that has them.
//!
//! The rest of the engine only takes absolute folders without links, and plain
//! names inside them. That suits a file browser, but not a command line.
use super::scan;
use super::{Outcome, Request, Scope};
use crate::Skipped;
use rustix::fs::{renameat_with, RenameFlags, CWD};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirEntryExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Purpose {
    /// For a copy. The name of a single item, which can get a new name.
    Copy(Option<OsString>),
    Sync,
    /// Like `Sync`, without making a folder that does not exist yet.
    Preview,
}

/// A folder to write to, and a new name for a single item.
#[derive(Debug, Eq, PartialEq)]
pub struct Place {
    pub folder: PathBuf,
    pub rename: Option<OsString>,
}

/// What to find out, on the computer that has the paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Question {
    Items(Vec<PathBuf>),
    Folder(PathBuf),
    Destination(PathBuf, Purpose),
}

impl Question {
    pub(crate) fn answer(self, held: &mut Vec<TempDir>) -> io::Result<Vec<PathBuf>> {
        match self {
            Self::Items(typed) => items(&typed),
            Self::Folder(typed) => Ok(vec![folder(&typed)?]),
            Self::Destination(typed, purpose) => {
                let place = destination(&typed, purpose, held)?;
                let rename = place.rename.map(PathBuf::from);
                Ok(std::iter::once(place.folder).chain(rename).collect())
            }
        }
    }

    /// The number and paths that stand for a question between computers.
    pub(super) fn parts(&self) -> (u8, Vec<PathBuf>) {
        match self {
            Self::Items(typed) => (0, typed.clone()),
            Self::Folder(typed) => (1, vec![typed.clone()]),
            Self::Destination(typed, purpose) => {
                let (kind, only) = match purpose {
                    Purpose::Copy(only) => (2, only.as_ref().map(PathBuf::from)),
                    Purpose::Sync => (3, None),
                    Purpose::Preview => (4, None),
                };
                let typed = std::iter::once(typed.clone());
                (kind, typed.chain(only).collect())
            }
        }
    }

    pub(super) fn from_parts(kind: u8, paths: Vec<PathBuf>) -> Option<Self> {
        if kind == 0 {
            return Some(Self::Items(paths));
        }
        let mut paths = paths.into_iter();
        let (typed, only) = (paths.next()?, paths.next());
        let purpose = match kind {
            1 => return Some(Self::Folder(typed)),
            2 => Purpose::Copy(only.map(PathBuf::into_os_string)),
            3 => Purpose::Sync,
            4 => Purpose::Preview,
            _ => return None,
        };
        Some(Self::Destination(typed, purpose))
    }
}

fn about<T>(path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|e| {
        let why = match e.kind() {
            io::ErrorKind::NotFound => "no such file or folder".into(),
            io::ErrorKind::PermissionDenied => "permission denied".into(),
            _ => e.to_string(),
        };
        io::Error::new(e.kind(), format!("{}: {why}", path.display()))
    })
}

fn refuse<T>(path: &Path, why: &str) -> io::Result<T> {
    about(path, Err(io::Error::other(why)))
}

fn is_folder(path: &Path) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(found) => Ok(found.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => about(path, Err(e)),
    }
}

/// `folder/` and `folder/.` mean the folder, even through a link.
fn names_a_folder(path: &Path) -> bool {
    let bytes = path.as_os_str().as_bytes();
    bytes.ends_with(b"/") || bytes.ends_with(b"/.") || path.file_name().is_none()
}

fn real(path: &Path) -> io::Result<PathBuf> {
    about(path, fs::canonicalize(path))
}

fn real_parent(path: &Path) -> io::Result<PathBuf> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => real(parent),
        _ => real(Path::new(".")),
    }
}

/// The names in the folders seen so far. With many items from one folder, this
/// saves reading it again for each of them.
type Listed = HashMap<PathBuf, HashSet<OsString>>;

fn items(typed: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let mut listed = (typed.len() > 1).then(Listed::new);
    typed
        .iter()
        .map(|path| item(path, listed.as_mut()))
        .collect()
}

/// An existing item, with its folder spelled out. A link stays a link.
fn item(typed: &Path, listed: Option<&mut Listed>) -> io::Result<PathBuf> {
    if names_a_folder(typed) {
        let path = real(typed)?;
        if path.file_name().is_none() {
            return refuse(typed, "choose items inside it, or use whisk sync");
        }
        return if path.is_dir() {
            Ok(path)
        } else {
            refuse(typed, "not a folder")
        };
    }
    let name = typed.file_name().unwrap_or_default();
    let found = about(typed, fs::symlink_metadata(typed))?;
    let folder = real_parent(typed)?;
    if let Some(listed) = listed {
        let names = listed.entry(folder.clone()).or_insert_with(|| {
            let entries = fs::read_dir(&folder).into_iter().flatten().flatten();
            entries.map(|entry| entry.file_name()).collect()
        });
        if names.contains(name) {
            return Ok(folder.join(name));
        }
    }
    // Many disks also find a name by another spelling. Use its own.
    let mut own = None;
    for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
        if entry.file_name() == name {
            own = None;
            break;
        }
        if entry.ino() == std::os::unix::fs::MetadataExt::ino(&found) {
            let other = entry.file_name();
            let fold = |s: &OsStr| s.to_string_lossy().to_lowercase();
            // Another hard link to the same file is no other spelling.
            if own.is_none() || fold(&other) == fold(name) {
                own = Some(other);
            }
        }
    }
    Ok(folder.join(own.as_deref().unwrap_or(name)))
}

/// An existing folder to sync from.
fn folder(typed: &Path) -> io::Result<PathBuf> {
    let path = real(typed)?;
    if path.is_dir() {
        Ok(path)
    } else {
        refuse(typed, "not a folder")
    }
}

/// Where a copy or a sync goes. A missing folder is made if the one around it
/// exists. `held` keeps the stand-in for a preview until the job is over.
fn destination(typed: &Path, purpose: Purpose, held: &mut Vec<TempDir>) -> io::Result<Place> {
    let place = |folder| Place {
        folder,
        rename: None,
    };
    if is_folder(typed)? {
        return Ok(place(real(typed)?));
    }
    if fs::symlink_metadata(typed).is_ok() {
        return refuse(typed, "already exists, and is not a folder");
    }
    let parent = real_parent(typed)?;
    let Some(name) = typed.file_name() else {
        return about(typed, Err(io::ErrorKind::NotFound.into()));
    };
    scan::check_name(name)?;
    match purpose {
        Purpose::Preview => {
            let empty = tempfile::tempdir()?;
            let folder = empty.path().canonicalize()?;
            held.push(empty);
            Ok(place(folder))
        }
        Purpose::Copy(Some(only)) if !names_a_folder(typed) => Ok(Place {
            folder: parent,
            rename: (only != name).then(|| name.to_owned()),
        }),
        _ => {
            let path = parent.join(name);
            about(typed, fs::create_dir(&path))?;
            Ok(place(path))
        }
    }
}

/// A copy under a new name. The engine keeps every name as it is, so the item
/// first arrives in a private folder beside its final place.
pub(super) struct Renamed {
    folder: TempDir,
    from: PathBuf,
    to: PathBuf,
    name: OsString,
}

impl Renamed {
    /// What the engine has to do first, if this request has a new name.
    pub(super) fn begin(request: &Request) -> io::Result<Option<(Request, Self)>> {
        let Some(name) = &request.rename else {
            return Ok(None);
        };
        let only = match &request.scope {
            Scope::Selected(names) if names.len() == 1 => &names[0],
            _ => return Err(io::Error::other("only a single item can get a new name")),
        };
        scan::check_name(name)?;
        let to = request.destination.join(name);
        if fs::symlink_metadata(&to).is_ok() {
            return refuse(&to, "already exists");
        }
        let folder = tempfile::Builder::new()
            .prefix(".whisk-copy-")
            .tempdir_in(&request.destination)?;
        let inner = Request {
            destination: folder.path().to_owned(),
            rename: None,
            ..request.clone()
        };
        let renamed = Self {
            from: folder.path().join(only),
            folder,
            to,
            name: name.clone(),
        };
        Ok(Some((inner, renamed)))
    }

    /// Give the item its name. After an error, that keeps what did arrive, as
    /// it does for any other copy.
    pub(super) fn finish(self, result: io::Result<Outcome>) -> io::Result<Outcome> {
        let moved = match fs::symlink_metadata(&self.from) {
            Err(_) => Ok(()),
            Ok(_) => renameat_with(CWD, &self.from, CWD, &self.to, RenameFlags::NOREPLACE),
        };
        let mut outcome = result?;
        match moved {
            Err(rustix::io::Errno::EXIST) => {
                outcome = Outcome::default();
                outcome.skipped.push(Skipped {
                    path: self.name.into(),
                    kind: Skipped::EXISTS,
                });
            }
            moved => moved?,
        }
        self.folder.close()?;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn typed_paths_lead_to_real_folders_and_own_names() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        fs::create_dir(base.join("Photos"))?;
        fs::write(base.join("Photos/a"), b"a")?;
        symlink("Photos", base.join("link"))?;
        let photos = base.join("Photos");
        for typed in ["Photos", "Photos/", "Photos/.", "link/", "link/../Photos"] {
            assert_eq!(item(&base.join(typed), None)?, photos, "{typed}");
        }
        assert_eq!(item(&base.join("link"), None)?, base.join("link"));
        assert_eq!(item(&base.join("link/a"), None)?, photos.join("a"));
        assert_eq!(folder(&base.join("link"))?, photos);
        for typed in ["none", "none/a", "Photos/a/", "Photos/b"] {
            assert!(item(&base.join(typed), None).is_err(), "{typed}");
        }
        assert!(item(Path::new("/"), None).is_err());
        assert!(folder(&base.join("Photos/a")).is_err());
        if base.join("photos").exists() {
            assert_eq!(item(&base.join("photos"), None)?, photos);
        }
        Ok(())
    }

    #[test]
    fn many_items_are_found_as_one_would_be() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        for name in ["Alpha", "beta"] {
            fs::write(base.join(name), b"")?;
        }
        let typed = |names: &[&str]| names.iter().map(|n| base.join(n)).collect::<Vec<_>>();
        let found = typed(&["Alpha", "beta"]);
        assert_eq!(items(&found)?, found);
        assert!(items(&typed(&["Alpha", "none"])).is_err());
        if base.join("alpha").exists() {
            assert_eq!(items(&typed(&["alpha", "BETA"]))?, found);
        }
        Ok(())
    }

    #[test]
    fn a_destination_is_a_folder_or_a_new_name() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        fs::create_dir(base.join("old"))?;
        fs::write(base.join("file"), b"")?;
        symlink("nowhere", base.join("dangling"))?;
        let mut held = Vec::new();
        let mut at = |typed: &str, purpose| {
            let place = destination(&base.join(typed), purpose, &mut held)?;
            Ok::<_, io::Error>((place.folder, place.rename))
        };
        let one = || Purpose::Copy(Some("a".into()));
        let several = || Purpose::Copy(None);
        for purpose in [one(), several(), Purpose::Sync, Purpose::Preview] {
            assert_eq!(at("old", purpose.clone())?, (base.join("old"), None));
            for taken in ["file", "dangling", "no/such"] {
                assert!(at(taken, purpose.clone()).is_err(), "{taken} {purpose:?}");
            }
        }
        assert_eq!(at("b", one())?, (base.clone(), Some("b".into())));
        assert_eq!(at("a", one())?, (base.clone(), None));
        assert!(!base.join("a").exists() && !base.join("b").exists());
        for (name, purpose) in [("c/", one()), ("d", several()), ("e", Purpose::Sync)] {
            assert_eq!(at(name, purpose)?, (base.join(name), None));
            assert!(base.join(name).is_dir());
        }
        let (stand_in, _) = at("f", Purpose::Preview)?;
        assert!(stand_in.is_dir() && !base.join("f").exists());
        Ok(())
    }
}
