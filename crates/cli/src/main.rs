use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use aion_engine::analyze::{self, Analysis};
use aion_engine::check::{
    self, Checked, Inspected, InspectedInstrument, InspectedPattern, InspectedSound, SoundSettings,
};
use aion_engine::diagnostic::Diagnostic;
use aion_engine::engines::{ParamSpec, Status, Warp};
use aion_engine::export::{self, Bounce, Bounced, Exported, Profile};
use aion_engine::init::{self, Initialized};
use aion_engine::live::Preview;
use aion_engine::osc;
use aion_engine::pattern::Params;
use aion_engine::play::{self, Change, Line, Playback, Reason, Reload, Request, Start};
use aion_engine::report::{Envelope, Error};
use aion_engine::supercollider::SearchEnv;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use serde::Serialize;

mod keyboard;
mod monitor;
mod presentation;
mod signals;

use keyboard::Keyboard;
use monitor::Style;
use monitor::live::{Desk, Monitor};
use monitor::theme::Theme;
use presentation::{Presentation, Terminal, Wanted};

const SCRIPTING_HELP: &str = "Scripting: start with `aion check --json`, which opens no \
audio device and sends no MIDI. `aion play --help` covers output modes and safe playback.";

const PLAY_HELP: &str = "\
Output:
  In a terminal, a pattern shows as a small grid that follows what plays, with
  errors above it. Space pauses it and resumes on the next step. The grid
  shows Aion's own clock, and an output with a delay is heard later. Below it,
  `Mix` shows how loud Aion's own sounds were in the last two seconds. With
  --sound, a single sound shows how loud it was from its start on, and reads no
  keys.

  --json prints one JSON object per line, and comes before all else. --plain
  asks for an ordinary line log, in a terminal too. You get one as well with
  --once, with a batch, when TERM is unset, `dumb` or `unknown`, and unless
  stdin and stdout are both a terminal that runs aion in the foreground and
  gives it the keys. A line log reads no input and has no terminal control
  codes. Ctrl-C stops playing.

Scripting and safe checks:
  Start with `aion check --json`, which opens no audio device and sends no MIDI.
  To audition one sound silently and exit when it finishes:
    AION_SILENT=1 aion play patterns/first.js --sound kick --once --json
  A pattern loop, and a sound without --once, play until they are stopped.

  AION_SILENT=1 only mutes the audio after the limiter. The audio device is
  still opened, and MIDI notes, clock, start, continue and stop are still sent.
  To check a pattern without any device, use `aion check` or
  `aion export <file.js> --pattern`. --json is no permission to trigger external
  hardware.";

