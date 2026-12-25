use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aion_engine::check::{self, Checked, Inspected, InspectedSound, SoundSettings};
use aion_engine::diagnostic::Diagnostic;
use aion_engine::engines::{ParamSpec, Status, Warp};
use aion_engine::init::{self, Initialized};
use aion_engine::pattern::Params;
use aion_engine::report::{Envelope, Error};
use aion_engine::supercollider::SearchEnv;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};
use serde::Serialize;

/// Make Digitakt samples and patterns from JavaScript, with SuperCollider.
#[derive(Parser)]
#[command(name = "aion", version)]
struct Cli {
    /// Print results and errors as JSON.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Make a new library with starter engines in an empty or new directory.
    Init { dir: PathBuf },
    /// Compile changed engines and check every sound and pattern against them.
    Check,
    /// List the engines with their parameters, and what each .js file holds.
    Inspect,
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
        Ok(cli) => match cli.command {
            None => help(cli.json),
            Some(Command::Init { dir }) => {
                run(cli.json, |_, env| init::init(&dir, env), show_initialized)
            }
            Some(Command::Check) => run(cli.json, check::check, show_checked),
            Some(Command::Inspect) => run(cli.json, check::inspect, show_inspected),
        },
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

/// Runs a command on the library in the current directory and prints its result,
/// using `show` unless JSON is wanted.
fn run<T: Serialize>(
    json: bool,
    command: impl FnOnce(&Path, &SearchEnv) -> Result<(T, Vec<Diagnostic>), Error>,
    show: impl FnOnce(&T) -> String,
) -> ExitCode {
    let result = std::env::current_dir()
        .map_err(|e| {
            let message = format!("could not find the current directory: {e}");
            Error::new("library_unreadable", message)
        })
        .and_then(|root| command(&root, &SearchEnv::from_process()));
    match result {
        Ok((result, diagnostics)) if json => {
            print(&Envelope::success(result, diagnostics).to_json())
        }
        Ok((result, diagnostics)) => {
            print_diagnostics(&diagnostics);
            print(show(&result).trim_end())
        }
        Err(error) => {
            if json {
                let _ = print(&Envelope::<()>::failure(error).to_json());
            } else {
                print_diagnostics(&error.diagnostics);
                let _ = writeln!(std::io::stderr(), "aion: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn print_diagnostics(diagnostics: &[Diagnostic]) {
    let mut stderr = std::io::stderr().lock();
    for diagnostic in diagnostics {
        let _ = writeln!(stderr, "{diagnostic}");
    }
}

fn show_initialized(initialized: &Initialized) -> String {
    format!(
        "ok: new library in {} for SuperCollider {}; run `aion check` in it",
        initialized.library, initialized.sc_version
    )
}

fn show_checked(checked: &Checked) -> String {
    let compiled = checked
        .engines
        .iter()
        .filter(|engine| engine.status == Status::Compiled)
        .count();
    format!(
        "ok: {} engines ({compiled} compiled, {} unchanged), {} .js files",
        checked.engines.len(),
        checked.engines.len() - compiled,
        checked.files.len(),
    )
}

// Writing to a string cannot fail.
fn show_inspected(inspected: &Inspected) -> String {
    let mut text = String::new();
    for engine in &inspected.engines {
        let _ = writeln!(text, "engine {}", engine.name);
        for (name, spec) in &engine.specs {
            let _ = writeln!(text, "  {name}: {}", show_spec(spec));
        }
    }
    for file in &inspected.files {
        let _ = writeln!(text, "{}", file.file);
        for sound in &file.sounds {
            let _ = writeln!(text, "  sound {}", show_sound(sound));
        }
        for batch in &file.batches {
            let _ = writeln!(text, "  batch {}", batch.name);
            for sound in &batch.sounds {
                let _ = writeln!(text, "    {}", show_sound(sound));
            }
        }
        if let Some(pattern) = &file.pattern {
            let _ = writeln!(
                text,
                "  pattern: {} bpm, bars {}, swing {}, seed {}",
                pattern.bpm, pattern.bars, pattern.swing, pattern.seed
            );
            for (index, track) in pattern.tracks.iter().enumerate() {
                let steps: String = track
                    .steps
                    .iter()
                    .map(|step| if step.is_some() { 'x' } else { '.' })
                    .collect();
                let settings = show_settings(&track.sound);
                let _ = writeln!(text, "    track {}: {steps}  {settings}", index + 1);
                for (step, params) in track.steps.iter().enumerate() {
                    if let Some(params) = params.as_ref().filter(|params| !params.is_empty()) {
                        let _ = writeln!(text, "      step {}: {}", step + 1, show_params(params));
                    }
                }
            }
        }
    }
    text
}

fn show_spec(spec: &ParamSpec) -> String {
    let warp = match &spec.warp {
        Warp::Named(name) => name.clone(),
        Warp::Curve(curve) => format!("curve {curve}"),
    };
    let units = if spec.units.is_empty() {
        String::new()
    } else {
        format!(" {}", spec.units)
    };
    format!(
        "{} to {}{units}, {warp}, default {}",
        spec.min, spec.max, spec.default
    )
}

fn show_sound(sound: &InspectedSound) -> String {
    format!("{}: {}", sound.name, show_settings(&sound.settings))
}

fn show_settings(sound: &SoundSettings) -> String {
    let mut text = format!("{} {{ {} }}", sound.engine, show_params(&sound.params));
    if let Some(duration) = sound.duration {
        let _ = write!(text, ", duration {duration}");
    }
    let _ = write!(text, ", seed {}", sound.seed);
    if sound.vary {
        text.push_str(", vary");
    }
    text
}

fn show_params(params: &Params) -> String {
    let params: Vec<_> = params
        .iter()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect();
    params.join(", ")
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
