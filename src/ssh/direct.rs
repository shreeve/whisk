//! A single-use TLS 1.3 payload connection bound to the authenticated SSH
//! session. SSH supplies the trust anchor and verifies the TLS exporter.
use super::bridge::Bridge;
use super::*;
use crate::job::Cancellation;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;

const NAME: &str = "whisk.invalid";
const SETUP: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum Mode {
    Ssh = 0,
    Auto = 1,
    Direct = 2,
}

impl Mode {
    pub fn configured() -> io::Result<Self> {
        match env::var("WHISK_TRANSPORT").as_deref() {
            Err(_) | Ok("auto") => Ok(Self::Auto),
            Ok("ssh") => Ok(Self::Ssh),
            Ok("direct") => Ok(Self::Direct),
            _ => Err(io::Error::other(
                "WHISK_TRANSPORT must be auto, ssh or direct",
            )),
        }
    }

    pub fn parse(byte: u8) -> io::Result<Self> {
        match byte {
            0 => Ok(Self::Ssh),
            1 => Ok(Self::Auto),
            2 => Ok(Self::Direct),
            _ => Err(io::Error::other("invalid transport request")),
        }
    }

    fn eligible(self, ip: Ipv4Addr) -> bool {
        self != Self::Ssh
            && (ip.is_link_local()
                || (self == Self::Direct && (ip.is_private() || ip.is_loopback())))
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.cipher_suites =
        vec![rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256];
    Arc::new(provider)
}

pub struct Pipe {
    tls: Connection,
    socket: Arc<TcpStream>,
    bridge: bool,
}

impl Pipe {
    fn handshake(mut tls: Connection, socket: Arc<TcpStream>) -> io::Result<(Self, [u8; 32])> {
        socket.set_nonblocking(false)?;
        socket.set_nodelay(true)?;
        let deadline = Instant::now() + SETUP;
        while tls.is_handshaking() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            socket.set_read_timeout(Some(left))?;
            socket.set_write_timeout(Some(left))?;
            flush_tls(&mut tls, &socket)?;
            if tls.read_tls(&mut socket.as_ref())? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            tls.process_new_packets().map_err(io::Error::other)?;
        }
        flush_tls(&mut tls, &socket)?;
        let binding = tls
            .export_keying_material([0; 32], b"EXPORTER-Channel-Binding", Some(&[]))
            .map_err(io::Error::other)?;
        socket.set_read_timeout(Some(IDLE))?;
        socket.set_write_timeout(Some(IDLE))?;
        tls.set_buffer_limit(Some(MIB));
        Ok((
            Self {
                tls,
                socket,
                bridge: false,
            },
            binding,
        ))
    }

    /// Release a peer that still waits on this connection.
    pub fn socket(&self) -> Arc<TcpStream> {
        self.socket.clone()
    }

    pub fn transport(&self) -> io::Result<Transport> {
        Ok(if self.bridge {
            Transport::Thunderbolt(
                self.socket.local_addr()?.ip(),
                self.socket.peer_addr()?.ip(),
            )
        } else {
            Transport::Direct
        })
    }
    fn connect(
        addr: SocketAddr,
        cert: Vec<u8>,
        bridge: Option<&Bridge>,
        cancel: Option<&Cancellation>,
    ) -> io::Result<(Self, [u8; 32])> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(cert))
            .map_err(io::Error::other)?;
        let config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let tls = ClientConnection::new(Arc::new(config), NAME.try_into().unwrap())
            .map_err(io::Error::other)?;
        let socket = match bridge {
            Some(b) => b.connect(addr, SETUP)?,
            None => TcpStream::connect_timeout(&addr, SETUP)?,
        };
        let socket = Arc::new(socket);
        if let Some(cancel) = cancel {
            cancel.watch(&socket)?;
        }
        let (mut pipe, id) = Self::handshake(tls.into(), socket)?;
        pipe.bridge = bridge.is_some();
        Ok((pipe, id))
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut socket = self.socket.as_ref();
        match &mut self.tls {
            Connection::Server(c) => rustls::Stream::new(c, &mut socket).read(buf),
            Connection::Client(c) => rustls::Stream::new(c, &mut socket).read(buf),
        }
    }
}

