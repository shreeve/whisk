//! Short-lived, private OpenSSH master. Extra sessions may only join this
//! login. They relay bytes to the peer over a private Unix socket.
use super::*;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tempfile::TempDir;

pub const MAX_WIDTH: u8 = 8;

fn private_dir() -> io::Result<TempDir> {
    tempfile::Builder::new()
        .prefix("whisk-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
}

fn command() -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-T",
        "-a",
        "-x",
        "-oClearAllForwardings=yes",
        "-oRemoteCommand=none",
        "-oPermitLocalCommand=no",
        "-oForkAfterAuthentication=no",
        "-oControlPersist=no",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    cmd
}

pub struct Session {
    child: Child,
    tx: Option<ChildStdin>,
    rx: ChildStdout,
}

impl Session {
    fn start(cmd: &mut Command) -> io::Result<Self> {
        let mut child = cmd
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("starting ssh: {e}")))?;
        Ok(Self {
            tx: child.stdin.take(),
            rx: child.stdout.take().unwrap(),
            child,
        })
    }

    // On a failed push, SSH can still carry the receiver's explanation.
    // Bound the read even if the remote helper is hung or disconnected.
    pub fn push_error(&mut self, original: io::Error) -> io::Error {
        use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, WouldBlock};
        use rustix::fs::{fcntl_setfl, OFlags};
        if !matches!(
            original.kind(),
            BrokenPipe | ConnectionAborted | ConnectionReset
        ) || fcntl_setfl(&self.rx, OFlags::NONBLOCK).is_err()
        {
            return original;
        }
        self.tx.take();
        let until = Instant::now() + Duration::from_secs(2);
        struct Reply<'a>(&'a mut ChildStdout, Instant);
        impl Read for Reply<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                loop {
                    match self.0.read(buf) {
                        Err(e) if e.kind() == WouldBlock && Instant::now() < self.1 => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        result => return result,
                    }
                }
            }
        }
        let mut reply = Reply(&mut self.rx, until);
        wire::expect(&mut reply, b"FAIL")
            .and_then(|_| wire::failure(&mut reply))
            .unwrap_or(original)
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.tx.take();
        if self.rx.read(&mut [0])? != 0 {
            return Err(io::Error::other("unexpected trailing SSH output"));
        }
        let status = self.child.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!("ssh exited with {status}")));
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.tx.take();
        // A failed data socket can close before ssh delivers the remote
        // diagnostic on stderr. Give it a bounded chance to drain on error.
        let deadline = Instant::now() + Duration::from_millis(250);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Read for Session {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.rx.read(buf)
    }
}
impl Write for Session {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx.as_mut().unwrap().write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Login {
    dir: Option<TempDir>,
    host: String,
}

impl Login {
    pub fn open(host: &str, multi: bool, control: Option<&Path>) -> io::Result<(Self, Session)> {
        let client = if control.is_some() {
            concat!("pairsync/", env!("CARGO_PKG_VERSION"))
        } else {
            "standalone"
        };
        Self::start(host, multi, control, client)
    }

    pub(super) fn start(
        host: &str,
        multi: bool,
        control: Option<&Path>,
        client: &'static str,
    ) -> io::Result<(Self, Session)> {
        use std::io::IsTerminal;
        // Keep both Unix socket paths under the macOS length limit.
        let dir = multi.then(private_dir).transpose()?;
        let mut cmd = command();
        if let Some(path) = control {
            if !path.is_absolute() || multi || path.as_os_str().as_bytes().contains(&b'%') {
                return Err(io::Error::other("invalid SSH control socket"));
            }
            // Refuse a new login if the pinned master went away.
            cmd.args(["-F", "/dev/null", "-S"]).arg(path).args([
                "-oControlMaster=no",
                "-oBatchMode=yes",
                "-oProxyCommand=/usr/bin/false",
            ]);
        } else if let Some(tmp) = &dir {
            cmd.args(["-M", "-S"]).arg(tmp.path().join("master"));
        }
        if client == engine::PROTOCOL {
            cmd.args(["-oStrictHostKeyChecking=yes", "-oBatchMode=yes"]);
            if control.is_none() {
                cmd.args(["-oControlMaster=no", "-S", "none"]);
            }
        } else if !io::stdin().is_terminal() {
            cmd.arg("-oBatchMode=yes");
        }
        let script = include_str!("bootstrap.sh").replace('\'', "'\\''");
        // PairSync pins a verified master and always uses direct transport.
        // Give each bundled CLI its own peer, independent of standalone updates.
        let command = format!("exec /bin/sh -c '{script}' whisk '{client}'");
        let session = Session::start(cmd.args(["--", host, &command]))?;
        Ok((
            Self {
                dir,
                host: host.into(),
            },
            session,
        ))
    }

    pub fn join(&self, socket: &Path, push: bool, width: u8) -> io::Result<Vec<Session>> {
        let Some(dir) = &self.dir else {
            return Ok(Vec::new());
        };
        // Start the passengers together, then collect their readiness replies.
        let mut sessions = Vec::new();
        for i in 1..width {
            let mut child =
                Session::start(command().arg("-S").arg(dir.path().join("master")).args([
                    "-oControlMaster=no",
                    "-oBatchMode=yes",
                    "-oProxyCommand=/usr/bin/false",
                    "--",
                    &self.host,
                    r#"exec "$HOME/.local/bin/whisk" --whisk-channel"#,
                ]))?;
            wire::path(&mut child, socket.as_os_str())?;
            child.write_all(&[i, u8::from(push)])?;
            sessions.push(child);
        }
        for session in &mut sessions {
            wire::expect(session, b"JOIN")?;
        }
        Ok(sessions)
    }
}

pub struct Listener {
    socket: UnixListener,
    dir: TempDir,
}

impl Listener {
    pub fn open() -> io::Result<Self> {
        let dir = private_dir()?;
        let socket = UnixListener::bind(dir.path().join("join"))?;
        Ok(Self { socket, dir })
    }
    pub fn path(&self) -> PathBuf {
        self.dir.path().join("join")
    }
    pub fn accept(self, width: u8) -> io::Result<Vec<UnixStream>> {
        // All sessions have already connected before the controller confirms.
        self.socket.set_nonblocking(true)?;
        let mut lanes = Vec::new();
        for _ in 1..width {
            let (mut stream, _) = self.socket.accept()?;
            stream.set_nonblocking(false)?;
            lanes.push((wire::read::<1>(&mut stream)?[0], stream));
        }
        lanes.sort_by_key(|p| p.0);
        if !lanes.iter().map(|p| p.0).eq(1..width) {
            return Err(io::Error::other("invalid SSH channel order"));
        }
        Ok(lanes.into_iter().map(|p| p.1).collect())
    }
}

pub fn relay() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let path = wire::get_path(&mut input)?;
    let [id, push] = wire::read(&mut input)?;
    let mut socket = UnixStream::connect(path)?;
    socket.write_all(&[id])?;
    output.write_all(b"JOIN")?;
    output.flush()?;
    if push == 1 {
        // The main session reports the receiver's reason for closing a lane.
        if let Err(e) = io::copy(&mut input, &mut socket) {
            if !matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            ) {
                return Err(e);
            }
        }
    } else {
        io::copy(&mut socket, &mut output)?;
        output.flush()?;
    }
    Ok(())
}
