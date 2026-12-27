//! Release signing and manifest helper for Zeal.
//!
//! Subcommands:
//!   keygen <private-file>
//!   manifest <version> <date> <file>...
//!   sign <manifest>
//!   verify <manifest> <signature> <public-key>

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let signing_key = std::env::var("ZEAL_UPDATE_SIGNING_KEY").ok();
    let mut stdout = std::io::stdout();
    match zeal_update::tool::run(&args, signing_key.as_deref(), &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("release_tool: {msg}");
            ExitCode::FAILURE
        }
    }
}