fn flush_tls(tls: &mut Connection, mut socket: &TcpStream) -> io::Result<()> {
    while tls.wants_write() {
        if tls.write_tls(&mut socket)? == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
    }
    Ok(())
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.tls.writer().write(buf)?;
        self.flush()?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        flush_tls(&mut self.tls, &self.socket)
    }
}

struct Offer {
    listener: TcpListener,
    expected: Option<Ipv4Addr>,
    config: Arc<ServerConfig>,
    cert: CertificateDer<'static>,
}

impl Offer {
    fn new(ip: Ipv4Addr) -> io::Result<Self> {
        Self::from_listener(TcpListener::bind((ip, 0))?, None)
    }
    fn from_listener(listener: TcpListener, expected: Option<Ipv4Addr>) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let id =
            rcgen::generate_simple_self_signed(vec![NAME.to_owned()]).map_err(io::Error::other)?;
        let key = PrivatePkcs8KeyDer::from(id.key_pair.serialize_der());
        let cert = id.cert.der().clone();
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key.into())
            .map_err(io::Error::other)?;
        config.send_tls13_tickets = 0;
        Ok(Self {
            listener,
            expected,
            config: Arc::new(config),
            cert,
        })
    }

    fn accept(self) -> io::Result<(Pipe, [u8; 32])> {
        let deadline = Instant::now() + SETUP;
        loop {
            match self.listener.accept() {
                Ok((socket, addr)) => {
                    if self.expected.is_some_and(|ip| addr.ip() != ip) {
                        return Err(io::Error::other("unexpected Thunderbolt peer"));
                    }
                    let tls = ServerConnection::new(self.config).map_err(io::Error::other)?;
                    let (mut pipe, id) = Pipe::handshake(tls.into(), Arc::new(socket))?;
                    pipe.bridge = self.expected.is_some();
                    return Ok((pipe, id));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => return Err(e),
            }
        }
    }
}

pub fn server(
    input: &mut impl Read,
    out: &mut impl Write,
    mode: Mode,
    large: bool,
) -> io::Result<Option<Pipe>> {
    if mode == Mode::Ssh {
        return Ok(None);
    }
    let client_ip = Ipv4Addr::from(wire::read::<4>(input)?);
    if !client_ip.is_unspecified() && (mode == Mode::Direct || large) {
        if let Some(offer) = Bridge::discover(None)
            .filter(|b| b.reaches(client_ip))
            .and_then(|b| Offer::from_listener(b.listen().ok()?, Some(client_ip)).ok())
        {
            return negotiate(input, out, Some(offer));
        }
    }
    let ip = env::var("SSH_CONNECTION")
        .ok()
        .and_then(|s| s.split_whitespace().nth(2)?.parse::<Ipv4Addr>().ok())
        .filter(|&ip| mode.eligible(ip) && (mode == Mode::Direct || large));
    let offer = ip.and_then(|addr| Offer::new(addr).ok());
    negotiate(input, out, offer)
}

fn negotiate(
    input: &mut impl Read,
    out: &mut impl Write,
    offer: Option<Offer>,
) -> io::Result<Option<Pipe>> {
    let Some(offer) = offer else {
        out.write_all(&[0; 2])?;
        out.flush()?;
        return Ok(None);
    };
    let SocketAddr::V4(addr) = offer.listener.local_addr()? else {
        return Err(io::Error::other("expected IPv4 listener"));
    };
    out.write_all(&addr.port().to_be_bytes())?;
    out.write_all(&addr.ip().octets())?;
    out.write_all(&[u8::from(offer.expected.is_some())])?;
    out.write_all(&(offer.cert.len() as u16).to_be_bytes())?;
    out.write_all(&offer.cert)?;
    out.flush()?;
    if wire::read::<1>(input)? != [1] {
        return Ok(None);
    }
    let result = offer.accept();
    // The TLS peer must also control the SSH session. Never send payload
    // before both endpoints have agreed on the binding and transport.
    let pipe = if wire::read::<1>(input)? == [1] {
        let peer = wire::read::<32>(input)?;
        result
            .ok()
            .and_then(|(pipe, binding)| (peer == binding).then_some(pipe))
    } else {
        None
    };
    out.write_all(&[u8::from(pipe.is_some())])?;
    out.flush()?;
    Ok(pipe)
}

