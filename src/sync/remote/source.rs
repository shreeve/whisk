//! The folder that a comparison reads from, on this computer or another.
use super::*;
use std::collections::HashSet;

/// The names that take part in a job.
pub(super) struct Included<'a> {
    selected: Option<HashSet<&'a OsStr>>,
    excluded: HashSet<&'a OsStr>,
}

impl<'a> Included<'a> {
    pub(super) fn new(req: &'a Request) -> Self {
        let set = |names: &'a [OsString]| names.iter().map(OsString::as_os_str).collect();
        Self {
            selected: match &req.scope {
                Scope::All => None,
                Scope::Selected(names) => Some(set(names)),
            },
            excluded: set(&req.excluded),
        }
    }

    /// Unselected names at the top stay out of the review.
    pub(super) fn selects(&self, parent: &Path, name: &OsStr) -> bool {
        !parent.as_os_str().is_empty() || self.selected.as_ref().map_or(true, |s| s.contains(name))
    }

    pub(super) fn enters(&self, parent: &Path, name: &OsStr) -> bool {
        self.selects(parent, name) && !self.excluded.contains(name)
    }

    /// Refuse a request for anything outside the job.
    pub(super) fn check(&self, path: &Path) -> io::Result<()> {
        scan::check_path(path)?;
        let top = path.iter().next().ok_or_else(invalid)?;
        if !self.selects(Path::new(""), top) || path.iter().any(|n| self.excluded.contains(n)) {
            return Err(invalid());
        }
        Ok(())
    }
}

/// An ID of this computer since it started. Two ends with the same one run on
/// one computer, so the two folders can overlap, as they can without SSH.
fn boot() -> io::Result<OsString> {
    #[cfg(target_os = "linux")]
    let value = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned();
    #[cfg(target_os = "macos")]
    let value = {
        let mut value = [0u8; 64];
        let mut len = value.len();
        // SAFETY: the name is terminated; sysctl writes at most len bytes.
        if unsafe {
            libc::sysctlbyname(
                b"kern.bootsessionuuid\0".as_ptr().cast(),
                value.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        std::str::from_utf8(&value[..len])
            .map_err(io::Error::other)?
            .trim_end_matches('\0')
            .to_owned()
    };
    if value.len() != 36 {
        return Err(invalid());
    }
    Ok(value.into())
}

#[derive(Debug)]
pub(in crate::sync) enum Source {
    Local(Root),
    Peer {
        channel: Channel,
        stamp: Stamp,
        keeps: Keeps,
        /// The same folder, if the other end runs on this computer.
        here: Option<Root>,
    },
}

/// Introduce the source folder to the receiver.
pub(super) fn offer(io: &mut Connection, root: &Root, req: &Request) -> io::Result<()> {
    let keeps = root.keeps();
    let mut data = vec![keeps.modes.into()];
    data.extend_from_slice(&keeps.tick.to_be_bytes());
    wire::path(&mut data, &boot()?)?;
    put_entry(&mut data, &req.source, &root.initial)?;
    send(io, b"ROOT", &data)
}

impl Source {
    pub(super) fn open(channel: Channel, req: &Request) -> io::Result<Self> {
        let (keeps, local, stamp) = channel.with(|io| {
            expect(io, b"ROOT")?;
            let keeps = Keeps {
                modes: flag(io)?,
                tick: i64::from_be_bytes(wire::read(io)?),
            };
            let local = path(io)?.as_os_str() == boot()?;
            let (path, stamp) = entry(io)?;
            if path.as_os_str() != req.source.as_os_str() || stamp.kind != Kind::Dir {
                return Err(invalid());
            }
            Ok((keeps, local, stamp))
        })?;
        Ok(Self::Peer {
            channel,
            stamp,
            keeps,
            here: local.then(|| Root::open(&req.source)).transpose()?,
        })
    }

    pub(in crate::sync) fn local(&self) -> io::Result<&Root> {
        match self {
            Self::Local(root) => Ok(root),
            _ => Err(invalid()),
        }
    }

    pub(super) fn channel(&self) -> io::Result<&Channel> {
        match self {
            Self::Peer { channel, .. } => Ok(channel),
            _ => Err(invalid()),
        }
    }

    pub(in crate::sync) fn pin(&self) -> io::Result<Self> {
        Ok(match self {
            Self::Local(root) => Self::Local(root.pin()?),
            Self::Peer {
                channel,
                stamp,
                keeps,
                here,
            } => Self::Peer {
                channel: channel.clone(),
                stamp: stamp.clone(),
                keeps: *keeps,
                here: here.as_ref().map(Root::pin).transpose()?,
            },
        })
    }

    pub(in crate::sync) fn initial(&self) -> &Stamp {
        match self {
            Self::Local(root) => &root.initial,
            Self::Peer { stamp, .. } => stamp,
        }
    }

    pub(in crate::sync) fn keeps(&self) -> Keeps {
        match self {
            Self::Local(root) => root.keeps(),
            Self::Peer { keeps, .. } => *keeps,
        }
    }

    pub(in crate::sync) fn check_pair(&self, other: &Root, req: &Request) -> io::Result<()> {
        match self {
            Self::Local(root)
            | Self::Peer {
                here: Some(root), ..
            } => match &req.scope {
                Scope::Selected(names) if req.mode == Mode::Copy => root.check_copy(other, names),
                _ => root.check_pair(other),
            },
            Self::Peer { .. } => Ok(()),
        }
    }

    pub(in crate::sync) fn check_identity(&self) -> io::Result<()> {
        match self {
            Self::Local(root) => root.check_identity(),
            Self::Peer { channel, .. } => channel.with(|io| {
                send(io, b"PING", &[])?;
                expect(io, b"OKAY")
            }),
        }
    }

    /// Pass progress on to the computer where it is shown.
    pub(in crate::sync) fn report(&self, p: Progress) -> io::Result<()> {
        let Self::Peer { channel, .. } = self else {
            return Ok(());
        };
        channel.with(|io| {
            if io.is_client() {
                return Ok(());
            }
            send(io, b"PROG", &(p.items as u64).to_be_bytes())
        })
    }
}

#[test]
fn a_selection_is_literal_and_exclusions_apply_at_every_depth() {
    let names = (0..100).map(|i| format!("item-{i}").into()).collect();
    let mut request = Request::new("/source", "/destination", Scope::Selected(names));
    request.excluded.push("private".into());
    let included = Included::new(&request);
    for i in 0..100 {
        let path = format!("item-{i}/sub/file");
        assert!(included.check(Path::new(&path)).is_ok());
    }
    for path in [
        "item-100",
        "item-0/sub/private/a",
        "item-1/../item-2",
        "/item-1",
        "Item-1",
        "",
    ] {
        assert!(included.check(Path::new(path)).is_err(), "{path}");
    }
}
