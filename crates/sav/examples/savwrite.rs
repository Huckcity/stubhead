//! Convert a data file: read it and write it back as `.sav`, `.zsav` or `.por`.
//!
//! Usage: savwrite <input> <output>

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: savwrite <input> <output>");
        return ExitCode::from(2);
    }
    match run(&args[0], &args[1]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("savwrite: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(input: &str, output: &str) -> stubhead_core::Result<()> {
    let ds = stubhead_sav::read_path(input)?;
    stubhead_sav::write_path(output, &ds)
}
