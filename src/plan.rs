//! The controller parses operands without opening any paths.
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, PartialEq)]
pub struct Endpoint {
    pub host: Option<String>,
    pub path: PathBuf,
    pub trailing_slash: bool,
}

impl Endpoint {
    fn parse(raw: OsString) -> io::Result<Self> {
        let bytes = raw.as_bytes();
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected PATH or [USER@]HOST:PATH",
            )
        };
        let colon = if let Some(open) = bytes.iter().position(|&b| b == b'[') {
            // A bracketed IPv6 address can itself contain colons.
            if (open == 0 || bytes[open - 1] == b'@') && !bytes[..open].contains(&b'/') {
                bytes.windows(2).position(|w| w == b"]:").map(|i| i + 1)
            } else {
                None
            }
        } else {
            None
        };
        let colon = colon
            .or_else(|| bytes.iter().position(|&b| b == b':'))
            .filter(|&i| !bytes[..i].contains(&b'/'));
        let (host, path) = if let Some(i) = colon {
            let host = std::str::from_utf8(&bytes[..i]).map_err(|_| invalid())?;
            if host.is_empty() || host.starts_with('-') || host.chars().any(char::is_whitespace) {
                return Err(invalid());
            }
            (Some(host.into()), &bytes[i + 1..])
        } else {
            (None, bytes)
        };
        if path.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            host,
            path: std::ffi::OsStr::from_bytes(path).into(),
            trailing_slash: path.ends_with(b"/"),
        })
    }
}

#[derive(Debug, PartialEq)]
pub enum Placement {
    Local,
    Push,
    Pull,
    RemoteToRemote,
}

#[derive(Debug, Default, Clone)]
pub struct FileProgress {
    pub files: u64,
    pub path: PathBuf,
}

impl FileProgress {
    pub(crate) fn advance(&mut self, count: u64, path: &Path) {
        self.files += count;
        self.path.clear();
        self.path.push(path);
    }
}

#[derive(Debug, Default)]
pub struct Filters {
    pub(crate) stage_receipt: bool,
    pub(crate) sending: Option<Mutex<FileProgress>>,
    pub(crate) receiving: Option<Mutex<FileProgress>>,
    pub expected_file: Option<[u64; 3]>,
    // Nonempty for a batch. Each archive basename maps to its own source path.
    pub(crate) roots: BTreeMap<OsString, PathBuf>,
    pub(crate) selected: Vec<OsString>,
    pub(crate) excluded: Vec<OsString>,
}

impl Filters {
    pub(crate) fn add_root(&mut self, path: PathBuf) -> io::Result<()> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other(format!("each source needs a basename: {path:?}")))?
            .to_owned();
        if self.roots.insert(name.clone(), path).is_some() {
            return Err(io::Error::other(format!("duplicate source name: {name:?}")));
        }
        Ok(())
    }

    pub fn select(&mut self, data: &[u8]) -> io::Result<()> {
        let bad = || io::Error::other("expected distinct NUL-terminated top-level names");
        if !self.roots.is_empty() || !self.selected.is_empty() || data.len() > 16 * 1024 * 1024 {
            return Err(bad());
        }
        let mut names = Vec::new();
        for name in data.strip_suffix(&[0]).ok_or_else(bad)?.split(|&b| b == 0) {
            if name.is_empty()
                || name == b"."
                || name == b".."
                || name.contains(&b'/')
                || name.len() > 1024
            {
                return Err(bad());
            }
            names.push(OsString::from_vec(name.to_vec()));
        }
        names.sort_unstable();
        if names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(bad());
        }
        self.selected = names;
        Ok(())
    }

    pub fn exclude(&mut self, name: OsString) -> io::Result<()> {
        if std::path::Path::new(&name).file_name() != Some(name.as_os_str()) {
            return Err(io::Error::other(
                "--exclude requires a single file or directory name",
            ));
        }
        if self.excluded.len() >= 255 {
            return Err(io::Error::other("too many exclusions (maximum 255)"));
        }
        self.excluded.push(name);
        Ok(())
    }
}

