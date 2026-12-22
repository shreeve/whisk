//! Short-lived, private OpenSSH master. Extra sessions may only join this
//! login. They relay bytes to the peer over a private Unix socket.
use super::*;
use crate::job::Cancellation;
use std::os::fd::AsRawFd;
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
    cancel: Option<Cancellation>,
}

impl Session {
    fn start(cmd: &mut Command) -> io::Result<Self> {
        let mut child = cmd
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("starting ssh: {e}")))?;
        let session = Self {
            tx: child.stdin.take(),
            rx: child.stdout.take().unwrap(),
            child,
            cancel: None,
        };
        // An embedded client can have the default SIGPIPE disposition. Keep
        // EPIPE local to this pipe without changing the host's signal handlers.
        #[cfg(target_os = "macos")]
        if let Some(tx) = &session.tx {
            // SAFETY: tx owns the live write descriptor through this call.
            if unsafe { libc::fcntl(tx.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(session)
    }

    // A mux master can retain both of the child's pipe ends. Killing the
    // passenger alone won't release a blocked read or a full-pipe write.
    pub(super) fn cancellable(&mut self, cancel: &Cancellation) -> io::Result<()> {
        use rustix::fs::{fcntl_setfl, OFlags};
        self.cancel = Some(cancel.clone());
        cancel.check()?;
        fcntl_setfl(&self.rx, OFlags::NONBLOCK)?;
        fcntl_setfl(self.tx.as_ref().unwrap(), OFlags::NONBLOCK)?;
        Ok(())
    }

    // On a failed push, SSH can still carry the receiver's explanation.
    // Bound the read even if the remote helper is hung or disconnected.
    pub fn push_error(&mut self, original: io::Error) -> io::Error {
        let Some(mut reply) = self.failure_reader(&original) else {
            return original;
        };
        wire::expect(&mut reply, b"FAIL")
            .and_then(|_| wire::failure(&mut reply))
            .unwrap_or(original)
    }

    pub(super) fn failure_reader(&mut self, error: &io::Error) -> Option<impl Read + '_> {
        use io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, WouldBlock};
        use rustix::fs::{fcntl_setfl, OFlags};
        if !matches!(
            error.kind(),
            BrokenPipe | ConnectionAborted | ConnectionReset
        ) {
            return None;
        }
        fcntl_setfl(&self.rx, OFlags::NONBLOCK).ok()?;
        self.tx.take();
        let until = Instant::now() + Duration::from_secs(2);
        struct Reply<'a>(&'a mut ChildStdout, Instant, Option<&'a Cancellation>);
        impl Read for Reply<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                loop {
                    if self.2.is_some_and(|cancel| cancel.check().is_err()) {
                        return Err(ConnectionAborted.into());
                    }
                    if Instant::now() >= self.1 {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    match self.0.read(buf) {
                        Err(e) if e.kind() == WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        result => return result,
                    }
                }
            }
        }
        Some(Reply(&mut self.rx, until, self.cancel.as_ref()))
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.tx.take();
        if self.read(&mut [0])? != 0 {
            return Err(io::Error::other("unexpected trailing SSH output"));
        }
        let status = if let Some(cancel) = &self.cancel {
            loop {
                cancel.check()?;
                if let Some(status) = self.child.try_wait()? {
                    break status;
                }
                thread::sleep(Duration::from_millis(2));
            }
        } else {
            self.child.wait()?
        };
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
        while matches!(self.child.try_wait(), Ok(None))
            && Instant::now() < deadline
            && !self.cancel.as_ref().is_some_and(|c| c.check().is_err())
        {
            thread::sleep(Duration::from_millis(5));
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn pipe_io<T: AsRawFd>(
    pipe: &mut T,
    cancel: Option<&Cancellation>,
    events: libc::c_short,
    mut transfer: impl FnMut(&mut T) -> io::Result<usize>,
) -> io::Result<usize> {
    let Some(cancel) = cancel else {
        return transfer(pipe);
    };
    loop {
        // read_exact, write_all, and read_line retry Interrupted indefinitely.
        cancel
            .check()
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionAborted, e))?;
        match transfer(pipe) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            result => return result,
        }
        let mut fd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: one live descriptor, borrowed until poll returns.
        if unsafe { libc::poll(&mut fd, 1, 50) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// One direction of a session, for a thread of its own.
pub(super) struct Half<'a, T>(&'a mut T, Option<&'a Cancellation>);

impl Read for Half<'_, ChildStdout> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        pipe_io(self.0, self.1, libc::POLLIN, |rx| rx.read(buf))
    }
}