pub fn client(
    ssh: &mut (impl Read + Write),
    mode: Mode,
    host: &str,
    bridge: Option<&Bridge>,
) -> io::Result<Option<Pipe>> {
    connect(ssh, mode, host, bridge, None)
}

// A reviewed job can pin the exact cable endpoint. Check it before dialing,
// even when SSH was opened through a pre-existing multiplexed login.
pub(super) fn pinned(
    ssh: &mut (impl Read + Write),
    bridge: &Bridge,
    peer: Ipv4Addr,
    cancel: &Cancellation,
) -> io::Result<Pipe> {
    connect(ssh, Mode::Direct, "", Some(bridge), Some((peer, cancel)))?
        .ok_or_else(|| io::Error::other("verified Thunderbolt connection unavailable"))
}

fn connect(
    ssh: &mut (impl Read + Write),
    mode: Mode,
    host: &str,
    bridge: Option<&Bridge>,
    pinned: Option<(Ipv4Addr, &Cancellation)>,
) -> io::Result<Option<Pipe>> {
    if mode == Mode::Ssh {
        return Ok(None);
    }
    let port = u16::from_be_bytes(wire::read(ssh)?);
    if port == 0 {
        return Ok(None);
    }
    let ip = Ipv4Addr::from(wire::read::<4>(ssh)?);
    let addr = SocketAddr::from((ip, port));
    let kind = wire::read::<1>(ssh)?[0];
    let mut cert = vec![0; u16::from_be_bytes(wire::read(ssh)?) as usize];
    ssh.read_exact(&mut cert)?;
    // Do not let the remote helper redirect us to a different machine.
    let target = host.rsplit('@').next().unwrap();
    let allowed = match kind {
        0 if pinned.is_none() => {
            mode.eligible(ip)
                && (target, port)
                    .to_socket_addrs()
                    .is_ok_and(|mut ips| ips.any(|a| a == addr))
        }
        1 => pinned.map_or(true, |(peer, _)| peer == ip) && bridge.is_some_and(|b| b.reaches(ip)),
        _ => false,
    };
    if port < 1024 || !allowed {
        ssh.write_all(&[0])?;
        return Ok(None);
    }
    ssh.write_all(&[1])?;
    let result = Pipe::connect(
        addr,
        cert,
        bridge.filter(|_| kind == 1),
        pinned.map(|(_, cancel)| cancel),
    );
    ssh.write_all(&[u8::from(result.is_ok())])?;
    match &result {
        Ok((_, binding)) => ssh.write_all(binding)?,
        // The peer keeps listening until its deadline. Don't wait for it.
        Err(_) if pinned.is_some() => return result.map(|_| None),
        Err(_) => {}
    }
    let accepted = wire::read::<1>(ssh)? == [1];
    match result {
        Ok((pipe, _)) if accepted => Ok(Some(pipe)),
        Err(e) if mode == Mode::Direct => Err(e),
        Err(e) if kind == 1 => {
            eprintln!("whisk: Thunderbolt connection failed ({e}), using SSH");
            Ok(None)
        }
        _ => Ok(None),
    }
}

