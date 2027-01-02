//! One session with the other computer. Requests and results always use SSH.
//! Only file data can take the cable.
use super::bridge::Bridge;
use super::{cable, checked_host, session::Session, wire};
use crate::job::Cancellation;
use crate::Transport;
use std::cell::Cell;
use std::io::{self, BufRead, Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

/// Both ends must be the same build of the engine. Raise the number whenever
/// either side changes what it sends or accepts.
pub(crate) const PROTOCOL: &str = concat!("whisk/", env!("CARGO_PKG_VERSION"), "/engine-20");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Ssh,
    /// Use a Thunderbolt cable between the two computers, if there is one.
    Auto,
    /// The exact remote address that the caller verified on the bridge.
    Thunderbolt(Ipv4Addr),
}

const SSH: u8 = 0;
const CABLE: u8 = 1;

enum Control {
    Client(io::BufReader<Session>),
    Server(io::Stdin, io::Stdout),
}

pub(crate) type Input<'a> = Box<dyn Read + Send + 'a>;
pub(crate) type Output<'a> = Box<dyn Write + Send + 'a>;

pub(crate) struct Connection {
    control: Control,
    data: Option<cable::Pipe>,
}

// sshd uses getnameinfo(3) on the accepted socket. An IPv6 link-local
// address can include the server's interface name or numeric zone index.
fn endpoint(address: &str) -> Option<(IpAddr, Option<&str>)> {
    let Some((ip, zone)) = address.split_once('%') else {
        return Some((address.parse().ok()?, None));
    };
    let ip = ip.parse::<std::net::Ipv6Addr>().ok()?;
    if ip.segments()[0] & 0xffc0 != 0xfe80
        || zone.is_empty()
        || zone.len() >= libc::IF_NAMESIZE
        || !zone
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return None;
    }
    Some((IpAddr::V6(ip), Some(zone)))
}

/// Start this version of Whisk on the other computer, and send it there first
/// if necessary.
fn start(session: &mut Session, helper: &Path) -> io::Result<()> {
    // Never read ahead across the switch from shell to binary protocol.
    fn line(session: &mut Session) -> io::Result<String> {
        let mut s = String::new();
        io::BufReader::with_capacity(1, session.take(128)).read_line(&mut s)?;
        Ok(s)
    }
    use std::env::consts::{ARCH, OS};
    let mut hello = line(session)?;
    if let Some(platform) = hello.strip_prefix("INSTALL ") {
        let (os, arch) = match platform.trim() {
            "Darwin arm64" => ("macos", "aarch64"),
            "Darwin x86_64" => ("macos", "x86_64"),
            "Linux aarch64" => ("linux", "aarch64"),
            "Linux x86_64" => ("linux", "x86_64"),
            other => return Err(io::Error::other(format!("Whisk does not run on {other}"))),
        };
        let mut binary = helper.to_owned();
        if (os, arch) != (OS, ARCH) {
            binary.set_file_name(format!("whisk-{os}-{arch}"));
        }
        let file = std::fs::File::open(&binary).map_err(|e| {
            let version = env!("CARGO_PKG_VERSION");
            io::Error::new(
                e.kind(),
                format!("install whisk {version} for {os} {arch} at ~/.local/bin/whisk on the other computer"),
            )
        })?;
        let size = file.metadata()?.len();
        writeln!(session, "{size}")?;
        if io::copy(&mut file.take(size), session)? != size {
            return Err(io::Error::other("could not send the Whisk helper"));
        }
        hello = line(session)?;
    }
    if hello.trim_end() != PROTOCOL {
        return Err(io::Error::other(
            "Whisk did not start on the other computer. Check SSH access, and that its shell prints nothing at login.",
        ));
    }
    Ok(())
}

impl Connection {
    pub(crate) fn is_client(&self) -> bool {
        matches!(self.control, Control::Client(_))
    }

