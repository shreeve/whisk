//! One `ssh` process, with cancellable pipes to the other end.
use super::PROTOCOL;
use crate::job::Cancellation;
use std::io::{self, IsTerminal, Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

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
        "-oControlMaster=no",
        "-oControlPersist=no",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    cmd
}

pub(super) struct Session {
    child: Child,
    tx: Option<ChildStdin>,
    rx: ChildStdout,
    cancel: Option<Cancellation>,
}

impl Session {
    /// Log in, or join the caller's own login, and start the bootstrap script.
    /// `via` is another address of the same computer, and the name of its key.
    pub(super) fn open(
        host: &str,
        control: Option<&Path>,
        via: Option<(Ipv4Addr, &str)>,
    ) -> io::Result<Self> {
        let mut cmd = command();
        if let Some(path) = control {
            if !path.is_absolute() || path.as_os_str().as_bytes().contains(&b'%') {
                return Err(io::Error::other("invalid SSH control socket"));
            }
            // Refuse a new login if the one that was checked has gone away.
            cmd.args(["-F", "/dev/null", "-S"]).arg(path).args([
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oProxyCommand=/usr/bin/false",
            ]);
        } else if let Some((address, key)) = via {
            // Without a word if it fails. The usual way is next.
            cmd.args(["-q", "-oBatchMode=yes", "-oControlPath=none"])
                .arg("-oStrictHostKeyChecking=yes")
                .arg(format!("-oHostName={address}"))
                .arg(format!("-oHostKeyAlias={key}"));
        } else if !io::stdin().is_terminal() {
            // Nobody is there to answer a question.
            cmd.arg("-oBatchMode=yes");
        }
        let script = include_str!("bootstrap.sh").replace('\'', "'\\''");
        let command = format!("exec /bin/sh -c '{script}' whisk '{PROTOCOL}'");
        Self::start(cmd.args(["--", host, &command]))
    }

    pub(super) fn start(cmd: &mut Command) -> io::Result<Self> {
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

    /// Let `cancel` end a blocked read or write. A shared login can hold both
    /// of the child's pipes, so killing the child alone does not release them.
    pub(super) fn cancellable(&mut self, cancel: &Cancellation) -> io::Result<()> {
        use rustix::fs::{fcntl_setfl, OFlags};
        self.cancel = Some(cancel.clone());
        cancel.check()?;
        fcntl_setfl(&self.rx, OFlags::NONBLOCK)?;
        fcntl_setfl(self.tx.as_ref().unwrap(), OFlags::NONBLOCK)?;
        Ok(())
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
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
                    "ssh::session::tests::closed_ssh_input_returns_broken_pipe_in_a_native_host",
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
    fn cancel_stalled_ssh_pipes_held_by_master() -> io::Result<()> {
        for write in [false, true] {
            let cancel = Cancellation::default();
            let mut ssh = stalled("exec sleep 3", &cancel)?;
            // Give the child pipes that another live process holds.
            let mut master = stalled("exit 0", &Cancellation::default())?;
            std::mem::swap(&mut ssh.child, &mut master.child);
            ssh.child.wait()?;
            let error = cancel_during(&cancel, move || {
                if write {
                    ssh.write_all(&vec![0; 4 << 20])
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
