// Print the protocol of the library that the app links, after checking that the
// library was built with this C header.
fn main() -> std::io::Result<()> {
    let header = std::env::args_os().nth(1).expect("provide the Whisk C header");
    if std::fs::read(header)? != whisk::ENGINE_HEADER {
        return Err(std::io::Error::other("Whisk library and C header differ"));
    }
    whisk::helper(std::ffi::OsStr::new("--whisk-engine-protocol"))
}
