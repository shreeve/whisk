//! The app's folder listings and previews on another computer.
use super::*;
use crate::sync::remote::PreviewRequest;

fn peer(state: &mut State, remote: &str) -> io::Result<Endpoint> {
    if !matches!(state, State::New) {
        return Err(invalid());
    }
    *state = State::Spent;
    endpoint(&serde_json::from_str(remote)?)
}

#[no_mangle]
unsafe extern "C" fn whisk_list(
    job: *const WhiskJob,
    remote: *const c_char,
    directory: *const c_char,
) -> *mut c_char {
    // SAFETY: the caller retains the job and NUL-terminated inputs until return.
    unsafe {
        with_job(job, |state, cancel| {
            let peer = peer(state, text(remote)?)?;
            let items = peer.list(Path::new(text(directory)?), cancel)?;
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                cancel.check()?;
                // The app asks for a file by name, so it must get the real one.
                let name = item
                    .name
                    .to_str()
                    .ok_or_else(|| io::Error::other("a name in this folder is not valid text"))?;
                rows.push(json!({
                    "name": name, "directory": item.directory, "symlink": item.symlink, "size": item.size,
                    "seconds": item.mtime.0, "nanos": item.mtime.1, "version": item.version
                }));
            }
            Ok(Value::Array(rows))
        })
    }
}

#[no_mangle]
unsafe extern "C" fn whisk_preview(
    job: *const WhiskJob,
    remote: *const c_char,
    directory: *const c_char,
    name: *const c_char,
    version: *const c_char,
    size: u64,
    allow_large: u8,
    output: *const c_char,
) -> *mut c_char {
    // SAFETY: the caller retains the job and NUL-terminated inputs until return.
    unsafe {
        with_job(job, |state, cancel| {
            let peer = peer(state, text(remote)?)?;
            let request = PreviewRequest {
                name: text(name)?.as_ref(),
                version: text(version)?,
                size,
                allow_large: match allow_large {
                    0 => false,
                    1 => true,
                    _ => return Err(invalid()),
                },
            };
            peer.preview(
                Path::new(text(directory)?),
                request,
                Path::new(text(output)?),
                cancel,
            )?;
            Ok(json!({"bytes": size}))
        })
    }
}
