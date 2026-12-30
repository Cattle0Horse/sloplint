use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(sloplint::cli::run_main())
}
