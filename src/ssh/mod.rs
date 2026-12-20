//! SSH authenticates and starts Whisk. Only the fixed bootstrap command is
//! interpreted by a shell. Paths and control stay on SSH with either data path.
mod bridge;
mod channels;
mod direct;
use direct::Mode;
mod wire;

use super::*;
use channels::{Listener, Login, Session, MAX_WIDTH};
use std::env;
use std::io::{BufRead, Read, Write};
use std::time::Instant;

fn bootstrap(session: &mut Session) -> io::Result<()> {
    // Never read ahead across the switch from shell to binary protocol.
    fn line(session: &mut Session) -> io::Result<String> {
        let mut s = String::new();
        io::BufReader::new(session.take(128)).read_line(&mut s)?;
        Ok(s)
    }
    let mut hello = line(session)?;
    if let Some(platform) = hello.strip_prefix("INSTALL ") {
        let (os, arch) = platform
            .trim()
            .split_once(' ')
            .ok_or_else(|| io::Error::other("bad platform reply"))?;
        let os = match os {
            "Darwin" => "macos",
            "Linux" => "linux",
            _ => return Err(io::Error::other("unsupported remote OS")),
        };
        let arch = match arch {
            "arm64" | "aarch64" => "aarch64",
            "x86_64" | "amd64" => "x86_64",
            _ => return Err(io::Error::other("unsupported remote CPU")),
        };
        let mut binary = env::current_exe()?;
        if (os, arch) != (env::consts::OS, env::consts::ARCH) {
            binary.set_file_name(format!("whisk-{os}-{arch}"));
        }
        let file = fs::File::open(&binary).map_err(|e| io::Error::new(e.kind(),
            format!("need a {os}/{arch} build at {binary:?} or install ~/.local/bin/whisk on the host: {e}")))?;
        let size = file.metadata()?.len();
        writeln!(session, "{size}")?;
        if io::copy(&mut file.take(size), session)? != size {
            return Err(io::Error::other("incomplete helper upload"));
        }
        hello = line(session)?;
    }
    if hello != "WHISK-8\n" {
        return Err(io::Error::other(
            "SSH setup failed: expected WHISK-8 (check SSH access and remote shell output)",
        ));
    }
    Ok(())
}

fn large(source: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(source)?;
    Ok(meta.is_dir() || meta.len() >= 8 * MIB as u64)
}

fn report(
    skipped: Vec<Skipped>,
    target: PathBuf,
    entries: u64,
    bytes: u64,
    stream_bytes: u64,
    transport: Transport,
    stage_seal: Option<String>,
) -> Report {
    Report {
        stage_seal,
        skipped,
        target,
        entries,
        bytes,
        stream_bytes,
        transport,
        peak: 0,
        capacity: 0,
        sender_wait: Duration::ZERO,
        receiver_wait: Duration::ZERO,
    }
}

pub(super) fn copy(
    plan: &Plan,
    route: impl FnOnce(Transport),
    progress: impl FnMut(u64),
) -> io::Result<Report> {
    let endpoint = if plan.source.host.is_some() {
        &plan.source
    } else {
        &plan.destination
    };
    let host = endpoint.host.as_deref().unwrap();
    let (user, name) = host
        .rsplit_once('@')
        .map_or(("", host), |(u, h)| (&host[..u.len() + 1], h));
    let name = name
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(name);
    if name.is_empty()
        || name.starts_with('-')
        || host.starts_with('@')
        || !host
            .chars()
            .all(|c| c.is_alphanumeric() || ".-_@%:[]+".contains(c))
    {
        return Err(io::Error::other("invalid SSH host or user"));
    }
    transfer(plan, &format!("{user}{name}"), route, progress)
        .map_err(|e| io::Error::new(e.kind(), format!("{host}: {e}")))
}

