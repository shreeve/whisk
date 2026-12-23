//! What the command line asks for. Nothing here looks at a disk.
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

pub const HELP: &str = "\
Copy and sync folders on this computer, or with another one over SSH.

  whisk [OPTIONS] SOURCE... DEST        Copy items. Never replaces anything.
  whisk sync [OPTIONS] SOURCE DEST      Make the folder DEST match SOURCE.

One side can be on another computer, as [USER@]HOST:PATH. A path there starts
in your home folder, unless it begins with a slash.

Copying puts items into DEST if it is a folder, and otherwise gives a single
item that name. Add a slash (DEST/) to make a new folder and copy into it.

Syncing adds new items and replaces changed ones. Items that are only at DEST
stay, unless you ask for --delete. Files of the same size and date count as
unchanged.

Sync options
  -n, --preview          Show what would change, and change nothing
      --delete           Delete items that are not in SOURCE, after asking
  -y, --yes              Delete without asking
      --only NAME        Sync only this item at the top of SOURCE (repeatable)
  -c, --checksum         Compare contents, even if size and date match
      --skip-conflicts   Leave out items that cannot be replaced safely

Options
      --exclude NAME     Leave out this name at every level (repeatable)
      --verify           Read back every file that Whisk writes
      --ssh              Use SSH, even if there is a Thunderbolt cable
  -q, --quiet            Show only problems
  -v, --verbose          List everything that was left out
      --json             Print one JSON object per line
  -h, --help             Show this help
  -V, --version          Show the version

Whisk exits with 0 if all went well, 1 if it failed, 2 if it finished but had to
leave something out, and 130 if you stopped it.";

/// A path on this computer, or on another one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location {
    pub host: Option<String>,
    pub path: PathBuf,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct Options {
    pub sync: bool,
    pub preview: bool,
    pub delete: bool,
    pub yes: bool,
    pub only: Vec<OsString>,
    pub checksum: bool,
    pub skip_conflicts: bool,
    pub exclude: Vec<OsString>,
    pub verify: bool,
    pub ssh: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub json: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Command {
    Help,
    Version,
    Run(Job),
}

#[derive(Debug, Eq, PartialEq)]
pub struct Job {
    pub options: Options,
    pub sources: Vec<Location>,
    pub destination: Location,
}

fn usage<T>(message: impl Into<String>) -> io::Result<T> {
    let message = message.into();
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{message}. Run whisk --help to see how it works."),
    ))
}

impl Location {
    /// `[USER@]HOST:PATH`, or a local path. As with scp and rsync, a colon after
    /// a slash belongs to the path, so `./a:b` is always a local name.
    fn parse(typed: &OsStr) -> io::Result<Self> {
        let bytes = typed.as_bytes();
        if bytes.is_empty() {
            return usage("A path is empty");
        }
        let name = bytes.iter().position(|&b| b == b'@').map_or(0, |i| i + 1);
        let bracket = bytes[name..].starts_with(b"[") && !bytes[..name].contains(&b'/');
        let colon = if bracket {
            // An IPv6 address has colons of its own.
            let end = bytes.windows(2).position(|w| w == b"]:");
            end.map(|i| i + 1)
        } else {
            let colon = bytes.iter().position(|&b| b == b':');
            colon.filter(|&i| !bytes[..i].contains(&b'/'))
        };
        let Some(colon) = colon else {
            return Ok(Self {
                host: None,
                path: typed.into(),
            });
        };
        let host = std::str::from_utf8(&bytes[..colon]).unwrap_or_default();
        if host.is_empty() {
            return usage(format!("{typed:?} has no computer before the colon"));
        }
        let path = match &bytes[colon + 1..] {
            b"" => b".",
            path => path,
        };
        Ok(Self {
            host: Some(host.into()),
            path: OsString::from_vec(path.to_vec()).into(),
        })
    }
}

impl Command {
    pub fn parse(args: impl IntoIterator<Item = OsString>) -> io::Result<Self> {
        let mut args = args.into_iter().peekable();
        let mut o = Options {
            sync: args.next_if(|a| a == "sync").is_some(),
            ..Options::default()
        };
        let mut typed = Vec::new();
        while let Some(arg) = args.next() {
            let bytes = arg.as_bytes();
            if arg == "--" {
                typed.extend(args.by_ref());
            } else if let Some(long) = bytes.strip_prefix(b"--") {
                let mut parts = long.splitn(2, |&b| b == b'=');
                let name = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
                let mut value = parts.next().map(|v| OsString::from_vec(v.to_vec()));
                match name.as_str() {
                    "only" | "exclude" => {
                        let Some(value) = value.take().or_else(|| args.next()) else {
                            return usage(format!("--{name} needs a name"));
                        };
                        if value.is_empty() || value.as_bytes().contains(&b'/') {
                            return usage(format!("--{name} takes one name, without a slash"));
                        }
                        let names = match name.as_str() {
                            "only" => &mut o.only,
                            _ => &mut o.exclude,
                        };
                        names.push(value);
                    }
                    "help" => return Ok(Self::Help),
                    "version" => return Ok(Self::Version),
                    _ => match o.flag(&name) {
                        Some(flag) if value.is_none() => *flag = true,
                        _ => return usage(format!("Unknown option --{name}")),
                    },
                }
            } else if bytes.len() > 1 && bytes[0] == b'-' {
                for &letter in &bytes[1..] {
                    let name = match letter {
                        b'h' => return Ok(Self::Help),
                        b'V' => return Ok(Self::Version),
                        b'n' => "preview",
                        b'y' => "yes",
                        b'c' => "checksum",
                        b'q' => "quiet",
                        b'v' => "verbose",
                        _ => return usage(format!("Unknown option {arg:?}")),
                    };
                    *o.flag(name).unwrap() = true;
                }
            } else {
                typed.push(arg);
            }
        }
        Job::new(o, &typed).map(Self::Run)
    }
}

