mod cli;
mod source;
mod store;

use std::process::ExitCode;

/// Runs the command line and reports errors with their causes.
fn main() -> ExitCode {
    match cli::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
