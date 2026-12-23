//! List one folder on another computer, or fetch one of its files to preview,
//! over a login that the caller already has. A preview carries only the data:
//! the other computer chooses no permissions, access rules, or attributes.
use super::*;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::io::Read;
use std::os::unix::fs::{FileExt, MetadataExt};

/// A larger preview needs the person's agreement.
const CONSENT: u64 = 25_000_000;
const CHUNK: usize = 256 * 1024;
const BATCH: usize = 128;

#[derive(Debug)]
pub struct BrowseItem {
    pub name: OsString,
    pub directory: bool,
    pub symlink: bool,
    pub size: u64,
    pub mtime: (i64, i64),
    /// Only a regular file can be requested for preview.
    pub version: Option<String>,
}

/// The file to preview, as it was listed.
pub struct PreviewRequest<'a> {
    pub name: &'a OsStr,
    pub version: &'a str,
    pub size: u64,
    pub allow_large: bool,
}

impl PreviewRequest<'_> {
    fn check(&self) -> io::Result<()> {
        scan::check_name(self.name)?;
        if self.version.is_empty() || self.version.len() > 256 || self.size > i64::MAX as u64 {
            return Err(invalid());
        }
        if self.size > CONSENT && !self.allow_large {
            return Err(io::Error::other("preview download requires confirmation"));
        }
        Ok(())
    }
}

fn directory(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .as_os_str()
            .as_bytes()
            .split(|&b| b == b'/')
            .any(|part| matches!(part, b"." | b"..") || part.contains(&0))
    {
        return Err(invalid());
    }
    Ok(())
}

/// Names a file as it was listed. Only the folder's identity takes part, so a
/// change to another file in it does not matter. The change time catches an
/// edit that puts the old date back.
fn version(root: &Stamp, s: &Stamp) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        root.dev,
        root.ino,
        s.dev,
        s.ino,
        s.links,
        s.size,
        s.mode,
        s.mtime.0,
        s.mtime.1,
        s.ctime.0,
        s.ctime.1
    )
}

impl Endpoint {
    fn browse_connection(&self, dir: &Path, cancel: &Cancellation) -> io::Result<Connection> {
        cancel.check()?;
        directory(dir)?;
        if self.control.is_none() || self.direction != Direction::Pull || self.route != Route::Ssh {
            return Err(io::Error::other(
                "browsing requires a pinned SSH connection",
            ));
        }
        self.connect(cancel)
    }

    /// List one folder. Links are literal entries even when their target is a directory.
    pub fn list(&self, dir: &Path, cancel: &Cancellation) -> io::Result<Vec<BrowseItem>> {
        let mut io = self.browse_connection(dir, cancel)?;
        let mut data = vec![u8::from(cfg!(target_endian = "little"))];
        put_path(&mut data, dir)?;
        cancel.check()?;
        send(&mut io, b"BROW", &data)?;
        expect(&mut io, b"ROOT")?;
        let (path, root) = entry(&mut io)?;
        if path.as_os_str() != dir.as_os_str() || root.kind != Kind::Dir {
            return Err(invalid());
        }
        let mut items: Vec<BrowseItem> = Vec::new();
        loop {
            cancel.check()?;
            match &tag(&mut io)? {
                b"ROWS" => {
                    let count = wire::read::<1>(&mut io)?[0] as usize;
                    if !(1..=BATCH).contains(&count) {
                        return Err(invalid());
                    }
                    for _ in 0..count {
                        let (path, stamp) = entry(&mut io)?;
                        let name = path.into_os_string();
                        scan::check_name(&name)?;
                        if stamp.dev != root.dev
                            || items.last().is_some_and(|last| last.name >= name)
                        {
                            return Err(invalid());
                        }
                        items.push(BrowseItem {
                            name,
                            directory: stamp.kind == Kind::Dir,
                            symlink: stamp.kind == Kind::Link,
                            size: stamp.size,
                            mtime: stamp.mtime,
                            version: (stamp.kind == Kind::File).then(|| version(&root, &stamp)),
                        });
                    }
                }
                b"LAST" if number(&mut io)? == items.len() as u64 => break,
                _ => return Err(invalid()),
            }
        }
        io.finish()?;
        cancel.check()?;
        Ok(items)
    }

    /// Download one previously listed file into a caller-owned private folder.
    /// The caller removes the folder when Quick Look closes.
    pub fn preview(
        &self,
        dir: &Path,
        req: PreviewRequest<'_>,
        output: &Path,
        cancel: &Cancellation,
    ) -> io::Result<()> {
        req.check()?;
        directory(output)?;
        #[cfg(target_os = "macos")]
        let _policy = scan::inhibit_hydration()?;
        let dst = Root::open(output)?;
        // SAFETY: geteuid has no preconditions.
        if dst.initial.mode != 0o700 || dst.fd.metadata()?.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other("preview folder must be private"));
        }
        let mut io = self.browse_connection(dir, cancel)?;
        let mut data = Vec::new();
        put_path(&mut data, dir)?;
        wire::path(&mut data, req.name)?;
        wire::path(&mut data, req.version.as_ref())?;
        data.extend_from_slice(&req.size.to_be_bytes());
        data.push(req.allow_large.into());
        cancel.check()?;
        send(&mut io, b"LOOK", &data)?;
        expect(&mut io, b"SIZE")?;
        if number(&mut io)? != req.size {
            return Err(invalid());
        }
        save(&dst, &req, cancel, |file| {
            receive(&mut io, file, req.size, cancel)?;
            io.finish()
        })
    }
}

