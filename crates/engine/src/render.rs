//! Rendering offline with `scsynth -N`, which opens no audio device.

use std::fs::{self, File};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::osc::{Arg, message};
use crate::pattern::Params;
use crate::process::Scratch;
use crate::wav::{self, FloatWav};

pub const RATE: u32 = 48000;
pub const CHANNELS: u16 = 2;

/// The group that holds the voice, so that releasing a voice that already
/// ended is not an error.
const GROUP: i32 = 1;
const VOICE: i32 = 1000;

/// `scsynth` works in blocks of this many frames.
const BLOCK: usize = 64;

/// How long a render may take, besides [`TIME_PER_SECOND`].
const BASE_TIME: Duration = Duration::from_secs(60);
/// More for each second of sound. Offline rendering is normally much faster
/// than real time, so only a stuck one takes this long.
const TIME_PER_SECOND: f64 = 4.0;

/// One voice to render, from time 0.
#[derive(Debug, Clone, Copy)]
pub struct Voice<'a> {
    pub engine: &'a str,
    /// The compiled SynthDef.
    pub synthdef: &'a [u8],
    pub params: &'a Params,
    pub seed: u32,
    /// Seconds until the gate goes to 0.
    pub release: Option<f64>,
    /// Seconds to render.
    pub length: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    /// Interleaved, with [`CHANNELS`] channels at [`RATE`]. Can hold NaN.
    pub samples: Vec<f32>,
    /// Whether the voice was still running at the end.
    pub running: bool,
}

/// Renders one voice in an `scsynth` of its own, so that nothing else can
/// change the result.
pub fn render(scsynth: &Path, voice: &Voice) -> Result<Rendered, String> {
    let directory =
        Scratch::new("render").map_err(|e| format!("could not make a temporary folder: {e}"))?;
    let path = |name: &str| directory.0.join(name);
    fs::write(path("score.osc"), score(voice))
        .map_err(|e| format!("could not write the score: {e}"))?;
    let posted = run(scsynth, &directory.0, voice.length)?;
    if let Some(problem) = problem(&posted) {
        return Err(format!("scsynth reported: {problem}"));
    }

    let unreadable = |e: String| format!("could not read what scsynth rendered: {e}");
    let bytes = fs::read(path("raw.wav")).map_err(|e| unreadable(e.to_string()))?;
    let FloatWav {
        rate,
        channels,
        mut samples,
    } = wav::read_float(&bytes).map_err(unreadable)?;
    if (rate, channels) != (RATE, CHANNELS) {
        return Err(unreadable(format!(
            "it has {channels} channels at {rate} Hz, not {CHANNELS} at {RATE} Hz"
        )));
    }
    let frames = samples.len() / usize::from(CHANNELS);
    let asked = (voice.length * f64::from(RATE)).round() as usize;
    // A full disk ends the file early without failing the render.
    if frames + 2 * BLOCK < asked {
        return Err(unreadable(format!("it holds only {frames} frames")));
    }
    // It ends with a whole block.
    samples.truncate(asked * usize::from(CHANNELS));
    // The tree is the last thing that the score asks for.
    let voice_line = format!("{VOICE} {}", voice.engine);
    let running = posted
        .rsplit_once("NODE TREE")
        .ok_or("scsynth did not play the score to its end")?
        .1
        .lines()
        .any(|line| line.trim() == voice_line);
    Ok(Rendered { samples, running })
}