/// Make Digitakt samples and patterns from JavaScript, with SuperCollider.
#[derive(Parser)]
#[command(name = "aion", version, after_help = SCRIPTING_HELP)]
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
    /// Render sounds of a .js file, or its pattern, to WAV files in exports/.
    Export {
        /// The .js file, from the library root.
        file: PathBuf,
        /// Only this sound (kick, kicks-3) or batch (kicks).
        #[arg(long)]
        sound: Option<String>,
        #[arg(long, value_enum, default_value_t)]
        profile: ProfileArg,
        /// Export the pattern as one WAV: its cycles and what rings on.
        #[arg(long, conflicts_with = "sound")]
        pattern: bool,
        /// How many cycles of the pattern, 1 if not given.
        #[arg(long, requires = "pattern", value_parser = clap::value_parser!(u32).range(1..))]
        cycles: Option<u32>,
        /// Make a loop as long as the cycles, with the tail added to its start.
        #[arg(long, requires = "pattern")]
        tail_wrap: bool,
    },
    /// Loop the pattern of a .js file through the speakers until Ctrl-C, and
    /// change it when a file is saved.
    #[command(after_help = PLAY_HELP)]
    Play {
        /// The .js file, from the library root.
        file: PathBuf,
        /// Play this sound (kick, kicks-3) or batch (kicks) instead, and again
        /// after each save.
        #[arg(long)]
        sound: Option<String>,
        /// End after playing the sound or batch once.
        #[arg(long, requires = "sound")]
        once: bool,
        /// Print an ordinary line log, in a terminal too.
        #[arg(long)]
        plain: bool,
        #[arg(long, value_enum, default_value_t)]
        preview: PreviewArg,
        /// The audio output to use instead of audio_device in aion.json.
        #[arg(long)]
        device: Option<String>,
        /// The port for MIDI tracks to use instead of midi_device in aion.json.
        #[arg(long, value_name = "NAME")]
        midi: Option<String>,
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

#[derive(Clone, Copy, Default, ValueEnum)]
enum PreviewArg {
    /// Mono, and a new hit cuts off the last one on its track.
    #[default]
    Digitakt,
    /// Stereo, and hits ring over each other.
    Stereo,
}

impl From<PreviewArg> for Preview {
    fn from(preview: PreviewArg) -> Self {
        match preview {
            PreviewArg::Digitakt => Preview::Digitakt,
            PreviewArg::Stereo => Preview::Stereo,
        }
    }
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
    let mut args: Vec<_> = std::env::args_os().collect();
    // Read from the raw arguments too, so a failed parse is still reported in
    // the requested format.
    let wants_json = args
        .iter()
        .skip(1)
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    // The only option before a command is --json, which takes no value.
    let mut commands = args
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, a)| !a.as_encoded_bytes().starts_with(b"-"));
    let (first, second) = (commands.next(), commands.next());
    let help_at = first.filter(|(_, a)| *a == "help").map(|(at, _)| at);
    let is_play = match help_at {
        Some(_) => second.is_some_and(|(_, a)| a == "play"),
        None => first.is_some_and(|(_, a)| a == "play"),
    };
    if let Some(at) = help_at {
        move_json_before(&mut args, at);
    }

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
                profile,
                pattern: true,
                cycles,
                tail_wrap,
                ..
            }) => run(
                cli.json,
                |root, env| {
                    let bounce = Bounce {
                        cycles: cycles.unwrap_or(1),
                        tail_wrap,
                        profile: profile.into(),
                    };
                    export::export_pattern(root, env, &file, bounce)
                },
                show_bounced,
            ),
            Some(Command::Export {
                file,
                sound,
                profile,
                ..
            }) => run_partly(
                cli.json,
                |root, env| export::export(root, env, &file, sound.as_deref(), profile.into()),
                show_exported,
                export_failure,
            ),
            Some(Command::Play {
                file,
                sound,
                once,
                plain,
                preview,
                device,
                midi,
            }) => run_playback(
                Wanted {
                    json: cli.json,
                    plain,
                    once,
                },
                &Request {
                    file: &file,
                    sound: sound.as_deref(),
                    once,
                    preview: preview.into(),
                    device: device.as_deref(),
                    midi: midi.as_deref(),
                },
            ),
        },
        Err(e) if e.kind() == ErrorKind::DisplayHelp => {
            if wants_json && is_play {
                let help = serde_json::json!({"type": "help", "help": e.to_string()});
                print(&help.to_string())
            } else if wants_json {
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
                if is_play {
                    print_line(true, &error.into());
                } else {
                    let _ = print(&Envelope::<()>::failure(error).to_json());
                }
            } else {
                let _ = e.print();
            }
            ExitCode::from(2)
        }
    }
}

