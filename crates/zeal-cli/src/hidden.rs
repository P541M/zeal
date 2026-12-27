//! Hidden internal helper subcommands dispatched before CLI parsing, config, or logging.

use std::ffi::OsString;

/// Returns `Some(exit_code)` if `args[1]` is a hidden helper subcommand.
pub fn dispatch(args: &[OsString]) -> Option<i32> {
    let subcommand = args.get(1)?.to_str()?;
    if subcommand == zeal_browser::host::HOST_SUBCOMMAND {
        return Some(zeal_browser::host::run_host(args.iter().skip(2).cloned()));
    }
    None
}
