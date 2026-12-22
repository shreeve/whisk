//! One authenticated session per review. Control, version checks, and final
//! acknowledgment always use SSH. Only data extents can use the cable.
use super::{bootstrap, bridge::Bridge, direct, ssh_host, wire, Login, Mode, Session};
use crate::job::Cancellation;
use crate::Transport;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

pub(super) const PROTOCOL: &str = concat!("pairsync/", env!("CARGO_PKG_VERSION"), "/engine-15");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Ssh,
    /// The exact remote address verified by the caller on the bridge.
    Thunderbolt(Ipv4Addr),
}

enum Control {
    Client(io::BufReader<Session>),
    Server(io::Stdin, io::Stdout),
    #[cfg(test)]
    Fixture(Box<dyn Read + Send>),
}

pub(crate) type Input<'a> = Box<dyn Read + Send + 'a>;
pub(crate) type Output<'a> = Box<dyn Write + Send + 'a>;

pub(crate) struct Connection {
    control: Control,
    data: Option<direct::Pipe>,
    pub(crate) pool: crate::ring::Pool,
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

/// The direct connection never opened, so nothing was sent on it. macOS reports
/// a missing Local Network permission as an unreachable host.
fn unreachable(error: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(
        error.kind(),
        HostUnreachable | NetworkUnreachable | ConnectionRefused | TimedOut
    )
}

impl Connection {
    #[cfg(test)]
    pub(crate) fn fixture(input: impl Read + Send + 'static) -> Self {
        Self {
            control: Control::Fixture(Box::new(input)),
            data: None,
            pool: Default::default(),
        }
    }

    pub(crate) fn is_client(&self) -> bool {
        matches!(self.control, Control::Client(_))
    }

    pub(crate) fn open(
        host: &str,
        control: Option<&Path>,
        artifact: &Path,
        route: Route,
        cancel: &Cancellation,
    ) -> io::Result<Self> {
        let open = |route| Self::attempt(host, control, artifact, route, cancel);
        if let Some(connection) = open(route)? {
            return Ok(connection);
        }
        // The peer closed its side too. Start again on the same pinned login.
        open(Route::Ssh)?.ok_or_else(|| io::Error::other("SSH connection unavailable"))
    }

    /// None means that a direct connection could not be reached.
    fn attempt(
        host: &str,
        control: Option<&Path>,
        artifact: &Path,
        route: Route,
        cancel: &Cancellation,
    ) -> io::Result<Option<Self>> {
        cancel.check()?;
        let host = ssh_host(host)?;
        if !artifact.is_absolute() {
            return Err(io::Error::other("expected an absolute Whisk helper path"));
        }
        // ssh -S ignores the supplied hostname when a master exists. Check
        // the IP recorded by sshd before opening either endpoint.
        let expected = if control.is_some() {
            Some(
                endpoint(host.rsplit('@').next().unwrap())
                    .ok_or_else(|| io::Error::other("pinned SSH requires a numeric address"))?,
            )
        } else {
            None
        };
        let bridge = match route {
            Route::Ssh => None,
            Route::Thunderbolt(peer) => Some(
                Bridge::discover(None)
                    .filter(|b| b.reaches(peer))
                    .ok_or_else(|| io::Error::other("no verified Thunderbolt route"))?,
            ),
        };
        cancel.check()?;
        let (_, mut ssh) = Login::start(&host, false, control, PROTOCOL)?;
        ssh.cancellable(cancel)?;
        bootstrap(&mut ssh, Some(artifact))?;
        let address = wire::get_path(&mut ssh)?;
        let address = address
            .to_str()
            .and_then(endpoint)
            .ok_or_else(|| io::Error::other("missing SSH endpoint address"))?;
        if expected.is_some_and(|ip| ip != address) {
            return Err(io::Error::other("unexpected pinned SSH endpoint"));
        }
        let data = match route {
            Route::Ssh => {
                ssh.write_all(&[Mode::Ssh as u8])?;
                None
            }
            Route::Thunderbolt(peer) => {
                let bridge = bridge.unwrap();
                ssh.write_all(&[Mode::Direct as u8])?;
                ssh.write_all(&bridge.ip.octets())?;
                match direct::pinned(&mut ssh, &bridge, peer, cancel) {
                    Err(e) if unreachable(&e) => return Ok(None),
                    pipe => Some(pipe?),
                }
            }
        };
        wire::expect(&mut ssh, b"RDY!")?;
        Ok(Some(Self {
            control: Control::Client(io::BufReader::with_capacity(64 * 1024, ssh)),
            data,
            pool: Default::default(),
        }))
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
        let data = match Mode::parse(wire::read::<1>(&mut input)?[0])? {
            Mode::Ssh => None,
            Mode::Direct => {
                let pipe = direct::server(&mut input, &mut out, Mode::Direct, true)?
                    .ok_or_else(|| io::Error::other("missing direct TLS peer"))?;
                if !matches!(pipe.transport()?, Transport::Thunderbolt(..)) {
                    return Err(io::Error::other("expected a Thunderbolt connection"));
                }
                Some(pipe)
            }
            Mode::Auto => return Err(io::Error::other("engine requires an explicit route")),
        };
        out.write_all(b"RDY!")?;
        out.flush()?;
        Ok(Self {
            control: Control::Server(input, out),
            data,
            pool: Default::default(),
        })
    }