impl Options {
    fn flag(&mut self, name: &str) -> Option<&mut bool> {
        Some(match name {
            "preview" => &mut self.preview,
            "delete" => &mut self.delete,
            "yes" => &mut self.yes,
            "checksum" => &mut self.checksum,
            "skip-conflicts" => &mut self.skip_conflicts,
            "verify" => &mut self.verify,
            "ssh" => &mut self.ssh,
            "quiet" => &mut self.quiet,
            "verbose" => &mut self.verbose,
            "json" => &mut self.json,
            _ => return None,
        })
    }
}

impl Job {
    fn new(options: Options, typed: &[OsString]) -> io::Result<Self> {
        let o = &options;
        let sync_only = [
            (o.preview, "--preview"),
            (o.delete, "--delete"),
            (o.yes, "--yes"),
            (!o.only.is_empty(), "--only"),
            (o.checksum, "--checksum"),
            (o.skip_conflicts, "--skip-conflicts"),
        ];
        if let (false, Some((_, name))) = (o.sync, sync_only.iter().find(|(set, _)| *set)) {
            return usage(format!("{name} only works with whisk sync"));
        }
        if o.quiet && o.verbose {
            return usage("Choose either --quiet or --verbose");
        }
        let Some((destination, sources)) = typed.split_last().filter(|(_, s)| !s.is_empty()) else {
            return usage("Give a source and a destination");
        };
        if o.sync && sources.len() > 1 {
            return usage("A sync has one source folder and one destination folder");
        }
        let places = sources.iter().map(|s| Location::parse(s));
        let sources = places.collect::<io::Result<Vec<_>>>()?;
        let destination = Location::parse(destination)?;
        let host = &sources[0].host;
        if sources.iter().any(|s| s.host != *host) {
            return usage("All sources must be on the same computer");
        }
        if host.is_some() && destination.host.is_some() {
            return usage("One side must be on this computer");
        }
        Ok(Self {
            options,
            sources,
            destination,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> io::Result<Command> {
        Command::parse(line.split_whitespace().map(OsString::from))
    }

    fn job(line: &str) -> Job {
        match parse(line).unwrap() {
            Command::Run(job) => job,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn a_colon_before_any_slash_names_a_computer() {
        for (typed, host, path) in [
            ("a", None, "a"),
            ("./a:b", None, "./a:b"),
            ("/x/a:b", None, "/x/a:b"),
            ("a@b", None, "a@b"),
            ("mac:a:b", Some("mac"), "a:b"),
            ("me@mac:", Some("me@mac"), "."),
            ("[fe80::1%en0]:/x", Some("[fe80::1%en0]"), "/x"),
            ("me@[::1]:x", Some("me@[::1]"), "x"),
            ("[odd] name", None, "[odd] name"),
        ] {
            let found = Location::parse(typed.as_ref()).unwrap();
            assert_eq!(found.host.as_deref(), host, "{typed}");
            assert_eq!(found.path, PathBuf::from(path), "{typed}");
        }
        for typed in ["", ":a"] {
            assert!(Location::parse(typed.as_ref()).is_err(), "{typed:?}");
        }
    }

    #[test]
    fn options_can_be_anywhere_until_two_dashes() {
        let found = job("sync -nc a --only=x --only y mac:b --delete --exclude tmp");
        let expected = Options {
            sync: true,
            preview: true,
            checksum: true,
            delete: true,
            only: vec!["x".into(), "y".into()],
            exclude: vec!["tmp".into()],
            ..Options::default()
        };
        assert_eq!(found.options, expected);
        assert_eq!(found.destination.host.as_deref(), Some("mac"));
        let found = job("-q -- -v sync out");
        assert!(found.options.quiet && !found.options.verbose && !found.options.sync);
        assert_eq!(found.sources.len(), 2);
        assert!(!job("./sync out").options.sync);
        assert_eq!(parse("sync a b --help").unwrap(), Command::Help);
        assert_eq!(parse("-V").unwrap(), Command::Version);
    }

    #[test]
    fn mistakes_are_refused_before_anything_runs() {
        for line in [
            "",
            "a",
            "sync",
            "sync a",
            "sync a b c",
            "a b --delete",
            "-n a b",
            "a b --only x",
            "a b --exclude",
            "a b --exclude x/y",
            "a b --exclude=",
            "a b --quiet=yes",
            "a b --fast",
            "a b -x",
            "-qv a b",
            "mac:a mac:b",
            "mac:a b c",
            "mac:a pc:b c",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}