#[derive(Debug)]
pub struct Plan {
    pub source: Endpoint,
    pub destination: Endpoint,
    pub filters: Filters,
    pub ssh_control: Option<PathBuf>,
}

impl Plan {
    /// Only a pinned, exact selection into a new private container can request this.
    pub fn request_stage_receipt(&mut self) -> io::Result<()> {
        if self.ssh_control.is_none()
            || self.filters.selected.is_empty()
            || self.destination.trailing_slash
            || !matches!(self.placement(), Placement::Push | Placement::Pull)
        {
            return Err(io::Error::other(
                "stage receipt requires a pinned remote selection",
            ));
        }
        self.filters.stage_receipt = true;
        Ok(())
    }

    pub fn new(source: OsString, destination: OsString) -> io::Result<Self> {
        Ok(Self {
            source: Endpoint::parse(source)?,
            destination: Endpoint::parse(destination)?,
            filters: Filters::default(),
            ssh_control: None,
        })
    }

    pub fn from_sources(
        sources: Vec<OsString>,
        destination: OsString,
        filters: Filters,
    ) -> io::Result<Self> {
        let mut sources = sources.into_iter();
        let first = sources
            .next()
            .ok_or_else(|| io::Error::other("missing source"))?;
        let mut plan = Self::new(first, destination)?;
        plan.filters = filters;
        if sources.len() > 0 {
            if !plan.filters.selected.is_empty() || plan.filters.expected_file.is_some() {
                return Err(io::Error::other(
                    "--files-from0 and --expect-file require a single source",
                ));
            }
            plan.filters.add_root(plan.source.path.clone())?;
            for raw in sources {
                let endpoint = Endpoint::parse(raw)?;
                if endpoint.host != plan.source.host {
                    return Err(io::Error::other(
                        "sources must all be local or use the same SSH host",
                    ));
                }
                plan.filters.add_root(endpoint.path)?;
            }
        }
        Ok(plan)
    }

    pub fn track_files(&mut self) {
        if self.placement() == Placement::Push {
            self.filters.sending = Some(Mutex::default());
        } else {
            self.filters.receiving = Some(Mutex::default());
        }
    }

    pub fn file_progress(&self) -> Option<FileProgress> {
        let tracker = self
            .filters
            .sending
            .as_ref()
            .or(self.filters.receiving.as_ref())?;
        let mut sample = tracker.lock().unwrap().clone();
        if sample.files == 0 {
            return None;
        }
        sample.path = sample.path.strip_prefix(crate::ROOT).unwrap().to_owned();
        if sample.path.as_os_str().is_empty() {
            sample.path = self.source.path.file_name()?.into();
        }
        Some(sample)
    }

    pub fn sources(&self) -> Vec<&PathBuf> {
        if self.filters.roots.is_empty() {
            vec![&self.source.path]
        } else {
            self.filters.roots.values().collect()
        }
    }

    pub fn placement(&self) -> Placement {
        match (self.source.host.is_some(), self.destination.host.is_some()) {
            (false, false) => Placement::Local,
            (false, true) => Placement::Push,
            (true, false) => Placement::Pull,
            (true, true) => Placement::RemoteToRemote,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoints_are_independent() {
        for (a, b, placement) in [
            ("./a:b", "path/to:c/", Placement::Local),
            ("a", "user@studio:path/", Placement::Push),
            ("[::1]:a", "out/", Placement::Pull),
            ("A:photos", "user@C:/incoming/", Placement::RemoteToRemote),
        ] {
            let p = Plan::new(a.into(), b.into()).unwrap();
            assert_eq!(p.placement(), placement);
            assert!(p.destination.trailing_slash);
        }
        let p = Plan::new("[::1]:./photos/".into(), "alias:dir".into()).unwrap();
        assert_eq!(p.source.host.as_deref(), Some("[::1]"));
        assert_eq!(p.source.path, PathBuf::from("./photos"));
        assert!(p.source.trailing_slash);
        assert!(!p.destination.trailing_slash);
        assert_eq!(p.destination.host.as_deref(), Some("alias"));
    }
}
