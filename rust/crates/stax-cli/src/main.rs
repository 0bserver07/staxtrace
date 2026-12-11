//! The `stax` binary — a thin shell over [`stax_cli`].

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    // M8 of the 2026-11-13 review: keep an existing data dir private to its
    // owner (one stat; never creates the directory).
    stax_core::settings::tighten_app_dir(&stax_core::settings::app_dir());
    match stax_cli::run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("stax: {error:#}");
            ExitCode::FAILURE
        }
    }
}