    pub(crate) fn transport(&self) -> io::Result<Transport> {
        self.data
            .as_ref()
            .map_or(Ok(Transport::Ssh(1)), direct::Pipe::transport)
    }

    pub(crate) fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.data {
            Some(pipe) => pipe.write_all(bytes),
            None => self.write_all(bytes),
        }
    }

    pub(crate) fn receive(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        match &mut self.data {
            Some(pipe) => pipe.read_exact(bytes),
            None => self.read_exact(bytes),
        }
    }

    /// Both directions at once. Requests stay on SSH, and replies take the
    /// data path. Neither side may send anything after the last exchange that
    /// uses these halves until the other has seen it end.
    fn split(&mut self) -> io::Result<(Input<'_>, Output<'_>, Option<&mut direct::Pipe>)> {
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
            #[cfg(test)]
            Control::Fixture(input) => (Box::new(input), Box::new(io::sink())),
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
        self.data.as_ref().map(direct::Pipe::socket)
    }

    // Terminal read only. The SSH reader may already have the next request
    // or part of the receiver's response buffered, even with a TLS payload.
    pub(crate) fn failure_reader(&mut self, error: &io::Error) -> Option<impl Read + '_> {
        let Control::Client(ssh) = &mut self.control else {
            return None;
        };
        let buffered = io::Cursor::new(ssh.buffer().to_vec());
        Some(buffered.chain(ssh.get_mut().failure_reader(error)?))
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
            #[cfg(test)]
            Control::Fixture(_) => Ok(()),
        }
    }
}

impl Read for Connection {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        match &mut self.control {
            Control::Client(ssh) => ssh.read(data),
            Control::Server(input, _) => input.read(data),
            #[cfg(test)]
            Control::Fixture(input) => input.read(data),
        }
    }
}

impl Write for Connection {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match &mut self.control {
            Control::Client(ssh) => ssh.get_mut().write(data),
            Control::Server(_, out) => out.write(data),
            #[cfg(test)]
            Control::Fixture(_) => io::sink().write(data),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match &mut self.control {
            Control::Client(ssh) => ssh.get_mut().flush(),
            Control::Server(_, out) => out.flush(),
            #[cfg(test)]
            Control::Fixture(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unopened_direct_connection_falls_back_to_ssh() {
        for code in [
            libc::EHOSTUNREACH,
            libc::ENETUNREACH,
            libc::ECONNREFUSED,
            libc::ETIMEDOUT,
        ] {
            assert!(unreachable(&io::Error::from_raw_os_error(code)));
        }
        assert!(!unreachable(&io::ErrorKind::Interrupted.into()));
        assert!(!unreachable(&io::Error::other(
            "unexpected Thunderbolt endpoints"
        )));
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