/// Moves every `--json` after the `help` command, which is at `at`, to before
/// it. That command takes each word after it for the name of a command.
fn move_json_before(args: &mut Vec<OsString>, at: usize) {
    let after = args.split_off(at + 1);
    let (json, others): (Vec<_>, Vec<_>) = after.into_iter().partition(|a| a == "--json");
    args.extend(others);
    args.splice(at..at, json);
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
    match library_root().and_then(|root| command(&root, &SearchEnv::from_process())) {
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

fn library_root() -> Result<PathBuf, Error> {
    std::env::current_dir().map_err(|e| {
        let message = format!("could not find the current directory: {e}");
        Error::new("library_unreadable", message)
    })
}

/// Runs `aion play`, which prints lines while it plays.
fn run_playback(wanted: Wanted, request: &Request) -> ExitCode {
    let prepared =
        library_root().and_then(|root| play::prepare(&root, &SearchEnv::from_process(), request));
    let (mut playback, warnings) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            print_line(wanted.json, &error.into());
            return ExitCode::FAILURE;
        }
    };
    let mut presentation = presentation::choose(wanted, playback.material(), &Terminal::detect());

    // Until here, Ctrl-C just ends the program. From here on, that would leave
    // the terminal without its settings.
    let stop = Arc::new(AtomicBool::new(false));
    signals::stop_on_signal(&stop);
    let mut keyboard = None;
    if let Presentation::Monitor { keys } = presentation {
        keyboard = if keys {
            Keyboard::acquire()
        } else {
            Keyboard::unread()
        };
        if keyboard.is_none() {
            presentation = Presentation::Plain;
        }
    }
    let json = match presentation {
        Presentation::Json => true,
        Presentation::Plain | Presentation::Monitor { .. } => false,
    };
    // Read once, so an edit counts from the next `aion play`.
    let (theme, theme_warning) = Theme::at_startup(presentation, |name| std::env::var_os(name));
    if let Some(warning) = theme_warning {
        let _ = writeln!(std::io::stderr(), "aion: {warning}");
    }
    for warning in warnings {
        print_line(json, &Line::Warning(warning));
    }

    let (reason, printed) = match keyboard {
        Some(keyboard) => {
            let style = Style::from_env(theme, |name| std::env::var_os(name));
            let monitor = Monitor::new(playback.timeline(), style).with_levels(playback.meter());
            play_and_draw(playback, &stop, monitor, &keyboard)
        }
        None => play_and_print(playback, &stop, json),
    };
    if printed && reason != Reason::Failed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Plays on another thread, so that a terminal that is slow to print does not
/// hold up the beat. Also returns whether everything was printed.
fn play_and_print(playback: Playback, stop: &Arc<AtomicBool>, json: bool) -> (Reason, bool) {
    let (sender, lines) = mpsc::channel();
    std::thread::scope(|scope| {
        let player = scope.spawn(move || playback.run(stop.clone(), &sender));
        let mut printed = true;
        for line in lines {
            if printed && !print_line(json, &line) {
                // Nobody reads this any more.
                printed = false;
                stop.store(true, Ordering::Relaxed);
            }
        }
        (player.join().unwrap_or(Reason::Failed), printed)
    })
}

/// Like [`play_and_print`], but shows a grid or a trace in the terminal. Yet
/// another thread takes in the lines, so that none pile up while the terminal is
/// slow, and one more takes in the keys and follows Ctrl-Z.
fn play_and_draw(
    playback: Playback,
    stop: &Arc<AtomicBool>,
    monitor: Monitor,
    keyboard: &Keyboard,
) -> (Reason, bool) {
    let desk = Desk::new(monitor, osc::now);
    // There is none for a sound.
    let transport = playback.transport();
    desk.show(transport.clone());
    let (sender, lines) = mpsc::channel();
    std::thread::scope(|scope| {
        let _watched = keyboard.watched();
        scope.spawn(|| keyboard.watch(&desk, transport.as_ref(), stop));
        let player = scope.spawn(move || playback.run(stop.clone(), &sender));
        scope.spawn(|| desk.listen(lines));
        let printed = desk.draw(&mut std::io::stdout(), presentation::size);
        if !printed {
            // Nobody sees this any more.
            stop.store(true, Ordering::Relaxed);
        }
        (player.join().unwrap_or(Reason::Failed), printed)
    })
}

/// Prints one line of `aion play`. Returns whether that worked.
fn print_line(json: bool, line: &Line) -> bool {
    let text = if json {
        serde_json::to_string(line).unwrap_or_else(|e| {
            let message = format!("could not encode a line: {e}");
            serde_json::json!({"type": "error", "code": "internal", "message": message}).to_string()
        })
    } else {
        match line {
            Line::Start(start) => show_start(start),
            Line::Sound(sound) => show_sound(sound),
            Line::Bar { cycle, bar } => format!("cycle {cycle}, bar {bar}"),
            Line::Clip { over_db } => {
                format!("clipping: {over_db:.1} dB too loud, held back by the limiter; lower amp")
            }
            Line::Reload(reload) => show_reload(reload),
            Line::Warning(warning) => {
                print_diagnostics(std::slice::from_ref(warning));
                return true;
            }
            Line::Error {
                message,
                diagnostics,
                ..
            } => {
                print_diagnostics(diagnostics);
                let _ = writeln!(std::io::stderr(), "aion: {message}");
                return true;
            }
            Line::Stop { .. } => "stopped".to_owned(),
        }
    };
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", text.trim_end())
        .and_then(|()| stdout.flush())
        .is_ok()
}

// Writing to a string cannot fail.
fn show_start(start: &Start) -> String {
    let mut text = format!("playing {}", start.file);
    if let Some(sounds) = &start.sounds {
        let _ = write!(text, ": {}", sounds.join(", "));
    }
    let preview = match start.preview {
        Preview::Digitakt => "digitakt (mono)",
        Preview::Stereo => "stereo",
    };
    let device = start.device.as_deref().unwrap_or("the default output");
    let _ = write!(text, "\n  preview {preview}, to {device}");
    if start.silent {
        text.push_str(", muted by AION_SILENT");
    }
    if let Some(midi) = &start.midi {
        let _ = write!(text, "\n  MIDI to {midi}");
    }
    text.push('\n');
    if let Some(pattern) = &start.pattern {
        text.push_str(&show_pattern(pattern));
    }
    text
}

fn show_reload(reload: &Reload) -> String {
    let what = match (reload.change, &reload.pattern) {
        (Change::Parameter, _) => "new parameters".to_owned(),
        (Change::Structural, Some(pattern)) => {
            format!("new pattern from the next bar\n{}", show_pattern(pattern))
        }
        (Change::Structural, None) => "new sounds".to_owned(),
        (Change::Engine, _) => format!("engine {}", reload.engines.join(", ")),
        (Change::None, _) => "nothing to change".to_owned(),
    };
    format!("reloaded: {what}")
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
            text.push_str(&show_pattern(pattern));
        }
    }
    text
}

