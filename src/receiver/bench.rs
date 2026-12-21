//! Opt-in benchmark. All inputs and outputs live in fresh temporary directories.
use super::*;
use crate::sender::{Encoder, Source};
use crate::{plan::Plan, publish, MIB};
use std::os::unix::fs::MetadataExt;
use std::time::Instant;
use tempfile::tempdir;

fn fixture(src: &Path, kind: &str) -> io::Result<()> {
    let data: Vec<_> = (0..MIB).map(|i| (i % 251) as u8).collect();
    if kind != "large" {
        fs::create_dir(src)?;
        for d in 0..64 {
            let dir = src.join(format!("dir{d:02}"));
            fs::create_dir(&dir)?;
            for n in 0..128 {
                let offset = (d * 128 + n) % 251;
                fs::write(
                    dir.join(format!("file{n:03}")),
                    &data[offset..offset + 1024 + n],
                )?;
            }
        }
        fs::hard_link(src.join("dir00/file000"), src.join("hard"))?;
        symlink("dir01/file002", src.join("link"))?;
    }
    if kind != "small" {
        let path = if kind == "large" {
            src.to_owned()
        } else {
            src.join("payload")
        };
        let mut file = File::create(path)?;
        for _ in 0..256 {
            file.write_all(&data)?;
        }
    }
    Ok(())
}

pub(super) fn verify(src: &Path, dst: &Path) -> io::Result<()> {
    let a = fs::symlink_metadata(src)?;
    let b = fs::symlink_metadata(dst)?;
    assert_eq!(a.mode(), b.mode(), "{src:?}");
    assert_eq!(a.modified()?, b.modified()?, "{src:?}");
    if a.is_dir() {
        assert_eq!(fs::read_dir(src)?.count(), fs::read_dir(dst)?.count());
        for child in fs::read_dir(src)? {
            let child = child?;
            verify(&child.path(), &dst.join(child.file_name()))?;
        }
    } else if a.is_symlink() {
        assert_eq!(fs::read_link(src)?, fs::read_link(dst)?);
    } else {
        assert_eq!(a.len(), b.len());
        assert_eq!(a.nlink(), b.nlink());
        let mut expected = File::open(src)?;
        let mut actual = File::open(dst)?;
        let mut left = a.len();
        let mut x = vec![0; MIB.min(left as usize)];
        let mut y = x.clone();
        while left > 0 {
            let n = x.len().min(left as usize);
            expected.read_exact(&mut x[..n])?;
            actual.read_exact(&mut y[..n])?;
            assert!(x[..n] == y[..n], "content mismatch in {src:?}");
            left -= n as u64;
        }
    }
    Ok(())
}

#[test]
#[ignore = "writes disposable benchmark trees; run in release mode"]
fn receiver_matrix() -> io::Result<()> {
    for kind in ["small", "mixed", "large"] {
        let temp = tempdir()?;
        let src = temp.path().join("input");
        fixture(&src, kind)?;
        let mut bytes = Vec::new();
        let sent = Encoder {
            jobs: 8,
            batch: 32,
            nanos: true,
        }
        .send(
            &Source {
                disk: &src,
                member: Path::new(ROOT),
                staging_name: None,
                filters: None,
            },
            &mut bytes,
        )?;
        for mode in ["receive", "copy", "ring"] {
            for round in 0..=4 {
                let mut order = if mode == "ring" {
                    [2, 4, 16, 32]
                } else {
                    [1, 2, 4, 8]
                };
                if round % 2 == 0 {
                    order.reverse();
                }
                for setting in order {
                    let (writers, blocks) = if mode == "ring" {
                        (crate::WRITERS, setting)
                    } else {
                        (setting, crate::BLOCKS)
                    };
                    let dest = tempfile::tempdir_in(temp.path())?;
                    let target = dest.path().join("out");
                    let plan = Plan::new(
                        src.clone().into_os_string(),
                        target.clone().into_os_string(),
                    )?;
                    let start = Instant::now();
                    let (entries, body) = if mode == "receive" {
                        let stage = tempfile::tempdir_in(dest.path())?;
                        let output = receive(
                            bytes.as_slice(),
                            stage.path(),
                            writers,
                            &crate::plan::Filters::default(),
                            |_| {},
                        )?;
                        output.finish_directories()?;
                        publish(&stage.path().join(ROOT), &target)?;
                        (output.entries, output.bytes)
                    } else {
                        let output = crate::copy_local(&plan, writers, blocks, |_| {})?;
                        (output.entries, output.bytes)
                    };
                    let elapsed = start.elapsed().as_secs_f64() * 1000.;
                    assert_eq!(entries, sent.entries);
                    let check = Instant::now();
                    verify(&src, &target)?;
                    if kind != "large" {
                        assert_eq!(
                            target.join("hard").metadata()?.ino(),
                            target.join("dir00/file000").metadata()?.ino()
                        );
                    }
                    let verify_ms = check.elapsed().as_secs_f64() * 1000.;
                    println!("trial,{kind},{mode},{round},{setting},{entries},{body},{elapsed:.3},{verify_ms:.3}");
                }
            }
        }
    }
    Ok(())
}
