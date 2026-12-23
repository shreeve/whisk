//! The helper that the Mac app sends to another computer, where SSH starts it.
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let result = match (args.next(), args.next()) {
        (Some(mode), None) => whisk::helper(&mode),
        _ => Err(std::io::Error::other(
            "whisk-engine is started by Whisk itself",
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("whisk: {e}");
            ExitCode::FAILURE
        }
    }
}
