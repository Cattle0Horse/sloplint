//! CLI entrypoint, subcommand routing, and exit-code contract.

mod args;
mod hook;
mod init;
mod runner;

use std::io;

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
    run(
        std::env::args_os(),
        &cwd,
        io::stdin().lock(),
        io::stdout().lock(),
        io::stderr().lock(),
    )
}
