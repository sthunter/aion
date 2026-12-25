use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aion_engine::analyze::{self, Analysis};
use aion_engine::check::{self, Checked, Inspected, InspectedSound, SoundSettings};
use aion_engine::diagnostic::Diagnostic;
use aion_engine::engines::{ParamSpec, Status, Warp};
use aion_engine::export::{self, Exported, Profile};
use aion_engine::init::{self, Initialized};
use aion_engine::pattern::Params;
use aion_engine::report::{Envelope, Error};
use aion_engine::supercollider::SearchEnv;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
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
    /// Render sounds of a .js file to WAV files in exports/.
    Export {
        /// The .js file, from the library root.
        file: PathBuf,
        /// Only this sound (kick, kicks-3) or batch (kicks).
        #[arg(long)]
        sound: Option<String>,
        #[arg(long, value_enum, default_value_t)]
        profile: ProfileArg,
    },
    /// Measure a WAV file: levels, loudness, brightness, onsets and more.
    Analyze {
        /// A 16-bit, 24-bit or 32-bit float WAV.
        file: PathBuf,
    },
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum ProfileArg {
    /// 48 kHz, 16-bit, mono.
    #[default]
    #[value(name = "digitakt-1")]
    Digitakt1,
    /// 48 kHz, 24-bit, stereo.
    Stereo,
}

impl From<ProfileArg> for Profile {
    fn from(profile: ProfileArg) -> Self {
        match profile {
            ProfileArg::Digitakt1 => Profile::Digitakt1,
            ProfileArg::Stereo => Profile::Stereo,
        }
    }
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
            Some(Command::Analyze { file }) => run(
                cli.json,
                |dir, _| Ok((analyze::analyze(dir, &file)?, Vec::new())),
                show_analysis,
            ),
            Some(Command::Export {
                file,
                sound,
                profile,
            }) => run_partly(
                cli.json,
                |root, env| export::export(root, env, &file, sound.as_deref(), profile.into()),
                show_exported,
                export_failure,
            ),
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
    run_partly(json, command, show, |_| None)
}

/// Like [`run`] for a command that can fail in part. `failure` gives the error
/// for such a result.
fn run_partly<T: Serialize>(
    json: bool,
    command: impl FnOnce(&Path, &SearchEnv) -> Result<(T, Vec<Diagnostic>), Error>,
    show: impl FnOnce(&T) -> String,
    failure: impl FnOnce(&T) -> Option<Error>,
) -> ExitCode {
    let result = std::env::current_dir()
        .map_err(|e| {
            let message = format!("could not find the current directory: {e}");
            Error::new("library_unreadable", message)
        })
        .and_then(|root| command(&root, &SearchEnv::from_process()));
    match result {
        Ok((result, diagnostics)) => {
            let error = failure(&result);
            if json {
                return match error {
                    None => print(&Envelope::success(result, diagnostics).to_json()),
                    Some(mut error) => {
                        error.diagnostics = diagnostics;
                        let _ = print(&Envelope::partial(result, error).to_json());
                        ExitCode::FAILURE
                    }
                };
            }
            print_diagnostics(&diagnostics);
            let text = show(&result);
            let printed = if text.is_empty() {
                ExitCode::SUCCESS
            } else {
                print(text.trim_end())
            };
            match error {
                None => printed,
                Some(error) => {
                    let _ = writeln!(std::io::stderr(), "aion: {error}");
                    ExitCode::FAILURE
                }
            }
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

// Writing to a string cannot fail.
fn show_exported(exported: &Exported) -> String {
    let level = |level: Option<f64>| match level {
        Some(level) => format!("{level:.1} dBFS"),
        None => "silent".to_owned(),
    };
    let mut text = String::new();
    for sound in &exported.sounds {
        let _ = writeln!(
            text,
            "{}: {} {{ {} }}, seed {}, {:.3} s, peak {} (rendered at {}), SuperCollider {}",
            sound.path,
            sound.engine,
            show_params(&sound.params),
            sound.seed,
            sound.duration,
            level(sound.peak_dbfs),
            level(sound.rendered_peak_dbfs),
            sound.sc_version,
        );
        for warning in &sound.warnings {
            let _ = writeln!(text, "  warning: {warning}");
        }
    }
    text
}

fn export_failure(exported: &Exported) -> Option<Error> {
    if exported.failed.is_empty() {
        return None;
    }
    let total = exported.failed.len() + exported.sounds.len();
    let message = format!(
        "could not export {} of {total} sounds: {}",
        exported.failed.len(),
        exported.failed.join(", ")
    );
    Some(Error::new("export_failed", message))
}

// Writing to a string cannot fail.
fn show_analysis(analysis: &Analysis) -> String {
    let number = |value: Option<f64>, digits: usize, unit: &str| match value {
        Some(value) => format!("{value:.digits$} {unit}"),
        None => "none".to_owned(),
    };
    let onsets: Vec<_> = analysis
        .onsets
        .iter()
        .map(|onset| format!("{onset:.3}"))
        .collect();
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{}: {} Hz, {}-bit, {}, {:.3} s",
        analysis.file,
        analysis.sample_rate,
        analysis.bits,
        if analysis.channels == 1 {
            "mono"
        } else {
            "stereo"
        },
        analysis.duration
    );
    for (name, value) in [
        ("peak", number(analysis.peak_dbfs, 2, "dBFS")),
        ("rms", number(analysis.rms_dbfs, 2, "dBFS")),
        ("loudness", number(analysis.lufs, 2, "LUFS")),
        (
            "spectral centroid",
            number(analysis.spectral_centroid_hz, 0, "Hz"),
        ),
        ("onsets (s)", onsets.join(", ")),
        ("dc offset", format!("{:.5}", analysis.dc_offset)),
        ("tail", number(analysis.tail_seconds, 3, "s")),
        ("mono loss", number(analysis.mono_loss_db, 2, "dB")),
    ] {
        let value = if value.is_empty() { "none" } else { &value };
        let _ = writeln!(text, "  {name}: {value}");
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