fn transfer(
    plan: &Plan,
    host: &str,
    route: impl FnOnce(Transport),
    progress: impl FnMut(u64),
) -> io::Result<Report> {
    let push = plan.destination.host.is_some();
    let src = if push {
        resolve_source(&plan.source.path, &plan.filters)?
    } else {
        plan.source.path.clone()
    };
    let dst = &plan.destination.path;
    let requested = match env::var("WHISK_SSH_CHANNELS").as_deref() {
        Err(_) | Ok("auto") => None,
        Ok(value) => Some(
            value
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=MAX_WIDTH).contains(n))
                .ok_or_else(|| {
                    io::Error::other("WHISK_SSH_CHANNELS must be auto or 1 through 8")
                })?,
        ),
    };
    let multi = match requested {
        Some(n) => n > 1,
        None => !push || large(&src)?,
    };
    let mut mode = Mode::configured()?;
    if mode == Mode::Auto && (!multi || requested.is_some()) {
        mode = Mode::Ssh;
    }
    if plan.ssh_control.is_some() {
        if mode == Mode::Ssh || requested.is_some() {
            return Err(io::Error::other("pinned SSH control requires direct TLS"));
        }
        mode = Mode::Direct;
    }
    let multi = multi && mode != Mode::Direct;
    let (login, mut ssh) = Login::open(
        host,
        multi,
        plan.ssh_control.as_deref(),
        plan.filters.stage_receipt,
    )?;
    let bridge = (mode != Mode::Ssh).then(|| {
        let host = host.to_owned();
        let pinned = plan.ssh_control.is_some();
        thread::spawn(move || bridge::Bridge::for_host(&host, pinned))
    });
    bootstrap(&mut ssh)?;
    let start = Instant::now();
    let batch = !plan.filters.roots.is_empty();
    ssh.write_all(&[
        u8::from(push),
        u8::from(multi),
        u8::from(requested.is_some()),
        mode as u8,
        (u8::from(!push && plan.filters.expected_file.is_some()) << 1)
            | (u8::from(batch) << 2)
            | (u8::from(plan.filters.stage_receipt) << 3),
    ])?;
    if batch {
        // The receiver only needs basenames. Only a remote sender needs full paths.
        let mut paths = Vec::new();
        for (name, path) in &plan.filters.roots {
            wire::path(&mut paths, if push { name } else { path.as_os_str() })?;
        }
        wire::path(&mut paths, OsStr::new(""))?;
        ssh.write_all(&paths)?;
    }
    if push {
        wire::path(&mut ssh, dst.as_os_str())?;
        wire::path(&mut ssh, src.file_name().unwrap_or_default())?;
    } else {
        wire::path(&mut ssh, src.as_os_str())?;
        if let Some(expected) = plan.filters.expected_file {
            for field in expected {
                ssh.write_all(&field.to_be_bytes())?;
            }
        }
        let size: usize = plan.filters.selected.iter().map(|n| n.len() + 1).sum();
        ssh.write_all(&(size as u32).to_be_bytes())?;
        for name in &plan.filters.selected {
            ssh.write_all(name.as_encoded_bytes())?;
            ssh.write_all(&[0])?;
        }
        ssh.write_all(&[plan.filters.excluded.len() as u8])?;
        for name in &plan.filters.excluded {
            wire::path(&mut ssh, name)?;
        }
    }
    let name = wire::initial_path(&mut ssh)?;
    if !push
        && !batch
        && plan.destination.trailing_slash
        && src.file_name().is_some_and(|part| part != name.as_os_str())
    {
        return Err(io::Error::other("unexpected source basename from peer"));
    }
    let socket = wire::get_path(&mut ssh)?;
    let setup_time = start.elapsed();
    let bridge = bridge.and_then(|t| t.join().ok().flatten());
    if mode != Mode::Ssh {
        ssh.write_all(&bridge.as_ref().map_or([0; 4], |b| b.ip.octets()))?;
    }
    let pipe = direct::client(&mut ssh, mode, host, bridge.as_ref())?;
    if mode == Mode::Direct && pipe.is_none() {
        return Err(io::Error::other(
            "direct TLS connection unavailable or not authenticated",
        ));
    }
    let parallel = pipe.is_none()
        && !socket.as_os_str().is_empty()
        && (requested.is_some() || setup_time >= Duration::from_millis(8));
    let mut extra = if parallel {
        login
            .join(&socket, push, requested.unwrap_or(4))
            .unwrap_or_else(|e| {
                eprintln!("whisk: extra SSH channels unavailable ({e}), using one");
                Vec::new()
            })
    } else {
        Vec::new()
    };
    let width = if pipe.is_some() { 0 } else { extra.len() + 1 };
    // Width zero is reserved for the authenticated direct connection.
    let transport = if let Some(data) = &pipe {
        data.transport()?
    } else {
        Transport::Ssh(width)
    };
    check_cancelled()?;
    route(transport);
    ssh.write_all(&[width as u8])?;
    if push {
        let input = Source::for_copy(&src, &name, &plan.filters);
        let sent = match pipe {
            Some(data) => data.transmit(&input, &mut ssh, progress),
            None => wire::transmit(&input, &mut ssh, &mut extra, progress),
        }
        .map_err(|e| ssh.push_error(e))?;
        let lanes = extra.into_iter().try_for_each(Session::finish);
        match &wire::read::<4>(&mut ssh)? {
            b"PREP" => lanes?,
            b"FAIL" => return Err(wire::failure(&mut ssh)?),
            _ => return Err(io::Error::other("unexpected receiver response")),
        }
        wire::verify(&mut ssh, sent.entries, sent.bytes)?;
        let bytes = u64::from_be_bytes(wire::read(&mut ssh)?);
        check_cancelled()?;
        ssh.write_all(b"CMIT")?;
        let unknown = |e| {
            io::Error::other(format!(
                "publication outcome unknown, check {dst:?} before retrying: {e}"
            ))
        };
        let reply = wire::read::<4>(&mut ssh).map_err(unknown)?;
        if &reply == b"FAIL" {
            return Err(wire::failure(&mut ssh)?);
        }
        if &reply != b"DONE" {
            return Err(unknown(io::Error::other("missing acknowledgment")));
        }
        let seal = if plan.filters.stage_receipt {
            Some(
                String::from_utf8(wire::read::<64>(&mut ssh).map_err(unknown)?.to_vec())
                    .map_err(io::Error::other)?,
            )
        } else {
            None
        };
        ssh.finish()?;
        let target = if !batch && plan.destination.trailing_slash {
            dst.join(src.file_name().unwrap_or_default())
        } else {
            dst.clone()
        };
        Ok(report(
            sent.skipped,
            target,
            sent.entries,
            bytes,
            sent.bytes,
            transport,
            seal,
        ))
    } else {
        let target = Destination::new(dst, name.as_os_str(), &plan.filters)?;
        let stage = target.staging()?;
        wire::path(&mut ssh, stage.path().file_name().unwrap())?;
        let (received, bytes) = match pipe {
            Some(data) => data.prepare(stage.path(), &mut ssh, &plan.filters, progress)?,
            None => wire::prepare(&mut ssh, &mut extra, stage.path(), &plan.filters, progress)?,
        };
        for lane in extra {
            lane.finish()?;
        }
        ssh.finish()?;
        target.commit(stage.path(), &received)?;
        let seal = received.stage_seal(&target.path)?;
        Ok(report(
            received.skipped,
            target.path,
            received.entries,
            received.bytes,
            bytes,
            transport,
            seal,
        ))
    }
}

