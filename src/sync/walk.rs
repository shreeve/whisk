//! A single approved, absent tree. Enumerate on the source host, overlapping
//! one bounded page of discovery with the receiver's private writes.
use super::scan::{self, Kind, Root, Siblings, Stamp};
use super::{tree::Tree, Cancellation};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver};
use std::thread::{Builder, JoinHandle};

pub(super) type Page = Vec<(PathBuf, Stamp)>;
pub(super) const PAGE: usize = 128;

// Nothing from this directory has been offered yet. Discard a changed
// inventory and reopen through the checked ancestors exactly once.
fn checked_listing<T>(path: &Path, mut read: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let result = match read() {
        Err(e)
            if e.get_ref()
                .is_some_and(|cause| cause.is::<scan::ListingChanged>()) =>
        {
            read()
        }
        result => result,
    };
    result.map_err(|e| {
        if e.kind() == io::ErrorKind::Interrupted {
            e
        } else {
            io::Error::new(e.kind(), format!("Cannot scan {path:?}: {e}"))
        }
    })
}

pub(super) struct Walk {
    pages: Option<Receiver<Page>>,
    worker: Option<JoinHandle<io::Result<HashSet<PathBuf>>>>,
    // A missing listing cannot certify an empty directory, even if its
    // original inode returns before the receiver validates staged names.
    pub(super) unlisted: HashSet<PathBuf>,
}

impl Walk {
    pub(super) fn start(
        root: &Root,
        first: (PathBuf, Stamp),
        destination: Option<Root>,
        cancel: &Cancellation,
    ) -> io::Result<Self> {
        let root = root.pin()?;
        let cancel = cancel.clone();
        let (send, pages) = sync_channel(1);
        let worker = Builder::new().spawn(move || {
            #[cfg(target_os = "macos")]
            let _policy = scan::inhibit_hydration()?;
            let scratch = || {
                if let Some(dst) = &destination {
                    Root::open(&std::env::temp_dir().canonicalize()?)?.require_outside(dst)?;
                }
                root.scratch()
            };
            let mut pending = vec![first];
            let mut unlisted = HashSet::new();
            let mut parents = Tree::default();
            let mut page = Page::with_capacity(PAGE);
            let mut sent_payload = false;
            let mut has_payload = false;
            let flush = |page: &mut Page| {
                send.send(std::mem::replace(page, Page::with_capacity(PAGE)))
                    .map_err(|_| io::Error::other("copy stopped"))
            };
            while let Some((path, stamp)) = pending.pop() {
                let Some(listing) = checked_listing(&path, || {
                    cancel.check()?;
                    root.check_identity()?;
                    let parent = match parents.parent(&root, &path) {
                        Ok(dir) => dir,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                        Err(e) => return Err(e),
                    };
                    root.list_live(
                        &parent,
                        path.file_name().unwrap(),
                        &stamp,
                        &cancel,
                        &scratch,
                    )
                })?
                else {
                    unlisted.insert(path);
                    continue;
                };
                // This checked listing fixes the set of names. Do not hold a
                // timestamp check across the receiver's writes: a later unlink
                // must be handled by ordinary per-item withdrawal.
                parents.remember(&path, &stamp)?;
                let start = pending.len();
                listing
                    .entries
                    .windows(Siblings::default(), &cancel, &scratch, |rows, _| {
                        for (name, child) in rows {
                            cancel.check()?;
                            let next = path.join(name);
                            if child.kind == Kind::Dir && !child.privileged_mode() {
                                pending.push((next.clone(), child.clone()));
                            }
                            has_payload |=
                                child.kind == Kind::File && child.links == 1 && child.size > 0;
                            page.push((next, child));
                            if page.len() == PAGE {
                                flush(&mut page)?;
                                sent_payload |= has_payload;
                            }
                        }
                        Ok(())
                    })?;
                pending[start..].reverse();
                if !sent_payload && has_payload {
                    flush(&mut page)?;
                    sent_payload = true;
                }
            }
            if !page.is_empty() {
                flush(&mut page)?;
            }
            root.check_identity()?;
            cancel.check()?;
            Ok(unlisted)
        })?;
        Ok(Self {
            pages: Some(pages),
            worker: Some(worker),
            unlisted: HashSet::new(),
        })
    }

    pub(super) fn next(&mut self) -> io::Result<Page> {
        if let Ok(page) = self.pages.as_ref().unwrap().recv() {
            return Ok(page);
        }
        self.unlisted = self
            .worker
            .take()
            .ok_or(io::ErrorKind::UnexpectedEof)?
            .join()
            .map_err(|_| io::Error::other("source walk panicked"))??;
        Ok(Vec::new())
    }
}

impl Drop for Walk {
    fn drop(&mut self) {
        drop(self.pages.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[test]
fn retry_only_an_unoffered_listing_with_stable_identity_and_mode() -> io::Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("branch/leaf");
    fs::create_dir_all(&path)?;
    for case in ["once", "twice", "permissions", "cancel", "unreadable"] {
        let mut calls = 0;
        let result = checked_listing(Path::new("branch/leaf"), || {
            calls += 1;
            let dir = fs::File::open(&path)?;
            let before = scan::metadata(rustix::fs::fstat(&dir)?)?;
            match case {
                "cancel" => return Err(io::ErrorKind::Interrupted.into()),
                "unreadable" => return Err(io::ErrorKind::PermissionDenied.into()),
                "permissions" => {
                    fs::set_permissions(&path, fs::Permissions::from_mode(before.mode ^ 0o020))?
                }
                "once" if calls == 2 => (),
                _ => fs::create_dir(path.join(format!("{case}-{calls}")))?,
            }
            scan::check_dir(&dir, &before)
        });
        assert_eq!(
            calls,
            if matches!(case, "once" | "twice") {
                2
            } else {
                1
            }
        );
        match case {
            "once" => result?,
            "cancel" => assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted),
            _ => assert!(result.unwrap_err().to_string().contains("branch/leaf")),
        }
    }
    Ok(())
}

#[test]
fn first_payload_does_not_wait_for_another_directory_after_a_full_page() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = Root::open(&tmp.path().canonicalize()?)?;
    let code = tmp.path().join("Code");
    std::fs::create_dir(&code)?;
    for i in 0..PAGE {
        let dir = code.join(format!("d{i:03}"));
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("file"), b"payload")?;
    }
    let stamp = scan::lookup(&root.fd, "Code".as_ref())?;
    let mut walk = Walk::start(
        &root,
        ("Code".into(), stamp),
        None,
        &Cancellation::default(),
    )?;
    assert_eq!(walk.next()?.len(), PAGE);
    let first = walk.next()?;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, PathBuf::from("Code/d000/file"));
    assert_eq!(walk.next()?.len(), PAGE - 1);
    assert!(walk.next()?.is_empty());
    Ok(())
}
