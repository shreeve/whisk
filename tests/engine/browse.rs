//! Listing a folder on another computer, and downloading one file to look at.
use super::*;
use std::ffi::OsStr;
use std::os::unix::fs::{symlink, FileExt, MetadataExt};
use whisk::sync::remote::PreviewRequest;

#[test]
fn a_preview_is_exactly_the_listed_file() -> io::Result<()> {
    let mut peer = endpoint(Direction::Pull);
    // Browsing always uses a login that was already checked.
    peer.control.get_or_insert("/shared-login".into());
    let cancel = Cancellation::default();
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let (src, output) = (base.join("browse [*]\n'"), base.join("preview"));
    fs::create_dir(&src)?;
    fs::create_dir(&output)?;
    mode(&output, 0o700)?;
    let name = OsStr::new("-'[*]\n.txt");
    let file = fs::File::create(src.join(name))?;
    file.set_len(25_000_001)?;
    file.write_all_at(b"head", 0)?;
    symlink(name, src.join("link"))?;
    symlink(&src, base.join("alias"))?;
    assert!(peer.list(&base.join("alias"), &cancel).is_err());
    assert!(peer.list(&src.join(".."), &cancel).is_err());
    let rows = peer.list(&src, &cancel)?;
    assert_eq!(rows.len(), 2);
    assert_eq!((&*rows[0].name, rows[0].size), (name, 25_000_001));
    assert!(rows[1].symlink && !rows[1].directory && rows[1].version.is_none());
    let get = |allow_large| {
        let request = PreviewRequest {
            name,
            size: rows[0].size,
            version: rows[0].version.as_deref().unwrap(),
            allow_large,
        };
        peer.preview(&src, request, &output, &cancel)
    };
    assert!(get(false).is_err(), "too large without agreement");
    mode(&output, 0o755)?;
    assert!(get(true).is_err(), "others could read the output folder");
    mode(&output, 0o700)?;
    let copy = output.join(name);
    symlink(src.join(name), &copy)?;
    assert!(get(true).is_err(), "the name is in use");
    fs::remove_file(&copy)?;
    get(true)?;
    assert_eq!(copy.metadata()?.mode() & 0o7777, 0o400);
    assert!(fs::read(&copy)? == fs::read(src.join(name))?);
    fs::remove_file(&copy)?;
    file.write_all_at(b"edit", 0)?;
    assert!(get(true).is_err(), "the file changed after the listing");
    assert_eq!(fs::read_dir(&output)?.count(), 0);
    Ok(())
}