    /// Connect with SSH, and with the cable if the route allows it.
    pub(crate) fn open(
        host: &str,
        control: Option<&Path>,
        helper: &Path,
        route: Route,
        cancel: &Cancellation,
    ) -> io::Result<Self> {
        let host = checked_host(host)?;
        if !helper.is_absolute() {
            return Err(io::Error::other("expected an absolute Whisk helper path"));
        }
        let (bridge, peer) = match route {
            Route::Ssh => (None, None),
            Route::Auto => (Bridge::discover(Some(&host)), None),
            Route::Thunderbolt(peer) => (
                Bridge::discover(None).filter(|b| b.reaches(peer)),
                Some(peer),
            ),
        };
        if let Some(bridge) = bridge {
            let cable = Some((&bridge, peer));
            match Self::attempt(&host, control, None, helper, cable, cancel) {
                Err(Failure::Cable(address)) => {
                    // macOS lets ssh use the cable even when it stops Whisk.
                    // SSH there is still far faster than over Wi-Fi.
                    let via = address.zip(bridge.key.as_deref());
                    if let (None, Some(_)) = (control, via) {
                        match Self::attempt(&host, None, via, helper, None, cancel) {
                            Ok(connection) => return Ok(connection),
                            Err(_) => cancel.check()?,
                        }
                    }
                }
                Err(Failure::Session(e)) => return Err(e),
                Ok(connection) => return Ok(connection),
            }
        }
        match Self::attempt(&host, control, None, helper, None, cancel) {
            Err(Failure::Session(e)) => Err(e),
            Err(Failure::Cable(_)) => Err(io::Error::other("SSH connection unavailable")),
            Ok(connection) => Ok(connection),
        }
    }

    fn attempt(
        host: &str,
        control: Option<&Path>,
        via: Option<(Ipv4Addr, &str)>,
        helper: &Path,
        cable: Option<(&Bridge, Option<Ipv4Addr>)>,
        cancel: &Cancellation,
    ) -> Result<Self, Failure> {
        cancel.check()?;
        // ssh -S ignores the supplied hostname when a master exists. Check
        // the IP recorded by sshd before opening either endpoint.
        let expected = if control.is_some() {
            Some(
                endpoint(host.rsplit('@').next().unwrap())
                    .ok_or_else(|| io::Error::other("a shared login needs a numeric address"))?,
            )
        } else {
            None
        };
        let mut ssh = Session::open(host, control, via)?;
        ssh.cancellable(cancel)?;
        start(&mut ssh, helper)?;
        let address = wire::get_path(&mut ssh)?;
        let address = address
            .to_str()
            .and_then(endpoint)
            .ok_or_else(|| io::Error::other("missing SSH endpoint address"))?;
        if expected.is_some_and(|ip| ip != address) {
            return Err(io::Error::other("the SSH login leads to another computer").into());
        }
        let data = match cable {
            None => {
                ssh.write_all(&[SSH])?;
                None
            }
            Some((bridge, peer)) => {
                ssh.write_all(&[CABLE])?;
                ssh.write_all(&bridge.ip.octets())?;
                let offered = Cell::new(None);
                let allowed = |ip| {
                    let allowed = peer.map_or(true, |p| p == ip) && bridge.reaches(ip);
                    offered.set(allowed.then_some(ip));
                    allowed
                };
                let pipe = cable::client(&mut ssh, Some(bridge), allowed, cancel);
                cancel.check()?;
                pipe.map_err(|_| Failure::Cable(offered.get()))?
            }
        };
        wire::expect(&mut ssh, b"RDY!")?;
        Ok(Self {
            control: Control::Client(io::BufReader::with_capacity(64 * 1024, ssh)),
            data,
        })
    }

    pub(crate) fn accept() -> io::Result<Self> {
        let mut input = io::stdin();
        let mut out = io::stdout();
        let connection = std::env::var("SSH_CONNECTION").map_err(io::Error::other)?;
        let address = connection
            .split_whitespace()
            .nth(2)
            .ok_or_else(|| io::Error::other("missing SSH endpoint address"))?;
        writeln!(out, "{PROTOCOL}")?;
        wire::path(&mut out, address.as_ref())?;
        out.flush()?;
        let data = match wire::read::<1>(&mut input)? {
            [SSH] => None,
            [CABLE] => cable::server(&mut input, &mut out)?,
            _ => return Err(io::Error::other("unknown route")),
        };
        out.write_all(b"RDY!")?;
        out.flush()?;
        Ok(Self {
            control: Control::Server(input, out),
            data,
        })
    }

    pub(crate) fn transport(&self) -> Transport {
        match self.data {
            Some(_) => Transport::Thunderbolt,
            None => Transport::Ssh,
        }
    }

    /// Both directions at once. Requests stay on SSH, and replies take the
    /// data path. Neither side may send anything after the last exchange that
    /// uses these halves until the other has seen it end.
    fn split(&mut self) -> io::Result<(Input<'_>, Output<'_>, Option<&mut cable::Pipe>)> {
        let (input, output): (Input<'_>, Output<'_>) = match &mut self.control {
            Control::Client(ssh) => {
                let early = ssh.buffer().to_vec();
                io::BufRead::consume(ssh, early.len());
                let (input, output) = ssh.get_mut().split();
                (
                    Box::new(io::Cursor::new(early).chain(input)),
                    Box::new(output),
                )
            }
            Control::Server(_, out) => {
                out.flush()?;
                // Standard output scans for lines. Write past it.
                let raw = rustix::io::dup(&*out)?;
                (Box::new(io::stdin()), Box::new(std::fs::File::from(raw)))
            }
        };
        Ok((input, output, self.data.as_mut()))
    }

