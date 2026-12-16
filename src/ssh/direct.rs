//! A single-use TLS 1.3 payload connection bound to the authenticated SSH
//! session. SSH supplies the trust anchor and verifies the TLS exporter.
use super::*;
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
    socket: TcpStream,
}

impl Pipe {
    fn handshake(mut tls: Connection, mut socket: TcpStream) -> io::Result<(Self, [u8; 32])> {
        socket.set_nonblocking(false)?;
        socket.set_nodelay(true)?;
        let deadline = Instant::now() + SETUP;
        while tls.is_handshaking() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            socket.set_read_timeout(Some(left))?;
            socket.set_write_timeout(Some(left))?;
            flush_tls(&mut tls, &mut socket)?;
            if tls.read_tls(&mut socket)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            tls.process_new_packets().map_err(io::Error::other)?;
        }
        flush_tls(&mut tls, &mut socket)?;
        let binding = tls
            .export_keying_material([0; 32], b"EXPORTER-Channel-Binding", Some(&[]))
            .map_err(io::Error::other)?;
        socket.set_read_timeout(Some(IDLE))?;
        socket.set_write_timeout(Some(IDLE))?;
        tls.set_buffer_limit(Some(MIB));
        Ok((Self { tls, socket }, binding))
    }

    fn connect(addr: SocketAddr, cert: Vec<u8>) -> io::Result<(Self, [u8; 32])> {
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
        Self::handshake(tls.into(), TcpStream::connect_timeout(&addr, SETUP)?)
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.tls {
            Connection::Server(c) => rustls::Stream::new(c, &mut self.socket).read(buf),
            Connection::Client(c) => rustls::Stream::new(c, &mut self.socket).read(buf),
        }
    }
}

fn flush_tls(tls: &mut Connection, socket: &mut TcpStream) -> io::Result<()> {
    while tls.wants_write() {
        if tls.write_tls(socket)? == 0 {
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
        flush_tls(&mut self.tls, &mut self.socket)
    }
}

struct Offer {
    listener: TcpListener,
    config: Arc<ServerConfig>,
    cert: CertificateDer<'static>,
}

impl Offer {
    fn new(ip: Ipv4Addr) -> io::Result<Self> {
        let listener = TcpListener::bind((ip, 0))?;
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
            config: Arc::new(config),
            cert,
        })
    }

    fn accept(self) -> io::Result<(Pipe, [u8; 32])> {
        let deadline = Instant::now() + SETUP;
        loop {
            match self.listener.accept() {
                Ok((socket, _)) => {
                    let tls = ServerConnection::new(self.config).map_err(io::Error::other)?;
                    return Pipe::handshake(tls.into(), socket);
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

pub fn client(ssh: &mut (impl Read + Write), mode: Mode, host: &str) -> io::Result<Option<Pipe>> {
    if mode == Mode::Ssh {
        return Ok(None);
    }
    let port = u16::from_be_bytes(wire::read(ssh)?);
    if port == 0 {
        return Ok(None);
    }
    let ip = Ipv4Addr::from(wire::read::<4>(ssh)?);
    let addr = SocketAddr::from((ip, port));
    let mut cert = vec![0; u16::from_be_bytes(wire::read(ssh)?) as usize];
    ssh.read_exact(&mut cert)?;
    // Do not let the remote helper redirect us to a different machine.
    let target = host.rsplit('@').next().unwrap();
    if port < 1024
        || !mode.eligible(ip)
        || !(target, port)
            .to_socket_addrs()
            .is_ok_and(|mut ips| ips.any(|a| a == addr))
    {
        ssh.write_all(&[0])?;
        return Ok(None);
    }
    ssh.write_all(&[1])?;
    let result = Pipe::connect(addr, cert);
    ssh.write_all(&[u8::from(result.is_ok())])?;
    if let Ok((_, binding)) = &result {
        ssh.write_all(binding)?;
    }
    let accepted = wire::read::<1>(ssh)? == [1];
    match result {
        Ok((pipe, _)) if accepted => Ok(Some(pipe)),
        Err(e) if mode == Mode::Direct => Err(e),
        _ => Ok(None),
    }
}

// TLS close_notify delimits one archive. Completion counts stay on SSH.
impl Pipe {
    pub fn transmit(
        mut self,
        src: &Path,
        stage: &Path,
        control: &mut impl Write,
        progress: impl FnMut(u64),
    ) -> io::Result<sender::Sent> {
        let source = Source {
            disk: src,
            member: Path::new(ROOT),
            staging_name: stage.file_name(),
        };
        let sent = ENCODER.send(&source, Progress(&mut self, 0, progress))?;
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
        progress: impl FnMut(u64),
    ) -> io::Result<(receiver::Prepared, u64)> {
        // Decrypt the next blocks while the receiver writes the current one.
        // If the decoder stops first, wake a blocked network read before join.
        let cancel = self.socket.try_clone()?;
        let (tx, mut rx) = ring::pipe(8, 256 * 1024);
        let (received, bytes) = thread::scope(|scope| -> io::Result<_> {
            let reader = scope.spawn(move || tx.pump(self));
            let prepared = receiver::receive(&mut rx, stage, WRITERS, progress);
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
            assert!(client(&mut ssh, Mode::Direct, "127.0.0.1").is_err());
        }));
    }

    #[test]
    fn mismatched_destination_never_dials_the_offered_address() {
        let offer = Offer::new(Ipv4Addr::LOCALHOST).unwrap();
        assert!(!exchange(offer, |mut ssh| {
            assert!(client(&mut ssh, Mode::Direct, "127.0.0.2")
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
            let mut cert = vec![0; u16::from_be_bytes(wire::read(&mut ssh).unwrap()) as usize];
            ssh.read_exact(&mut cert).unwrap();
            ssh.write_all(&[1]).unwrap();
            let (_pipe, mut binding) = Pipe::connect((ip, port).into(), cert).unwrap();
            binding[0] ^= 1;
            ssh.write_all(&[1]).unwrap();
            ssh.write_all(&binding).unwrap();
            assert_eq!(wire::read::<1>(&mut ssh).unwrap(), [0]);
        }));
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
            let (mut client, id) = Pipe::connect(addr, cert).unwrap();
            let (server, peer) = reader.join().unwrap();
            assert_eq!(id, peer);
            let source = Source {
                disk: &file,
                member: Path::new(ROOT),
                staging_name: None,
            };
            let sent = ENCODER.send(&source, &mut client).unwrap();
            drop(client);
            let mut counts = Vec::new();
            wire::counts(&mut counts, sent.entries, sent.bytes).unwrap();
            assert!(server
                .prepare(tmp.path(), &mut counts.as_slice(), |_| {})
                .is_err());
        });
    }
}