pub fn helper(mode: &OsStr) -> io::Result<()> {
    match mode.to_str() {
        Some("--whisk-protocol") => {
            println!("WHISK-8");
            Ok(())
        }
        Some("--whisk-stage-protocol") => {
            println!("{}", stage::PEER);
            Ok(())
        }
        Some("--whisk-check-folders") => {
            let mut path = String::new();
            io::stdin().read_to_string(&mut path)?;
            let (seal, root) = path
                .split_once('\0')
                .ok_or_else(|| io::Error::other("missing index seal"))?;
            println!("{}", stage::check_folders(Path::new(root), seal)?);
            Ok(())
        }
        Some("--whisk-peer") => peer(io::stdin().lock(), io::stdout().lock()),
        Some("--whisk-channel") => channels::relay(),
        _ => Err(io::Error::other("unknown helper mode")),
    }
}

fn ready(
    out: &mut impl Write,
    input: &mut impl Read,
    name: &OsStr,
    offer: bool,
    mode: Mode,
) -> io::Result<(Option<direct::Pipe>, Vec<std::os::unix::net::UnixStream>)> {
    let listener = if offer { Listener::open().ok() } else { None };
    wire::path(out, name)?;
    let socket = listener.as_ref().map(Listener::path).unwrap_or_default();
    wire::path(out, socket.as_os_str())?;
    out.flush()?;
    let pipe = direct::server(input, out, mode, offer)?;
    let width = wire::read::<1>(input)?[0];
    if pipe.is_some() != (width == 0) {
        return Err(io::Error::other("transport disagreement"));
    }
    let extra = match width {
        0 | 1 => Ok(Vec::new()),
        width @ 2..=MAX_WIDTH => listener
            .ok_or_else(|| io::Error::other("channels unavailable"))?
            .accept(width),
        _ => Err(io::Error::other("invalid SSH channel count")),
    }?;
    Ok((pipe, extra))
}