    /// Requests to read, and where to write the replies.
    pub(crate) fn serving(&mut self) -> io::Result<(Input<'_>, Output<'_>)> {
        let (requests, control, data) = self.split()?;
        Ok((requests, data.map_or(control, |pipe| Box::new(pipe) as _)))
    }

    /// Where to write requests, and the replies to read.
    pub(crate) fn asking(&mut self) -> io::Result<(Output<'_>, Input<'_>)> {
        let (control, requests, data) = self.split()?;
        Ok((requests, data.map_or(control, |pipe| Box::new(pipe) as _)))
    }

    pub(crate) fn data_socket(&self) -> Option<std::sync::Arc<std::net::TcpStream>> {
        self.data.as_ref().map(cable::Pipe::socket)
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        match self.control {
            Control::Client(ssh) => {
                if !ssh.buffer().is_empty() {
                    return Err(io::Error::other("unexpected trailing SSH output"));
                }
                ssh.into_inner().finish()
            }
            Control::Server(_, mut out) => out.flush(),
        }
    }
}

/// Why an attempt ended. A cable that cannot be used is no reason to give up.
/// macOS reports a missing Local Network permission as an unreachable host.
enum Failure {
    /// With the address of the other end, if it was found.
    Cable(Option<Ipv4Addr>),
    Session(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Session(error)
    }
}

/// The other computer stopped answering.
pub(crate) fn lost() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "The connection to the other computer was lost. Make sure it is awake and on the network, then try again.",
    )
}

fn or_lost(error: io::Error) -> io::Error {
    use io::ErrorKind::*;
    match error.kind() {
        UnexpectedEof | BrokenPipe | ConnectionReset => lost(),
        _ => error,
    }
}

impl Read for Connection {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        match &mut self.control {
            Control::Client(ssh) => ssh.read(data),
            Control::Server(input, _) => input.read(data),
        }
    }

    /// Only a message that breaks off means a lost connection. Between two
    /// messages, the other end may simply be done.
    fn read_exact(&mut self, data: &mut [u8]) -> io::Result<()> {
        let result = match &mut self.control {
            Control::Client(ssh) => ssh.read_exact(data),
            Control::Server(input, _) => input.read_exact(data),
        };
        result.map_err(or_lost)
    }
}

impl Write for Connection {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match &mut self.control {
            Control::Client(ssh) => ssh.get_mut().write(data),
            Control::Server(_, out) => out.write(data),
        }
        .map_err(or_lost)
    }
    fn flush(&mut self) -> io::Result<()> {
        match &mut self.control {
            Control::Client(ssh) => ssh.get_mut().flush(),
            Control::Server(_, out) => out.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_that_breaks_off_means_a_lost_connection() -> io::Result<()> {
        use std::process::{Command, Stdio};
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", "printf MOR"]);
        let ssh = Session::start(shell.stdin(Stdio::piped()).stdout(Stdio::piped()))?;
        let mut connection = Connection {
            control: Control::Client(io::BufReader::new(ssh)),
            data: None,
        };
        let error = wire::expect(&mut connection, b"MORE").unwrap_err();
        assert_eq!(error.to_string(), lost().to_string());
        // The end between two messages is for the caller to judge.
        assert_eq!(connection.read(&mut [0])?, 0);
        let error = connection.write_all(&vec![0; 1 << 20]).unwrap_err();
        assert_eq!(error.to_string(), lost().to_string());
        Ok(())
    }

    #[test]
    fn scoped_link_local_addresses_keep_their_pin() {
        let ip = "fe80::1234".parse::<IpAddr>().unwrap();
        assert_eq!(endpoint("fe80::1234%anri0"), Some((ip, Some("anri0"))));
        assert_eq!(endpoint("fe80::1234%4"), Some((ip, Some("4"))));
        assert_ne!(endpoint("fe80::1234%en0"), endpoint("fe80::1234%en1"));
        assert_ne!(endpoint("fe80::1234%en0"), endpoint("fe80::1235%en0"));
        for invalid in [
            "fe80::1%",
            "fe80::1%a%b",
            "fe80::1%en 0",
            "127.0.0.1%en0",
            "::1%2",
            "2001:db8::1%en0",
        ] {
            assert_eq!(endpoint(invalid), None, "{invalid}");
        }
    }
}
