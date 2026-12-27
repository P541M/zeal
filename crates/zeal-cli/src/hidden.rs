//! Hidden internal helper subcommands dispatched before CLI parsing, config, or logging.

use std::ffi::OsString;

/// Returns `Some(exit_code)` if `args[1]` is a hidden helper subcommand.
pub fn dispatch(args: &[OsString]) -> Option<i32> {
    // Sandboxes start this program again as their launcher.
    if let Ok(exe) = std::env::current_exe() {
        zeal_sandbox::register_launcher(exe);
    }
    let subcommand = args.get(1)?.to_str()?;
    if subcommand == zeal_browser::host::HOST_SUBCOMMAND {
        return Some(zeal_browser::host::run_host(args.iter().skip(2).cloned()));
    }
    if subcommand == zeal_sandbox::EXEC_SUBCOMMAND {
        return Some(zeal_sandbox::run_exec(args.iter().skip(2).cloned()));
    }
    None
}
