use std::io::Write;
use std::process::ExitCode;

use aion_engine::report::{Envelope, Error};
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};

/// Make Digitakt samples and patterns from JavaScript, with SuperCollider.
#[derive(Parser)]
#[command(name = "aion", version)]
struct Cli {
    /// Print results and errors as JSON.
    #[arg(long, global = true)]
    json: bool,
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    // Read from the raw arguments too, so a failed parse is still reported in
    // the requested format.
    let wants_json = args
        .iter()
        .skip(1)
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");

    match Cli::try_parse_from(args) {
        // There are no subcommands yet, so a bare `aion` shows the help.
        Ok(cli) => help(cli.json),
        Err(e) if e.kind() == ErrorKind::DisplayHelp => {
            if wants_json {
                success("help", e.to_string())
            } else {
                print(e.to_string().trim_end())
            }
        }
        Err(e) if e.kind() == ErrorKind::DisplayVersion => {
            if wants_json {
                success("version", env!("CARGO_PKG_VERSION").to_owned())
            } else {
                print(e.to_string().trim_end())
            }
        }
        Err(e) => {
            if wants_json {
                let error = Error::new("usage", e.to_string().trim_end());
                let _ = print(&Envelope::<()>::failure(error).to_json());
            } else {
                let _ = e.print();
            }
            ExitCode::from(2)
        }
    }
}

fn help(json: bool) -> ExitCode {
    let text = Cli::command().render_help().to_string();
    if json {
        success("help", text)
    } else {
        print(text.trim_end())
    }
}

fn success(key: &str, value: String) -> ExitCode {
    let result = serde_json::json!({ key: value });
    print(&Envelope::success(result, Vec::new()).to_json())
}

/// Writes one line to stdout. A closed pipe is a failure, not a panic.
fn print(text: &str) -> ExitCode {
    match writeln!(std::io::stdout(), "{text}") {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