// Writing to a string cannot fail.
fn show_pattern(pattern: &InspectedPattern) -> String {
    let mut text = format!(
        "  pattern: {} bpm, bars {}, swing {}, seed {}\n",
        pattern.bpm, pattern.bars, pattern.swing, pattern.seed
    );
    for (index, track) in pattern.tracks.iter().enumerate() {
        let steps: String = track
            .steps
            .iter()
            .enumerate()
            .map(|(i, step)| {
                if step.is_some() {
                    'x'
                } else if track.ties.binary_search(&i).is_ok() {
                    '-'
                } else {
                    '.'
                }
            })
            .collect();
        let settings = match &track.instrument {
            InspectedInstrument::Sound(sound) => show_settings(sound),
            InspectedInstrument::Midi { midi } => {
                format!("MIDI channel {}, note {}", midi.channel, midi.note)
            }
        };
        let _ = writeln!(text, "    track {}: {steps}  {settings}", index + 1);
        for (step, params) in track.steps.iter().enumerate() {
            if let Some(params) = params.as_ref().filter(|params| !params.is_empty()) {
                let _ = writeln!(text, "      step {}: {}", step + 1, show_params(params));
            }
        }
    }
    text
}

// Writing to a string cannot fail.
fn show_bounced(bounced: &Bounced) -> String {
    let level = match bounced.peak_dbfs {
        Some(level) => format!("{level:.1} dBFS"),
        None => "silent".to_owned(),
    };
    let mut text = format!(
        "{}: cycles {}{}, {:.3} s, peak {level}, SuperCollider {}\n",
        bounced.path,
        bounced.cycles,
        if bounced.tail_wrap {
            ", tail wrapped"
        } else {
            ""
        },
        bounced.duration,
        bounced.sc_version,
    );
    for warning in &bounced.warnings {
        let _ = writeln!(text, "  warning: {warning}");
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