fn save(
    dst: &Root,
    req: &PreviewRequest<'_>,
    cancel: &Cancellation,
    download: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    cancel.check()?;
    dst.check_identity()?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = File::from(fs::openat(&dst.fd, req.name, flags, Mode::RUSR)?);
    let id = file.metadata()?;
    let result = (|| {
        download(&file)?;
        cancel.check()?;
        dst.check_identity()?;
        let live = scan::lookup(&dst.fd, req.name)?;
        if live.mode != 0o400 || live.links != 1 || live.size != req.size {
            return Err(invalid());
        }
        scan::check_unchanged(&dst.fd, req.name, &file, &live)
    })();
    if result.is_err()
        && scan::lookup(&dst.fd, req.name).is_ok_and(|s| (s.dev, s.ino) == (id.dev(), id.ino()))
    {
        fs::unlinkat(&dst.fd, req.name, AtFlags::empty())?;
    }
    result
}

fn receive(io: &mut impl Read, file: &File, size: u64, cancel: &Cancellation) -> io::Result<()> {
    let mut buf = vec![0; CHUNK];
    let mut pos = 0;
    loop {
        cancel.check()?;
        match &tag(io)? {
            b"SPAN" => {
                let start = number(io)?;
                let end = number(io)?;
                if start < pos || start >= end || end > size {
                    return Err(invalid());
                }
                pos = start;
                while pos < end {
                    let n = (end - pos).min(CHUNK as u64) as usize;
                    io.read_exact(&mut buf[..n])?;
                    cancel.check()?;
                    file.write_all_at(&buf[..n], pos)?;
                    pos += n as u64;
                }
            }
            b"OKAY" => {
                cancel.check()?;
                return file.set_len(size);
            }
            _ => return Err(invalid()),
        }
    }
}

pub(super) fn serve(
    io: &mut Connection,
    command: &[u8; 4],
    cancel: &Cancellation,
) -> io::Result<()> {
    if command == b"BROW" && flag(io)? != cfg!(target_endian = "little") {
        return Err(invalid());
    }
    let dir = path(io)?;
    directory(&dir)?;
    let root = Root::open(&dir)?;
    if command == b"BROW" {
        let top = Path::new("");
        let listing = root.list_now(top, &root.initial, cancel, &tempfile::tempfile)?;
        let mut data = Vec::new();
        put_entry(&mut data, &dir, &root.initial)?;
        send(io, b"ROOT", &data)?;
        let count = listing.entries.len() as u64;
        listing.entries.chunks(BATCH, |chunk| {
            cancel.check()?;
            data.clear();
            data.push(chunk.len() as u8);
            for (name, stamp) in chunk {
                put_entry(&mut data, Path::new(name), stamp)?;
            }
            send(io, b"ROWS", &data)
        })?;
        root.check_identity()?;
        return send(io, b"LAST", &count.to_be_bytes());
    }
    let name = wire::get_path(io)?;
    let expected = wire::get_path(io)?;
    let request = PreviewRequest {
        name: name.as_os_str(),
        version: expected.to_str().ok_or_else(invalid)?,
        size: number(io)?,
        allow_large: flag(io)?,
    };
    transmit(io, &root, request, cancel)
}