impl Write for Half<'_, ChildStdin> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        pipe_io(self.0, self.1, libc::POLLOUT, |tx| tx.write(buf))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Session {
    pub(super) fn split(&mut self) -> (Half<'_, ChildStdout>, Half<'_, ChildStdin>) {
        let cancel = self.cancel.as_ref();
        (
            Half(&mut self.rx, cancel),
            Half(self.tx.as_mut().unwrap(), cancel),
        )
    }
}

impl Read for Session {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The write side may already be closed.
        Half(&mut self.rx, self.cancel.as_ref()).read(buf)
    }
}
impl Write for Session {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.split().1.write(buf)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn stalled(script: &str, cancel: &Cancellation) -> io::Result<Session> {
        let mut ssh = Session::start(
            Command::new("/bin/sh")
                .args(["-c", script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )?;
        ssh.cancellable(cancel)?;
        Ok(ssh)
    }

    fn cancel_during(cancel: &Cancellation, run: impl FnOnce() -> io::Result<()>) -> io::Error {
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(50));
                cancel.cancel();
            });
            let start = Instant::now();
            let result = run();
            assert!(start.elapsed() < Duration::from_secs(1));
            result.unwrap_err()
        })
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn closed_ssh_input_returns_broken_pipe_in_a_native_host() -> io::Result<()> {
        const CHILD: &str = "WHISK_TEST_NATIVE_SIGPIPE";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "ssh::channels::tests::closed_ssh_input_returns_broken_pipe_in_a_native_host",
                ])
                .env(CHILD, "1")
                .status()?;
            assert!(status.success(), "native caller exited with {status}");
            return Ok(());
        }
        // A Swift host does not run Rust's startup code that ignores SIGPIPE.
        // Change the disposition only in this isolated test process.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
        let mut ssh = stalled("exit 0", &Cancellation::default())?;
        assert!(ssh.child.wait()?.success());
        assert_eq!(
            ssh.write_all(b"payload").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        Ok(())
    }

    #[test]
    fn cancel_stalled_receiver_diagnostic() -> io::Result<()> {
        let cancel = Cancellation::default();
        let mut ssh = stalled("exec <&-; exec sleep 3", &cancel)?;
        let mut reply = ssh
            .failure_reader(&io::ErrorKind::BrokenPipe.into())
            .unwrap();
        let error = cancel_during(&cancel, || reply.read_exact(&mut [0]));
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        Ok(())
    }

    #[test]
    fn cancel_stalled_ssh_pipes_held_by_master() -> io::Result<()> {
        for write in [false, true] {
            let cancel = Cancellation::default();
            let mut ssh = stalled("exec sleep 3", &cancel)?;
            // Give the passenger pipes held by an independent, live process.
            let mut master = stalled("exit 0", &Cancellation::default())?;
            std::mem::swap(&mut ssh.child, &mut master.child);
            ssh.child.wait()?;
            let error = cancel_during(&cancel, move || {
                if write {
                    ssh.write_all(&vec![0; 4 * MIB])
                } else {
                    ssh.read_exact(&mut [0])
                }
            });
            assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
            assert!(master.child.try_wait()?.is_none());
            master.child.kill()?;
        }
        Ok(())
    }

    #[test]
    fn cancel_stalled_ssh_finish_after_eof() -> io::Result<()> {
        let cancel = Cancellation::default();
        let mut ssh = stalled("exec >&-; exec sleep 3", &cancel)?;
        assert_eq!(ssh.read(&mut [0])?, 0);
        assert!(ssh.child.try_wait()?.is_none());
        let error = cancel_during(&cancel, || ssh.finish());
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        Ok(())
    }
}
