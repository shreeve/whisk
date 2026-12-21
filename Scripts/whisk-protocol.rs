// Build-time probe against the same Cargo build as the linked static library.
fn main() -> std::io::Result<()> {
    whisk::engine_helper(std::ffi::OsStr::new("--whisk-engine-protocol"))
}