// TLS close_notify delimits one archive. Completion counts stay on SSH.
impl Pipe {
    pub fn transmit(
        mut self,
        source: &Source,
        control: &mut impl Write,
        progress: impl FnMut(u64),
    ) -> io::Result<sender::Sent> {
        let sent = ENCODER.send(source, Progress(&mut self, 0, progress))?;
        self.tls.send_close_notify();
        self.flush()?;
        wire::counts(control, sent.entries, sent.bytes)?;
        control.flush()?;
        Ok(sent)
    }

    pub fn prepare(
        self,
        stage: &Path,
        control: &mut impl Read,
        filters: &Filters,
        progress: impl FnMut(u64),
    ) -> io::Result<(receiver::Prepared, u64)> {
        // Decrypt the next blocks while the receiver writes the current one.
        // If the decoder stops first, wake a blocked network read before join.
        let cancel = self.socket.try_clone()?;
        // At 4 GB/s a 2.10 MB queue covers half a millisecond of disk stalls.
        // Give a verified Thunderbolt receiver about 16 ms of headroom.
        let (tx, mut rx) = if self.bridge {
            ring::pipe(64, MIB)
        } else {
            ring::pipe(8, 256 * 1024)
        };
        let (received, bytes) = thread::scope(|scope| -> io::Result<_> {
            let reader = scope.spawn(move || tx.pump(self));
            let prepared = receiver::receive(&mut rx, stage, WRITERS, filters, progress);
            let bytes = rx.bytes;
            drop(rx);
            if prepared.is_err() {
                let _ = cancel.shutdown(std::net::Shutdown::Both);
            }
            let network = reader
                .join()
                .map_err(|_| io::Error::other("TLS reader panicked"))?;
            let received = prepared?;
            network?;
            Ok((received, bytes))
        })?;
        wire::verify(control, received.entries, bytes)?;
        Ok((received, bytes))
    }
}