fn peer(mut input: impl Read, mut out: impl Write) -> io::Result<()> {
    out.write_all(b"WHISK-8\n")?;
    out.flush()?;
    let [push, multi, force, transport, options] = wire::read(&mut input)?;
    if options & !14 != 0
        || (options & 8 != 0 && options != 8)
        || (options & 2 != 0 && (push == 1 || options & 4 != 0))
    {
        return Err(io::Error::other("invalid copy options"));
    }
    let mut filters = Filters {
        stage_receipt: options & 8 != 0,
        ..Filters::default()
    };
    if options & 4 != 0 {
        let mut remaining = 16 * MIB;
        loop {
            let path = wire::get_path(&mut input)?;
            if path.as_os_str().is_empty() {
                break;
            }
            remaining = remaining
                .checked_sub(path.as_os_str().len() + 4)
                .ok_or_else(|| io::Error::other("source list too large"))?;
            filters.add_root(path)?;
        }
        if filters.roots.len() < 2 {
            return Err(io::Error::other("expected multiple sources"));
        }
    }
    let mode = Mode::parse(transport)?;
    let path = wire::get_path(&mut input)?;
    match push {
        1 => {
            let basename = wire::get_path(&mut input)?;
            let (target, stage) = match Destination::new(&path, basename.as_os_str(), &filters)
                .and_then(|target| target.staging().map(|stage| (target, stage)))
            {
                Ok(pair) => pair,
                Err(e) => return wire::fail(&mut out, &e),
            };
            let (pipe, mut extra) = ready(
                &mut out,
                &mut input,
                stage.path().file_name().unwrap(),
                multi == 1,
                mode,
            )?;
            let result = match pipe {
                Some(data) => data.prepare(stage.path(), &mut input, &filters, |_| {}),
                None => wire::prepare(&mut input, &mut extra, stage.path(), &filters, |_| {}),
            };
            // Send the cause before a large staging directory starts cleanup.
            let (received, bytes) = match result {
                Ok(prepared) => prepared,
                Err(e) => {
                    return wire::fail(
                        &mut out,
                        &io::Error::new(e.kind(), format!("writing {path:?}: {e}")),
                    )
                }
            };
            drop(extra);
            out.write_all(b"PREP")?;
            wire::counts(&mut out, received.entries, bytes)?;
            out.write_all(&received.bytes.to_be_bytes())?;
            out.flush()?;
            wire::expect(&mut input, b"CMIT")?;
            if let Err(e) = target.commit(stage.path(), &received) {
                return wire::fail(&mut out, &e);
            }
            let seal = match received.stage_seal(&target.path) {
                Ok(seal) => seal,
                Err(e) => return wire::fail(&mut out, &e),
            };
            out.write_all(b"DONE")?;
            if let Some(seal) = seal {
                out.write_all(seal.as_bytes())?;
            }
            out.flush()
        }
        0 => {
            if options & 2 != 0 {
                let mut expected = [0; 3];
                for field in &mut expected {
                    *field = u64::from_be_bytes(wire::read(&mut input)?);
                }
                filters.expected_file = Some(expected);
            }
            let size = u32::from_be_bytes(wire::read(&mut input)?) as usize;
            if size > 16 * 1024 * 1024 {
                return Err(io::Error::other("selection too large"));
            }
            if size == 0 && filters.stage_receipt {
                return Err(io::Error::other("missing live selection"));
            }
            if size > 0 {
                let mut data = vec![0; size];
                input.read_exact(&mut data)?;
                filters.select(&data)?;
            }
            for _ in 0..wire::read::<1>(&mut input)?[0] {
                filters.exclude(wire::get_path(&mut input)?.into_os_string())?;
            }
            let source = match resolve_source(&path, &filters) {
                Ok(source) => source,
                Err(e) => return wire::fail(&mut out, &e),
            };
            let (pipe, mut extra) = ready(
                &mut out,
                &mut input,
                source.file_name().unwrap_or_default(),
                multi == 1 && (force == 1 || large(&source)?),
                mode,
            )?;
            let stage = wire::get_path(&mut input)?;
            let source = Source::for_copy(&source, &stage, &filters);
            match pipe {
                Some(data) => data.transmit(&source, &mut out, |_| {})?,
                None => wire::transmit(&source, &mut out, &mut extra, |_| {})?,
            };
            Ok(())
        }
        _ => Err(io::Error::other("unknown SSH operation")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_push_needs_explicit_commit_authorization() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("input");
        let dst = tmp.path().join("output");
        fs::write(&src, b"sample").unwrap();
        let mut request = vec![1, 0, 0, 0, 0];
        wire::path(&mut request, dst.as_os_str()).unwrap();
        wire::path(&mut request, OsStr::new("input")).unwrap();
        request.push(1);
        let mut extra: [Vec<u8>; 0] = [];
        wire::transmit(
            &Source::for_copy(&src, Path::new("stage"), &plan::Filters::default()),
            &mut request,
            &mut extra,
            |_| {},
        )
        .unwrap();
        let mut response = Vec::new();
        assert!(peer(&request[..], &mut response).is_err());
        assert!(response.windows(4).any(|w| w == b"PREP"));
        assert!(!dst.exists());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
        request.extend_from_slice(b"CMIT");
        peer(&request[..], &mut response).unwrap();
        assert!(response.ends_with(b"DONE"));
        assert_eq!(fs::read(dst).unwrap(), b"sample");
    }
}
