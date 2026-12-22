//! One ordered archive. Each frame travels on the next available channel in
//! fixed rotation, so the decoder never needs an out-of-order payload queue.
use super::*;
use crate::sender::Sent;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

const BLOCK: usize = 256 * 1024;
const MAX_PATH: usize = 64 * 1024;

pub fn read<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub fn expect(r: &mut impl Read, tag: &[u8; 4]) -> io::Result<()> {
    if read::<4>(r)? != *tag {
        return Err(io::Error::other("unexpected Whisk protocol message"));
    }
    Ok(())
}

pub fn path(w: &mut impl Write, name: &OsStr) -> io::Result<()> {
    let bytes = name.as_bytes();
    if bytes.len() > MAX_PATH {
        return Err(io::Error::other("path too long"));
    }
    w.write_all(&(bytes.len() as u32).to_be_bytes())?;
    w.write_all(bytes)
}

pub fn get_path(r: &mut impl Read) -> io::Result<PathBuf> {
    let prefix = read(r)?;
    path_body(r, prefix)
}

// A failure before route negotiation replaces the first length-prefixed
// response. FAIL cannot be confused with a legal path length.
pub fn initial_path(r: &mut impl Read) -> io::Result<PathBuf> {
    let prefix = read(r)?;
    if &prefix == b"FAIL" {
        return Err(io::Error::other(get_path(r)?.display().to_string()));
    }
    path_body(r, prefix)
}

fn path_body(r: &mut impl Read, prefix: [u8; 4]) -> io::Result<PathBuf> {
    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_PATH {
        return Err(io::Error::other("oversized path from peer"));
    }
    let mut bytes = vec![0; len];
    r.read_exact(&mut bytes)?;
    Ok(OsString::from_vec(bytes).into())
}

pub fn fail(w: &mut impl Write, err: &io::Error) -> io::Result<()> {
    w.write_all(b"FAIL")?;
    path(w, OsStr::new(&err.to_string()))?;
    w.flush()
}

pub fn failure(r: &mut impl Read) -> io::Result<io::Error> {
    let detail = get_path(r)?;
    Ok(io::Error::other(format!(
        "The other computer reported: {}",
        detail.display()
    )))
}

pub fn counts(w: &mut impl Write, entries: u64, bytes: u64) -> io::Result<()> {
    w.write_all(&entries.to_be_bytes())?;
    w.write_all(&bytes.to_be_bytes())
}

pub fn verify(r: &mut impl Read, entries: u64, bytes: u64) -> io::Result<()> {
    if u64::from_be_bytes(read(r)?) != entries || u64::from_be_bytes(read(r)?) != bytes {
        return Err(io::Error::other(
            "incomplete transfer: endpoint counts differ",
        ));
    }
    Ok(())
}

struct Output<'a, W, A, F> {
    main: &'a mut W,
    extra: &'a mut [A],
    next: usize,
    total: u64,
    progress: F,
}

impl<W: Write, A: Write, F: FnMut(u64)> Write for Output<'_, W, A, F> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let n = data.len().min(BLOCK);
        let dst: &mut dyn Write = if self.next == 0 {
            self.main
        } else {
            &mut self.extra[self.next - 1]
        };
        dst.write_all(&(n as u32).to_be_bytes())?;
        dst.write_all(&data[..n])?;
        self.next = (self.next + 1) % (self.extra.len() + 1);
        self.total += n as u64;
        (self.progress)(self.total);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.main.flush()
    }
}

pub fn transmit(
    source: &Source,
    main: &mut impl Write,
    extra: &mut [impl Write],
    progress: impl FnMut(u64),
) -> io::Result<Sent> {
    let mut out = Output {
        main,
        extra,
        next: 0,
        total: 0,
        progress,
    };
    let sent = ENCODER.send(source, &mut out)?;
    // A zero frame on every channel detects truncation even on an idle lane.
    for w in extra {
        w.write_all(&[0; 4])?;
        w.flush()?;
    }
    main.write_all(&[0; 4])?;
    counts(main, sent.entries, sent.bytes)?;
    main.flush()?;
    Ok(sent)
}

