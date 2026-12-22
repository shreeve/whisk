//! Optional filesystem probes. These exercise a fresh private APFS fixture.
#![cfg(all(target_os = "macos", feature = "profile-sync"))]
use rustix::fs::{flistxattr, getxattr, setxattr, XattrFlags};
use std::fs::{self, File, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Instant;
use whisk::job::Cancellation;
use whisk::sync::{Action, Mode, Request, Scope};

fn provenance(file: &Path) -> io::Result<bool> {
    let mut names = [0; 4096];
    let n = flistxattr(File::open(file)?, &mut names[..])?;
    Ok(names[..n]
        .split(|&b| b == 0)
        .any(|name| name == b"com.apple.provenance"))
}

#[test]
#[ignore = "disposable APFS metadata comparison and copy trials"]
fn metadata_costs() -> io::Result<()> {
    let attrs = [
        ("user.whisk", b"portable".as_slice()),
        ("com.apple.quarantine", b"0081;65000000;Whisk;".as_slice()),
        ("com.apple.ResourceFork", &[3; 4096]),
    ];
    let cases = ["default", "user", "quarantine", "fork", "acl", "combined"];
    for pass in 0..4 {
        for i in 0..cases.len() {
            let case = cases[if pass % 2 == 0 {
                i
            } else {
                cases.len() - 1 - i
            }];
            let temp = tempfile::tempdir()?;
            let base = temp.path().canonicalize()?;
            let src = base.join("src");
            let dst = base.join("dst");
            let recovery = base.join("jobs");
            for dir in [src.join("tree"), dst.clone(), recovery.clone()] {
                fs::create_dir_all(dir)?;
            }
            fs::set_permissions(&recovery, Permissions::from_mode(0o700))?;
            let names: Vec<_> = (0..512).map(|n| format!("tree/file{n:04}")).collect();
            let extra = match case {
                "user" => &attrs[0..1],
                "quarantine" => &attrs[1..2],
                "fork" => &attrs[2..],
                "combined" => &attrs[..],
                _ => &attrs[..0],
            };
            for name in &names {
                let file = src.join(name);
                fs::write(&file, name.as_bytes())?;
                for &(key, value) in extra {
                    setxattr(&file, key, value, XattrFlags::empty())?;
                }
            }
            if matches!(case, "acl" | "combined") {
                assert!(Command::new("/bin/chmod")
                    .current_dir(&src)
                    .args(["+a", "everyone allow readattr"])
                    .args(&names)
                    .status()?
                    .success());
            }
            let mut tagged = 0;
            for name in &names {
                tagged += usize::from(provenance(&src.join(name))?);
            }
            let mut req = Request::new(&src, &dst, Scope::Selected(vec!["tree".into()]));
            req.mode = Mode::Copy;
            let token = Cancellation::default();
            whisk::profile::take();
            let start = Instant::now();
            let outcome = req
                .compare(&token)?
                .approve_copy(&req)?
                .execute(&req, &recovery)?;
            let elapsed = start.elapsed();
            assert!(outcome.complete());
            assert_eq!(outcome.published, names.len() + 1);
            let execution = whisk::profile::take();
            req.mode = Mode::Update;
            let start = Instant::now();
            let review = req.compare(&Cancellation::default())?;
            let comparison = start.elapsed();
            assert_eq!(review.len(), names.len() + 1);
            assert_eq!(review.summary().quick_matches, names.len());
            for item in review.rows() {
                assert_eq!(item?.action, Action::Skip);
            }
            for name in &names {
                let file = dst.join(name);
                assert_eq!(fs::read(&file)?, name.as_bytes());
                for &(key, value) in extra {
                    let mut buf = [0u8; 4096];
                    let len = getxattr(&file, key, &mut buf[..])?;
                    assert_eq!(&buf[..len], value);
                }
            }
            println!("APFS case={case} pass={pass} provenance={tagged} clones={} copy_us={} compare_us={}",
                execution["CLONES"], elapsed.as_micros(), comparison.as_micros());
        }
    }
    Ok(())
}

fn full(file: &File) -> io::Result<()> {
    // SAFETY: the live descriptor is borrowed for the call; F_FULLFSYNC takes no argument.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[test]
#[ignore = "requests actual device cache flushes; measures cost only"]
fn ordered_flush_costs() -> io::Result<()> {
    for pass in 0..4 {
        for flush in [pass % 2 == 0, pass % 2 != 0] {
            let temp = tempfile::tempdir()?;
            let dir = temp.path();
            let intent = File::options()
                .write(true)
                .create_new(true)
                .open(dir.join("intent"))?;
            let staged = dir.join("tree");
            fs::create_dir(&staged)?;
            let start = Instant::now();
            for n in 0..256 {
                let path = staged.join(n.to_string());
                fs::write(&path, [n as u8; 4096])?;
                if flush {
                    File::open(path)?.sync_all()?;
                }
            }
            File::open(&staged)?.sync_all()?;
            if flush {
                full(&intent)?;
            }
            fs::rename(staged, dir.join("published"))?;
            File::open(dir)?.sync_all()?;
            if flush {
                full(&intent)?;
            }
            let elapsed = start.elapsed();
            for n in 0..256 {
                assert_eq!(
                    fs::read(dir.join("published").join(n.to_string()))?,
                    [n as u8; 4096]
                );
            }
            println!(
                "FLUSH pass={pass} enabled={flush} us={}",
                elapsed.as_micros()
            );
        }
    }
    Ok(())
}
