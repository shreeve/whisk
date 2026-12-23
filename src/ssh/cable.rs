//! A single-use TLS 1.3 connection for file data over a Thunderbolt cable. SSH
//! supplies its certificate and checks that both ends share one TLS session.
use super::bridge::Bridge;
use super::wire;
use crate::job::Cancellation;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore, ServerConfig, ServerConnection,
};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const NAME: &str = "whisk.invalid";
const SETUP: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(120);

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.cipher_suites =
        vec![rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256];
    Arc::new(provider)
}

pub(super) struct Pipe {
    tls: Connection,
    socket: Arc<TcpStream>,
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
        tls.set_buffer_limit(Some(1 << 20));
        Ok((Self { tls, socket }, binding))
    }

    /// Release a peer that still waits on this connection.
    pub(super) fn socket(&self) -> Arc<TcpStream> {
        self.socket.clone()
    }

    fn connect(
        addr: SocketAddr,
        cert: Vec<u8>,
        bridge: Option<&Bridge>,
        cancel: &Cancellation,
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
        cancel.watch(&socket)?;
        Self::handshake(tls.into(), socket)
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
    expected: Ipv4Addr,
    config: Arc<ServerConfig>,
    cert: CertificateDer<'static>,
}

impl Offer {
    fn new(listener: TcpListener, expected: Ipv4Addr) -> io::Result<Self> {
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
                    if addr.ip() != self.expected {
                        return Err(io::Error::other("unexpected Thunderbolt peer"));
                    }
                    let tls = ServerConnection::new(self.config).map_err(io::Error::other)?;
                    return Pipe::handshake(tls.into(), Arc::new(socket));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// Offer the cable to a client that names its own end of it. None means that
/// this computer has no such cable, and the data stays on SSH.
pub(super) fn server(input: &mut impl Read, out: &mut impl Write) -> io::Result<Option<Pipe>> {
    let client = Ipv4Addr::from(wire::read::<4>(input)?);
    let offer = Bridge::discover(None)
        .filter(|b| b.reaches(client))
        .and_then(|b| Offer::new(b.listen().ok()?, client).ok());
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

/// Take up the other computer's offer. `None` leaves both ends on SSH. An
/// error means that the connection was tried, so this session is of no use.
pub(super) fn client(
    ssh: &mut (impl Read + Write),
    bridge: Option<&Bridge>,
    allowed: impl Fn(Ipv4Addr) -> bool,
    cancel: &Cancellation,
) -> io::Result<Option<Pipe>> {
    let port = u16::from_be_bytes(wire::read(ssh)?);
    if port == 0 {
        return Ok(None);
    }
    let ip = Ipv4Addr::from(wire::read::<4>(ssh)?);
    let mut cert = vec![0; u16::from_be_bytes(wire::read(ssh)?) as usize];
    ssh.read_exact(&mut cert)?;
    // Do not let the helper send us to a different computer.
    if port < 1024 || !allowed(ip) {
        ssh.write_all(&[0])?;
        return Ok(None);
    }
    ssh.write_all(&[1])?;
    // On failure the other end listens until its deadline. Don't wait for it.
    let (pipe, binding) = Pipe::connect((ip, port).into(), cert, bridge, cancel)?;
    ssh.write_all(&[1])?;
    ssh.write_all(&binding)?;
    match wire::read::<1>(ssh)? {
        [1] => Ok(Some(pipe)),
        _ => Err(io::Error::other("the direct connection was not accepted")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    const HOME: Ipv4Addr = Ipv4Addr::LOCALHOST;

    fn offer() -> Offer {
        Offer::new(TcpListener::bind((HOME, 0)).unwrap(), HOME).unwrap()
    }

    fn exchange(offer: Offer, controller: impl FnOnce(UnixStream)) -> bool {
        let (a, mut b) = UnixStream::pair().unwrap();
        thread::scope(|scope| {
            let remote = scope.spawn(move || {
                let agreed = negotiate(&mut b.try_clone().unwrap(), &mut b, Some(offer));
                matches!(agreed, Ok(Some(_)))
            });
            controller(a);
            remote.join().unwrap()
        })
    }

    #[test]
    fn certificate_substitution_rejects_the_direct_connection() {
        let mut offer = offer();
        offer.cert = self::offer().cert;
        assert!(!exchange(offer, |mut ssh| {
            assert!(client(&mut ssh, None, |ip| ip == HOME, &Cancellation::default()).is_err());
        }));
    }

    #[test]
    fn wrong_session_binding_never_authorizes_a_tls_client() {
        let offer = offer();
        assert!(!exchange(offer, |mut ssh| {
            let port = u16::from_be_bytes(wire::read(&mut ssh).unwrap());
            let ip = Ipv4Addr::from(wire::read::<4>(&mut ssh).unwrap());
            let mut cert = vec![0; u16::from_be_bytes(wire::read(&mut ssh).unwrap()) as usize];
            ssh.read_exact(&mut cert).unwrap();
            ssh.write_all(&[1]).unwrap();
            let (_pipe, mut binding) =
                Pipe::connect((ip, port).into(), cert, None, &Cancellation::default()).unwrap();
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
            let offer = offer();
            let addr = offer.listener.local_addr()?;
            let cert = offer.cert.to_vec();
            let server = thread::spawn(move || offer.accept());
            let (mut client, _) = Pipe::connect(addr, cert, None, &cancel)?;
            let (_server, _) = server.join().unwrap()?;
            // Keep the peer idle, and end the test even if cancellation fails.
            socket2::SockRef::from(client.socket.as_ref()).set_send_buffer_size(8192)?;
            client.socket.set_read_timeout(Some(SETUP))?;
            client.socket.set_write_timeout(Some(SETUP))?;
            let buf = vec![0; 8 << 20];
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
    fn an_unexpected_address_is_never_dialed() {
        assert!(!exchange(offer(), |mut ssh| {
            let result = client(&mut ssh, None, |ip| ip != HOME, &Cancellation::default());
            assert!(result.unwrap().is_none());
        }));
    }

    #[test]
    fn both_ends_agree_on_one_session() {
        assert!(exchange(offer(), |mut ssh| {
            let result = client(&mut ssh, None, |ip| ip == HOME, &Cancellation::default());
            assert!(result.unwrap().is_some());
        }));
    }
}