/// Runs `scsynth` on the score in `directory` and returns what it printed.
fn run(scsynth: &Path, directory: &Path, length: f64) -> Result<String, String> {
    let failed = |e: std::io::Error| format!("could not run {}: {e}", scsynth.display());
    let log = directory.join("posted.txt");
    let output = File::create(&log).map_err(failed)?;
    let mut child = Command::new(scsynth)
        .args(["-N", "score.osc", "_", "raw.wav"])
        .args([&RATE.to_string(), "WAV", "float"])
        .args(["-o", &CHANNELS.to_string()])
        // Do not load the SynthDefs that the user keeps for other work.
        .args(["-D", "0"])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stderr(output.try_clone().map_err(failed)?)
        .stdout(output)
        .spawn()
        .map_err(failed)?;

    let limit = BASE_TIME + Duration::from_secs_f64(length * TIME_PER_SECOND);
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match result {
                    Err(e) => failed(e),
                    Ok(_) => format!("scsynth did not finish within {} seconds", limit.as_secs()),
                });
            }
        }
    };
    let posted = String::from_utf8_lossy(&fs::read(&log).map_err(failed)?).into_owned();
    if status.success() {
        return Ok(posted);
    }
    if let Some(signal) = status.signal() {
        return Err(format!(
            "scsynth crashed (signal {signal}); the engine may need more than the 8 MB that \
             scsynth has for delays and reverbs, so try shorter ones"
        ));
    }
    let last = posted.lines().rev().find(|line| !line.trim().is_empty());
    Err(format!(
        "scsynth failed with {status}: {}",
        last.unwrap_or("it printed nothing").trim()
    ))
}

/// The first line that says that something was not played as asked. `scsynth`
/// carries on after these and exits with success.
pub(crate) fn problem(posted: &str) -> Option<&str> {
    const SIGNS: [&str; 4] = [
        "FAILURE IN SERVER",
        "ERROR:",
        "alloc failed",
        "exception in",
    ];
    posted
        .lines()
        .find(|line| SIGNS.iter().any(|sign| line.contains(sign)))
        .map(str::trim)
}

/// The message that starts `engine` as the node `id` in `group`, playing to the
/// bus `out`.
pub(crate) fn start_voice(
    engine: &str,
    id: i32,
    group: i32,
    out: i32,
    seed: u32,
    params: &Params,
) -> Vec<u8> {
    let mut args = vec![
        Arg::Text(engine),
        Arg::Int(id),
        Arg::Int(0),
        Arg::Int(group),
    ];
    for (name, value) in params {
        args.extend([Arg::Text(name), Arg::Float(*value as f32)]);
    }
    // The last value of a control counts, so no parameter can change these. A
    // live voice that chose its own bus could go around the safety bus.
    args.extend([
        Arg::Text("out"),
        Arg::Int(out),
        Arg::Text("gate"),
        Arg::Int(1),
        Arg::Text("seed"),
        Arg::Float(seed as f32),
    ]);
    message("/s_new", &args)
}

fn score(voice: &Voice) -> Vec<u8> {
    let start = start_voice(voice.engine, VOICE, GROUP, 0, voice.seed, voice.params);
    let mut score = [
        bundle(0.0, message("/d_recv", &[Arg::Blob(voice.synthdef)])),
        bundle(
            0.0,
            message("/g_new", &[Arg::Int(GROUP), Arg::Int(0), Arg::Int(0)]),
        ),
        bundle(0.0, start),
    ]
    .concat();
    if let Some(time) = voice.release {
        let release = [Arg::Int(GROUP), Arg::Text("gate"), Arg::Float(0.0)];
        score.extend(bundle(time, message("/n_set", &release)));
    }
    // Rendering ends at the last bundle. This one prints whether the voice is
    // still there.
    let tree = [Arg::Int(GROUP), Arg::Int(0)];
    score.extend(bundle(voice.length, message("/g_dumpTree", &tree)));
    score
}

/// One entry of a score: a bundle of one message, after its size.
fn bundle(seconds: f64, message: Vec<u8>) -> Vec<u8> {
    let time = (seconds * (1u64 << 32) as f64) as u64;
    let mut body = b"#bundle\0".to_vec();
    body.extend(time.to_be_bytes());
    body.extend((message.len() as i32).to_be_bytes());
    body.extend(message);
    let mut entry = (body.len() as i32).to_be_bytes().to_vec();
    entry.extend(body);
    entry
}
