//! Disks with other rules: exFAT, Mac OS Extended, and case-sensitive APFS.
//! Each test uses a small disk image that never appears in Finder.
use super::*;
use std::os::unix::fs::{symlink, MetadataExt};

struct Volume {
    temp: tempfile::TempDir,
}

impl Volume {
    fn new(format: &str) -> io::Result<Self> {
        let temp = tempfile::tempdir()?;
        let volume = Self { temp };
        let image = volume.temp.path().join("disk.dmg");
        let hdiutil = |args: &[&str]| run("hdiutil", args, &image);
        hdiutil(&[
            "create", "-quiet", "-size", "64m", "-fs", format, "-volname", "whisk",
        ])?;
        fs::create_dir(volume.path())?;
        let mount = volume.path();
        let mount = mount.to_str().unwrap();
        hdiutil(&[
            "attach",
            "-quiet",
            "-nobrowse",
            "-owners",
            "on",
            "-mountpoint",
            mount,
        ])?;
        Ok(volume)
    }

    fn path(&self) -> PathBuf {
        self.temp.path().canonicalize().unwrap().join("mounted")
    }

    fn folder(&self, name: &str) -> io::Result<PathBuf> {
        let path = self.path().join(name);
        fs::create_dir(&path)?;
        Ok(path)
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(self.path())
            .status();
    }
}

/// Run a test on every route, with the destination on another volume.
fn onto(format: &str, test: impl Fn(&mut Pair) -> io::Result<()>) -> io::Result<()> {
    let volume = Volume::new(format)?;
    everywhere(|p| {
        p.request.destination = volume.folder(&p.name())?;
        test(p)
    })
}

fn everyday(p: &Pair) -> io::Result<()> {
    p.source(&[
        ("café/Öl.txt", "accents"),
        ("plain/file", "contents"),
        ("plain/empty", ""),
        ("first", "shared"),
    ])?;
    fs::write(p.src("plain/large"), vec![5; 3 << 20])?;
    fs::hard_link(p.src("first"), p.src("second"))?;
    symlink("plain/file", p.src("link"))
}

#[test]
fn files_reach_an_exfat_disk() -> io::Result<()> {
    onto("ExFAT", |p| {
        everyday(p)?;
        assert_eq!(skips(&p.sync()?), [], "{}", p.name());
        assert_eq!(fs::read(p.dst("café/Öl.txt"))?, b"accents");
        assert_eq!(fs::read(p.dst("second"))?, b"shared");
        assert!(fs::read(p.dst("plain/large"))? == vec![5; 3 << 20]);
        assert_eq!(fs::read_link(p.dst("link"))?, Path::new("plain/file"));
        // The next sync only copies what changed.
        p.settled()?;
        p.source(&[("plain/file", "new contents")])?;
        let outcome = p.sync()?;
        assert_eq!(
            (outcome.bytes, skips(&outcome)),
            (12, vec![]),
            "{}",
            p.name()
        );
        assert_eq!(p.copy(&["plain"])?.items, 0);
        p.tidy()
    })
}

#[test]
fn accents_survive_mac_os_extended() -> io::Result<()> {
    onto("HFS+", |p| {
        everyday(p)?;
        p.request.mode = Mode::Mirror;
        assert_eq!(skips(&p.sync()?), [], "{}", p.name());
        p.settled()?;
        p.source(&[("café/Öl.txt", "edited"), ("café/später", "new")])?;
        let review = p.compare()?;
        assert_eq!(review.summary().deletions, 0, "{:?}", decisions(&review)?);
        assert_eq!(p.apply(review)?.bytes, 9);
        assert_eq!(fs::read(p.dst("café/Öl.txt"))?, b"edited");
        let inode = |name| fs::metadata(p.dst(name)).map(|m| m.ino());
        assert_eq!(inode("first")?, inode("second")?);
        fs::remove_dir_all(p.src("café"))?;
        p.sync()?;
        assert!(!p.dst("café").exists());
        p.tidy()
    })
}

/// Only the folder with two names that become one is left out.
#[test]
fn names_that_clash_are_listed_and_the_rest_is_copied() -> io::Result<()> {
    let volume = Volume::new("Case-sensitive APFS")?;
    everywhere(|p| {
        p.request.source = volume.folder(&p.name())?;
        p.request.mode = Mode::Mirror;
        p.source(&[("mixed/Foo", "1"), ("mixed/foo", "2"), ("fine/Bar", "3")])?;
        p.destination(&[("mixed/kept", "kept"), ("fine/bar", "old")])?;
        let outcome = p.sync()?;
        let clash = "names that clash on the destination disk";
        assert_eq!(skips(&outcome), [("mixed", clash)], "{}", p.name());
        assert_eq!(fs::read(p.dst("mixed/kept"))?, b"kept");
        assert!(!p.dst("mixed/foo").exists());
        assert_eq!(fs::read(p.dst("fine/Bar"))?, b"3");
        // In the chosen folder itself, there is nothing left to sync.
        p.source(&[("Top", ""), ("top", "")])?;
        assert!(p.compare().is_err());
        Ok(())
    })
}

#[test]
fn names_that_differ_in_case_stay_apart_where_the_disk_allows() -> io::Result<()> {
    let source = Volume::new("Case-sensitive APFS")?;
    onto("Case-sensitive APFS", |p| {
        p.request.source = source.folder(&p.name())?;
        p.request.mode = Mode::Mirror;
        p.source(&[("mixed/Foo", "1"), ("mixed/foo", "2")])?;
        p.destination(&[("mixed/FOO", "extra")])?;
        let review = p.compare()?;
        assert_eq!(review.summary().deletions, 1);
        assert_eq!(skips(&p.apply(review)?), []);
        assert_eq!(fs::read(p.dst("mixed/Foo"))?, b"1");
        assert_eq!(fs::read(p.dst("mixed/foo"))?, b"2");
        p.settled()
    })
}

#[test]
fn a_full_disk_stops_the_job_and_leaves_no_partial_file() -> io::Result<()> {
    onto("APFS", |p| {
        fs::write(p.src("small"), b"fits")?;
        fs::write(p.src("too-large"), vec![9; 80 << 20])?;
        let error = p.sync().unwrap_err().to_string();
        assert!(error.contains("No space left"), "{}: {error}", p.name());
        p.tidy()?;
        assert!(!p.dst("too-large").exists());
        Ok(())
    })
}