struct Input<'a, R, A> {
    main: &'a mut R,
    extra: &'a mut [A],
    next: usize,
    left: usize,
    total: u64,
    done: bool,
}

impl<R: Read, A: Read> Read for Input<'_, R, A> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        let src: &mut dyn Read = if self.next == 0 {
            self.main
        } else {
            &mut self.extra[self.next - 1]
        };
        if self.left == 0 {
            let mut bytes = [0; 4];
            src.read_exact(&mut bytes)?;
            self.left = u32::from_be_bytes(bytes) as usize;
            if self.left > BLOCK {
                return Err(io::Error::other("oversized archive frame"));
            }
            if self.left == 0 {
                for (i, r) in self.extra.iter_mut().enumerate() {
                    if self.next != i + 1 {
                        expect(r, &[0; 4])?;
                    }
                }
                if self.next != 0 {
                    expect(self.main, &[0; 4])?;
                }
                self.done = true;
                return Ok(0);
            }
        }
        let n = self.left.min(buf.len());
        src.read_exact(&mut buf[..n])?;
        self.left -= n;
        self.total += n as u64;
        if self.left == 0 {
            self.next = (self.next + 1) % (self.extra.len() + 1);
        }
        Ok(n)
    }
}

pub fn prepare(
    main: &mut impl Read,
    extra: &mut [impl Read],
    stage: &Path,
    filters: &Filters,
    progress: impl FnMut(u64),
) -> io::Result<(receiver::Prepared, u64)> {
    let mut input = Input {
        main,
        extra,
        next: 0,
        left: 0,
        total: 0,
        done: false,
    };
    let received = receiver::receive(
        io::BufReader::with_capacity(BLOCK, &mut input),
        stage,
        WRITERS,
        filters,
        progress,
    )?;
    let bytes = input.total;
    verify(main, received.entries, bytes)?;
    Ok((received, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn striped_archive_survives_short_reads_and_rejects_lost_frames() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let data: Vec<u8> = (0..BLOCK * 9 + 777).map(|i| (i % 241) as u8).collect();
        fs::write(&src, &data).unwrap();
        let mut main = Vec::new();
        let mut extra = [Vec::new(), Vec::new(), Vec::new()];
        let sent = transmit(
            &Source::for_copy(&src, Path::new("stage"), &plan::Filters::default()),
            &mut main,
            &mut extra,
            |_| {},
        )
        .unwrap();
        struct Short<'a>(&'a [u8]);
        impl Read for Short<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = 73.min(buf.len());
                self.0.read(&mut buf[..n])
            }
        }
        let decode = |main: &[u8], extra: &[Vec<u8>], valid: bool| {
            let stage = tempfile::tempdir().unwrap();
            let mut channels: Vec<_> = extra.iter().map(|data| Short(data)).collect();
            let result = prepare(
                &mut Short(main),
                &mut channels,
                stage.path(),
                &Filters::default(),
                |_| {},
            );
            if valid {
                assert_eq!(result.unwrap().1, sent.bytes);
                assert_eq!(fs::read(stage.path().join(ROOT)).unwrap(), data);
            } else {
                assert!(result.is_err());
            }
        };
        decode(&main, &extra, true);
        for i in 0..3 {
            let mut damaged = extra.clone();
            damaged[i].pop();
            decode(&main, &damaged, false);
            damaged[i].truncate(83);
            decode(&main, &damaged, false);
        }
        *main.last_mut().unwrap() ^= 1;
        decode(&main, &extra, false);
        decode(&main[..40], &extra, false);
        decode(&u32::MAX.to_be_bytes(), &extra, false);
    }

    #[test]
    fn peer_cannot_supply_an_arbitrary_destination() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("");
        for name in ["../escape", "..", "/etc", ".", "dir/file", ""] {
            assert!(target_path(&dst, OsStr::new(name)).is_err());
        }
        assert!(get_path(&mut &u32::MAX.to_be_bytes()[..]).is_err());
    }
}
