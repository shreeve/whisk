//! SSH authenticates the other computer and starts Whisk there. Only the
//! fixed bootstrap command is read by a shell. Everything else, including
//! every path, travels inside the session.
mod bridge;
mod cable;
mod connection;
mod session;
pub(crate) mod wire;

pub use connection::Route;
pub(crate) use connection::{lost, Connection, Input, Output, PROTOCOL};

use std::ffi::OsStr;
use std::io;

/// Run the other end of a connection. Only a Whisk of the same version asks.
pub fn helper(mode: &OsStr) -> io::Result<()> {
    match mode.to_str() {
        Some("--whisk-engine-protocol") => {
            println!("{PROTOCOL}");
            Ok(())
        }
        Some("--whisk-engine") => crate::sync::remote::serve(),
        _ => Err(io::Error::other("unknown helper mode")),
    }
}

/// `[user@]host`, without anything that `ssh` could take for an option.
fn checked_host(host: &str) -> io::Result<String> {
    let (user, name) = host
        .rsplit_once('@')
        .map_or(("", host), |(u, h)| (&host[..u.len() + 1], h));
    let name = name
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(name);
    if name.is_empty()
        || name.starts_with('-')
        || host.starts_with(['@', '-'])
        || !host
            .chars()
            .all(|c| c.is_alphanumeric() || ".-_@%:[]+".contains(c))
    {
        return Err(io::Error::other("invalid SSH host or user"));
    }
    Ok(format!("{user}{name}"))
}

#[test]
fn hosts_cannot_become_ssh_options() {
    assert_eq!(checked_host("me@mac.local").unwrap(), "me@mac.local");
    assert_eq!(checked_host("me@[fe80::1%en0]").unwrap(), "me@fe80::1%en0");
    for host in ["", "-oProxyCommand=x", "@mac", "me@-x", "mac;ls", "a b"] {
        assert!(checked_host(host).is_err(), "{host}");
    }
}
