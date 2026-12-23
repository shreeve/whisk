//! The Whisk engine: compare, copy, and sync folders on this computer, or with
//! another one over SSH.
//!
//! The `whisk` command and the Mac app are two front ends for this library.
//! Both build a [`sync::Request`], show the resulting review, and apply it.
//! Neither has transfer rules of its own.
mod ffi;
pub mod job;
mod ssh;
pub mod sync;
pub mod transfer;

#[doc(hidden)]
pub use ssh::helper;

/// C declarations compiled into this build, for the app's packaging check.
#[doc(hidden)]
pub const ENGINE_HEADER: &[u8] = include_bytes!("../include/whisk.h");

/// How the file data travels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Transport {
    Local,
    Ssh,
    Thunderbolt,
}

/// An item that was left alone, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub path: std::path::PathBuf,
    pub kind: &'static str,
}

impl Skipped {
    pub const PIPE: &'static str = "named pipe";
    pub const SOCKET: &'static str = "Unix socket";
    pub const CHARACTER: &'static str = "character device";
    pub const BLOCK: &'static str = "block device";
    pub const OTHER: &'static str = "special file";
    pub const EVICTED: &'static str = "only in iCloud";
    pub const CONFLICT: &'static str = "conflict";
    pub const DENIED: &'static str = "permission denied";
    pub const GONE: &'static str = "no longer there";
    pub const EXISTS: &'static str = "already at the destination";
    pub const CHANGED: &'static str = "changed at the destination";
    pub const FAILED: &'static str = "could not copy";
    pub const UNVERIFIED: &'static str = "failed verification";
    pub const CLASH: &'static str = "names that clash on the destination disk";

    /// Every kind. Between two computers, a kind travels as its index here.
    pub(crate) const KINDS: [&'static str; 14] = [
        Self::PIPE,
        Self::SOCKET,
        Self::CHARACTER,
        Self::BLOCK,
        Self::OTHER,
        Self::EVICTED,
        Self::CONFLICT,
        Self::DENIED,
        Self::GONE,
        Self::EXISTS,
        Self::CHANGED,
        Self::FAILED,
        Self::UNVERIFIED,
        Self::CLASH,
    ];

    /// The copy is missing something a person would expect in it. Pipes and
    /// other special files are never copied, and a file that went away while
    /// Whisk ran is simply gone.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.kind,
            Self::EVICTED
                | Self::CONFLICT
                | Self::DENIED
                | Self::EXISTS
                | Self::CHANGED
                | Self::FAILED
                | Self::UNVERIFIED
                | Self::CLASH
        )
    }
}
