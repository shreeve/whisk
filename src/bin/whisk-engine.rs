//! PairSync's bundled SSH peer. No standalone copy or channel entry points.
fn main() -> std::process::ExitCode {
    let mut args = std::env::args_os().skip(1);
    if let (Some(mode), None) = (args.next(), args.next()) {
        if mode == "--version" {
            println!("whisk {}", env!("CARGO_PKG_VERSION"));
            return std::process::ExitCode::SUCCESS;
        }
        if let Err(error) = whisk::engine_helper(&mode) {
            eprintln!("whisk: {error}");
        } else {
            return std::process::ExitCode::SUCCESS;
        }
    }
    std::process::ExitCode::FAILURE
}