fn transmit(
    io: &mut impl Write,
    root: &Root,
    req: PreviewRequest<'_>,
    cancel: &Cancellation,
) -> io::Result<()> {
    req.check()?;
    let stamp = scan::lookup(&root.fd, req.name)?;
    if stamp.kind != Kind::File
        || stamp.dev != root.initial.dev
        || stamp.size != req.size
        || version(&root.initial, &stamp) != req.version
    {
        return Err(io::Error::other(
            "file changed or is not a regular file; refresh the folder",
        ));
    }
    let file = scan::open_regular(&root.fd, req.name, &stamp)?;
    root.check_identity()?;
    send(io, b"SIZE", &stamp.size.to_be_bytes())?;
    let mut buf = vec![0; CHUNK];
    let holes = files::sparse(&file, stamp.size)?;
    let mut at = 0;
    while at < stamp.size {
        let range = files::data_range(&file, at, stamp.size, holes);
        at = range.end;
        if range.is_empty() {
            break;
        }
        io.write_all(b"SPAN")?;
        io.write_all(&range.start.to_be_bytes())?;
        io.write_all(&range.end.to_be_bytes())?;
        let mut pos = range.start;
        while pos < range.end {
            cancel.check()?;
            let n = (range.end - pos).min(CHUNK as u64) as usize;
            file.read_exact_at(&mut buf[..n], pos)?;
            io.write_all(&buf[..n])?;
            pos += n as u64;
        }
    }
    scan::check_unchanged(&root.fd, req.name, &file, &stamp)?;
    root.check_identity()?;
    cancel.check()?;
    send(io, b"OKAY", &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_stalled_browse_bootstrap() -> io::Result<()> {
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        // Accept the mux client but withhold the master's greeting.
        let tmp = tempfile::tempdir_in("/tmp")?;
        let control = tmp.path().join("master");
        let listener = UnixListener::bind(&control)?;
        listener.set_nonblocking(true)?;
        let endpoint = Endpoint {
            direction: Direction::Pull,
            host: "127.0.0.1".into(),
            control: Some(control),
            route: Route::Ssh,
            helper: "/unused".into(),
        };
        let cancel = Cancellation::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| tx.send(endpoint.list(Path::new("/"), &cancel)).unwrap());
            let start = Instant::now();
            let _master = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed() < Duration::from_secs(3));
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => return Err(e),
                }
            };
            cancel.cancel();
            let error = rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            Ok(())
        })
    }

    #[test]
    fn rejects_unpinned_traversal_and_unconfirmed_downloads() {
        let endpoint = Endpoint {
            direction: Direction::Pull,
            host: "127.0.0.1".into(),
            control: None,
            route: Route::Ssh,
            helper: "/unused".into(),
        };
        assert!(endpoint
            .list(Path::new("/"), &Cancellation::default())
            .is_err());
        for dir in ["", "relative", "/one/../two", "/./dir"] {
            assert!(directory(Path::new(dir)).is_err());
        }
        let mut request = PreviewRequest {
            name: OsStr::new("valid"),
            version: "listed",
            size: CONSENT,
            allow_large: false,
        };
        assert!(request.check().is_ok());
        request.size += 1;
        assert!(request.check().is_err());
        request.allow_large = true;
        assert!(request.check().is_ok());
        for name in ["", ".", "..", "/file", "sub/file", "file/..namedfork/rsrc"] {
            request.name = OsStr::new(name);
            assert!(request.check().is_err());
        }
    }

    #[test]
    fn preview_spans_must_be_ordered_bounded_and_acknowledged() -> io::Result<()> {
        let span = |start: u64, end: u64| {
            [
                b"SPAN".as_slice(),
                &start.to_be_bytes(),
                &end.to_be_bytes(),
                b"x",
            ]
            .concat()
        };
        for bytes in [
            span(0, 1),
            span(1, 1),
            span(0, 5),
            [span(0, 1), span(0, 1), b"OKAY".to_vec()].concat(),
            [span(0, 1), b"FAIL\0\0\0\0".to_vec()].concat(),
        ] {
            let file = tempfile::tempfile()?;
            assert!(receive(&mut bytes.as_slice(), &file, 4, &Cancellation::default()).is_err());
            assert!(file.metadata()?.len() <= 1);
        }
        Ok(())
    }

    #[test]
    fn failed_preview_removes_only_its_own_file() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let dst = Root::open(&tmp.path().canonicalize()?)?;
        let req = PreviewRequest {
            name: OsStr::new("preview"),
            version: "listed",
            size: 8,
            allow_large: false,
        };
        let path = tmp.path().join(req.name);
        let cancel = Cancellation::default();
        let result = save(&dst, &req, &cancel, |file| {
            file.write_all_at(b"partial", 0)?;
            cancel.cancel();
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!path.try_exists()?);
        let cancel = Cancellation::default();
        let result = save(&dst, &req, &cancel, |file| {
            file.write_all_at(b"original", 0)?;
            std::fs::remove_file(&path)?;
            std::fs::write(&path, b"incoming")
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(path)?, b"incoming");
        Ok(())
    }

    #[test]
    fn source_edit_during_preview_withholds_ack() -> io::Result<()> {
        struct Edit<'a> {
            source: &'a File,
            sent: Vec<u8>,
        }
        impl Write for Edit<'_> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.sent.extend_from_slice(buf);
                if buf == b"original" {
                    self.source.set_len(1)?;
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let tmp = tempfile::tempdir()?;
        let name = OsStr::new("file");
        let file = File::create(tmp.path().join(name))?;
        file.write_all_at(b"original", 0)?;
        file.sync_all()?;
        let root = Root::open(&tmp.path().canonicalize()?)?;
        let stamp = scan::lookup(&root.fd, name)?;
        let req = PreviewRequest {
            name,
            version: &version(&root.initial, &stamp),
            size: stamp.size,
            allow_large: false,
        };
        let mut out = Edit {
            source: &file,
            sent: Vec::new(),
        };
        assert!(transmit(&mut out, &root, req, &Cancellation::default()).is_err());
        assert!(out.sent.ends_with(b"original"));
        Ok(())
    }
}
