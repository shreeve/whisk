//! The controller parses both operands without opening either path.
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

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

#[derive(Debug, Default)]
pub struct Filters {
    pub unsafe_links: bool,
    pub expected_file: Option<[u64; 3]>,
    pub(crate) selected: Vec<OsString>,
    pub(crate) excluded: Vec<OsString>,
}

impl Filters {
    pub fn select(&mut self, data: &[u8]) -> io::Result<()> {
        let bad = || io::Error::other("expected distinct NUL-terminated top-level names");
        if !self.selected.is_empty() || data.len() > 16 * 1024 * 1024 {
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
    pub fn new(source: OsString, destination: OsString) -> io::Result<Self> {
        Ok(Self {
            source: Endpoint::parse(source)?,
            destination: Endpoint::parse(destination)?,
            filters: Filters::default(),
            ssh_control: None,
        })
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
