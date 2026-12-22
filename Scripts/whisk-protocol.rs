// Build-time probe against the same Cargo build as the linked static library.
fn main() -> std::io::Result<()> {
    let header = std::env::args_os().nth(1).expect("provide the Whisk C header");
    if std::fs::read(header)? != whisk::ENGINE_HEADER {
        return Err(std::io::Error::other("Whisk library and C header differ"));
    }
    whisk::engine_helper(std::ffi::OsStr::new("--whisk-engine-protocol"))
}