struct Progress<'a, F>(&'a mut Pipe, u64, F);
impl<F: FnMut(u64)> Write for Progress<'_, F> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.0.write(data)?;
        self.1 += n as u64;
        (self.2)(self.1);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn automatic_selection_is_limited_to_link_local() {
        assert!(Mode::Auto.eligible(Ipv4Addr::new(169, 254, 1, 1)));
        for ip in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 0, 1)] {
            assert!(!Mode::Auto.eligible(ip));
            assert!(Mode::Direct.eligible(ip));
        }
        assert!(!Mode::Direct.eligible(Ipv4Addr::new(203, 0, 113, 2)));
        assert!(!Mode::Ssh.eligible(Ipv4Addr::LOCALHOST));
    }

    fn exchange(offer: Offer, controller: impl FnOnce(UnixStream)) -> bool {
        let (a, mut b) = UnixStream::pair().unwrap();
        thread::scope(|scope| {
            let remote = scope.spawn(move || {
                negotiate(&mut b.try_clone().unwrap(), &mut b, Some(offer))
                    .unwrap()
                    .is_some()
            });
            controller(a);
            remote.join().unwrap()
        })
    }

    #[test]
    fn certificate_substitution_rejects_the_direct_connection() {
        let mut offer = Offer::new(Ipv4Addr::LOCALHOST).unwrap();
        offer.cert = Offer::new(Ipv4Addr::LOCALHOST).unwrap().cert;
        assert!(!exchange(offer, |mut ssh| {
            assert!(client(&mut ssh, Mode::Direct, "127.0.0.1", None).is_err());
        }));
    }

    #[test]
    fn mismatched_destination_never_dials_the_offered_address() {
        let offer = Offer::new(Ipv4Addr::LOCALHOST).unwrap();
        assert!(!exchange(offer, |mut ssh| {
            assert!(client(&mut ssh, Mode::Direct, "127.0.0.2", None)
                .unwrap()
                .is_none());
        }));
    }

    #[test]
    fn wrong_session_binding_never_authorizes_a_tls_client() {
        let offer = Offer::new(Ipv4Addr::LOCALHOST).unwrap();
        assert!(!exchange(offer, |mut ssh| {
            let port = u16::from_be_bytes(wire::read(&mut ssh).unwrap());
            let ip = Ipv4Addr::from(wire::read::<4>(&mut ssh).unwrap());
            assert_eq!(wire::read::<1>(&mut ssh).unwrap(), [0]);
            let mut cert = vec![0; u16::from_be_bytes(wire::read(&mut ssh).unwrap()) as usize];
            ssh.read_exact(&mut cert).unwrap();
            ssh.write_all(&[1]).unwrap();
            let (_pipe, mut binding) = Pipe::connect((ip, port).into(), cert, None, None).unwrap();
            binding[0] ^= 1;
            ssh.write_all(&[1]).unwrap();
            ssh.write_all(&binding).unwrap();
            assert_eq!(wire::read::<1>(&mut ssh).unwrap(), [0]);
        }));
    }

    #[test]
    fn cancel_stalled_tls_reads_and_writes() -> io::Result<()> {
        for write in [false, true] {
            let cancel = Cancellation::default();
            let offer = Offer::new(Ipv4Addr::LOCALHOST)?;
            let addr = offer.listener.local_addr()?;
            let cert = offer.cert.to_vec();
            let server = thread::spawn(move || offer.accept());
            let (mut client, _) = Pipe::connect(addr, cert, None, Some(&cancel))?;
            let (_server, _) = server.join().unwrap()?;
            // Keep the peer idle and bound the test if cancellation regresses.
            socket2::SockRef::from(client.socket.as_ref()).set_send_buffer_size(8192)?;
            client.socket.set_read_timeout(Some(SETUP))?;
            client.socket.set_write_timeout(Some(SETUP))?;
            let buf = vec![0; 8 * MIB];
            thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(100));
                    cancel.cancel();
                });
                let start = Instant::now();
                let result = if write {
                    client.write_all(&buf)
                } else {
                    client.read_exact(&mut [0])
                };
                assert!(cancel.check().is_err());
                assert!(start.elapsed() < Duration::from_secs(1));
                assert_ne!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            });
        }
        Ok(())
    }

    #[test]
    fn accepted_socket_keeps_the_negotiated_route_for_pushes() {
        for expected in [None, Some(Ipv4Addr::LOCALHOST)] {
            let mut offer = Offer::new(Ipv4Addr::LOCALHOST).unwrap();
            offer.expected = expected;
            let addr = offer.listener.local_addr().unwrap();
            let cert = offer.cert.to_vec();
            thread::scope(|scope| {
                let reader = scope.spawn(move || offer.accept().unwrap());
                let (_client, id) = Pipe::connect(addr, cert, None, None).unwrap();
                let (server, peer) = reader.join().unwrap();
                assert_eq!(id, peer);
                assert_eq!(server.bridge, expected.is_some());
            });
        }
    }

    #[test]
    fn complete_archive_and_matching_counts_still_require_tls_close_notify() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("data");
        fs::write(&file, b"test").unwrap();
        let offer = Offer::new(Ipv4Addr::LOCALHOST).unwrap();
        let addr = offer.listener.local_addr().unwrap();
        let cert = offer.cert.to_vec();
        thread::scope(|scope| {
            let reader = scope.spawn(move || offer.accept().unwrap());
            let (mut client, id) = Pipe::connect(addr, cert, None, None).unwrap();
            let (server, peer) = reader.join().unwrap();
            assert_eq!(id, peer);
            let source = Source {
                disk: &file,
                member: Path::new(ROOT),
                staging_name: None,
                filters: None,
            };
            let sent = ENCODER.send(&source, &mut client).unwrap();
            drop(client);
            let mut counts = Vec::new();
            wire::counts(&mut counts, sent.entries, sent.bytes).unwrap();
            assert!(server
                .prepare(
                    tmp.path(),
                    &mut counts.as_slice(),
                    &Filters::default(),
                    |_| {}
                )
                .is_err());
        });
    }
}
