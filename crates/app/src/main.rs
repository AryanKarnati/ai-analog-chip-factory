//! The program `factory`: see `factory_app::cli`.

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    factory_app::cli::main(&args)
}
