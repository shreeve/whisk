//! Operations on reviewed occupied names. An identity check and a rename
//! cannot be one syscall: require a quiet destination and check both sides.
use super::remote::Source;
use super::scan::{self, Kind, Root, Stamp};
use super::tree::Tree;
use super::{journal, stage, Action, Record};
use filetime::{set_file_handle_times, FileTime};
use rustix::fs::{self, renameat_with, RenameFlags};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{File, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn stale(path: &Path) -> io::Error {
    io::Error::other(format!("reviewed destination changed: {path:?}"))
}

pub(super) fn validate(item: &Record) -> io::Result<()> {
    let d = item
        .destination
        .as_ref()
        .ok_or_else(|| stale(&item.row.path))?;
    let group = d.kind == Kind::File
        && d.links > 1
        && matches!(item.row.action, Action::Replace | Action::Metadata)
        && item.source.as_ref().is_some_and(|s| s.can_pair_file(d));
    if d.privileged_mode()
        || item.source.as_ref().is_some_and(Stamp::privileged_mode)
        || (d.kind != Kind::Dir && d.links != 1 && !group)
        || d.kind.skipped().is_some()
    {
        return Err(stale(&item.row.path));
    }
    match (item.row.action, &item.source) {
        (Action::Delete, None) => Ok(()),
        (Action::Metadata, Some(s)) if s.kind == d.kind => Ok(()),
        (Action::Replace, Some(s))
            if matches!(s.kind, Kind::File | Kind::Link) && d.kind != Kind::Dir =>
        {
            Ok(())
        }
        _ => Err(stale(&item.row.path)),
    }
}

pub(super) fn in_place(item: &Record) -> bool {
    item.row.action == Action::Metadata
        && item.source.as_ref().is_some_and(|s| s.kind != Kind::Link)
}

pub(super) fn swaps(item: &Record) -> bool {
    item.row.action == Action::Replace || (item.row.action == Action::Metadata && !in_place(item))
}

pub(super) fn private_slot(item: &Record) -> bool {
    item.row.action == Action::Add || swaps(item)
}

#[derive(Default)]
pub(super) struct Targets {
    pub(super) output: Tree,
    pub(super) anchors: usize,
    new_dirs: HashSet<PathBuf>,
    absent_dirs: HashSet<PathBuf>,
}

// Only use across a read-only pass. Each pass must drain its own evidence
// before it succeeds. Publication uses a fresh synchronous check per name.
#[derive(Default)]
pub(super) struct Absences {
    paths: Vec<PathBuf>,
    bytes: usize,
}

impl Absences {
    pub(super) fn finish(&mut self, source: &Source) -> io::Result<()> {
        if !self.paths.is_empty() {
            source.absent(&self.paths)?;
            self.paths.clear();
            self.bytes = 0;
        }
        Ok(())
    }

    fn push(&mut self, source: &Source, path: &Path) -> io::Result<()> {
        let bytes = path.as_os_str().len() + 4;
        if self.paths.len() == 128 || self.bytes + bytes > 32_768 {
            self.finish(source)?;
        }
        self.paths.push(path.to_owned());
        self.bytes += bytes;
        Ok(())
    }
}

impl Targets {
    pub(super) fn remember(&mut self, item: &Record) -> io::Result<()> {
        let path = &item.row.path;
        if item
            .destination
            .as_ref()
            .is_some_and(|d| d.kind == Kind::Dir)
        {
            self.output
                .remember(path, item.destination.as_ref().unwrap())?;
            self.anchors += 1;
            if item.source.is_none() {
                self.absent_dirs.insert(path.clone());
            }
        } else if item.source.as_ref().is_some_and(|s| s.kind == Kind::Dir)
            && item.row.action == Action::Add
        {
            self.new_dirs.insert(path.clone());
        }
        Ok(())
    }

    pub(super) fn check(&self, dst: &Root, item: &Record) -> io::Result<()> {
        let path = &item.row.path;
        if self.new_dirs.contains(path.parent().unwrap()) {
            return if item.row.action == Action::Add {
                Ok(())
            } else {
                Err(stale(path))
            };
        }
        let parent = self.output.parent(dst, path)?;
        let name = path.file_name().unwrap();
        if item.row.action == Action::Add {
            journal::absent(&parent, name)
        } else if Some(&scan::lookup(&parent, name)?) == item.destination.as_ref() {
            Ok(())
        } else {
            Err(stale(path))
        }
    }

    // For a destination-only subtree prove absence at its first missing
    // source component. A lost source parent is never deletion consent.
    pub(super) fn check_extra(
        &self,
        src: &Source,
        inputs: &Tree,
        path: &Path,
        batch: Option<&mut Absences>,
    ) -> io::Result<()> {
        let mut absent = path;
        while let Some(parent) = absent.parent() {
            if !self.absent_dirs.contains(parent) {
                break;
            }
            absent = parent;
        }
        if src.is_remote() {
            return match batch {
                Some(checks) => checks.push(src, absent),
                None => src.absent(&[absent.to_owned()]),
            };
        }
        let parent = inputs.parent(src.local()?, absent)?;
        journal::absent(&parent, absent.file_name().unwrap())
    }
}

fn same_dir(a: &Stamp, b: &Stamp) -> bool {
    a.kind == Kind::Dir && b.kind == Kind::Dir && (a.dev, a.ino, a.mode) == (b.dev, b.ino, b.mode)
}

fn require_empty(parent: &File, name: &OsStr, dir: &Stamp) -> io::Result<()> {
    let fd = scan::open_directory(parent, name, (dir.dev, dir.ino))?;
    for entry in fs::Dir::read_from(&fd)? {
        if !matches!(entry?.file_name().to_bytes(), b"." | b"..") {
            return Err(io::Error::other(
                "reviewed directory has unexpected children",
            ));
        }
    }
    Ok(())
}

/// Return the checked, displaced object; retain it privately until all
/// publication and verification checks pass. Never unlink a live target.
pub(super) fn displace(
    parent: &File,
    name: &OsStr,
    original: &Stamp,
    dir: &File,
    slot: &str,
    delete: bool,
    cancel: &super::Cancellation,
) -> io::Result<Stamp> {
    let current = scan::lookup(parent, name)?;
    if current != *original && !(delete && same_dir(&current, original)) {
        return Err(stale(Path::new(name)));
    }
    if delete {
        if current.kind == Kind::Dir {
            require_empty(parent, name, &current)?;
        }
        cancel.check()?;
        renameat_with(parent, name, dir, slot, RenameFlags::NOREPLACE)?;
    } else {
        cancel.check()?;
        renameat_with(dir, slot, parent, name, RenameFlags::EXCHANGE)?;
    }
    let old = scan::lookup(dir, OsStr::new(slot))?;
    if old
        != (Stamp {
            ctime: old.ctime,
            ..current
        })
    {
        return Err(io::Error::other(
            "unexpected displaced object; preserve the private journal",
        ));
    }
    if old.kind == Kind::Dir {
        require_empty(dir, OsStr::new(slot), &old)?;
    }
    Ok(old)
}

pub(super) fn metadata(
    input: Option<&File>,
    output: &File,
    name: &OsStr,
    src: &Stamp,
    original: &Stamp,
    receive: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<Stamp> {
    let before = scan::lookup(output, name)?;
    let destination = match src.kind {
        Kind::File => scan::open_regular(output, name, original)?,
        Kind::Dir if same_dir(&before, original) => {
            scan::open_directory(output, name, (original.dev, original.ino))?
        }
        _ => return Err(stale(Path::new(name))),
    };
    if src.kind == Kind::Dir && src.mode & 0o500 != 0o500 {
        return Err(io::Error::other("directory must remain searchable"));
    }
    // Only change metadata on the descriptor whose identity was checked.
    if let Some(input) = input {
        let source = if src.kind == Kind::File {
            scan::open_regular(input, name, src)?
        } else {
            scan::open_directory(input, name, (src.dev, src.ino))?
        };
        stage::metadata::apply_reviewed(&source, &destination, original.links)?;
        if src.kind == Kind::File {
            scan::check_regular(input, name, &source, src)?;
        }
    } else {
        receive(&destination)?;
    }
    if before.mode != src.mode {
        destination.set_permissions(Permissions::from_mode(src.mode))?;
    }
    let (sec, ns) = src.mtime;
    set_file_handle_times(
        &destination,
        None,
        Some(FileTime::from_unix_time(sec, ns as u32)),
    )?;
    let live = scan::lookup(output, name)?;
    if live
        != (Stamp {
            mode: src.mode,
            mtime: src.mtime,
            ctime: live.ctime,
            ..before
        })
        || !input
            .map(|dir| scan::source_present(dir, name, src))
            .transpose()?
            .unwrap_or(true)
    {
        return Err(stale(Path::new(name)));
    }
    if src.kind == Kind::File {
        scan::check_regular(output, name, &destination, &live)?;
    }
    Ok(live)
}

pub(super) fn discard(dir: &File, slot: &str, expected: &Stamp) -> io::Result<()> {
    stage::remove_slot(dir, OsStr::new(slot), expected)
}
