//! CLI entrypoint, subcommand routing, and exit-code contract.

mod args;
mod hook;
mod init;
mod runner;
mod tune;

use std::io::{self, IsTerminal};

pub use init::STARTER_CONFIG;
pub use runner::{EXIT_ERROR, EXIT_OK, EXIT_VIOLATIONS, run};

/// Entrypoint invoked by `main.rs`.
pub fn run_main() -> u8 {
    let cwd = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("error: failed to determine current directory: {err}");
            return EXIT_ERROR;
        }
    };
    let stdin = io::stdin();
    let stdin_is_terminal = stdin.is_terminal();
    run(
        std::env::args_os(),
        &cwd,
        stdin.lock(),
        stdin_is_terminal,
        io::stdout().lock(),
        io::stderr().lock(),
    )
}
