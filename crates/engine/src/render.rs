//! Rendering offline with `scsynth -N`, which opens no audio device.

use std::fs::{self, File};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::live::bus::CUT_LIMIT;
use crate::osc::{self, Arg, message};
use crate::pattern::Params;
use crate::process::Scratch;
use crate::wav::{self, FloatWav};

pub const RATE: u32 = 48000;
pub const CHANNELS: u16 = 2;

/// The real-time memory of `scsynth`, offline and live, for its `-m`: 256 MB,
/// given in KB. Delay lines come out of it, and the default of 8 MB does not
/// hold long ones.
pub(crate) const MEMORY_KB: &str = "262144";

/// The group that holds the voice, so that releasing a voice that already
/// ended is not an error.
const GROUP: i32 = 1;
const VOICE: i32 = 1000;
/// The random generator of the voice, which is alone in its `scsynth`.
const GENERATOR: i32 = 0;
/// Where a new node goes, after another one.
const AFTER: i32 = 3;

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
    let (samples, posted) = play(scsynth, &directory, &score(voice), voice.length)?;
    // The score asks for it once.
    let tree = trees(&posted)
        .last()
        .ok_or("scsynth did not play the score to its end")?;
    let running = holds_voice(tree, voice.engine);
    Ok(Rendered { samples, running })
}

/// One voice of a pattern, cut off after `cut` seconds as the preview does it:
/// its gate goes to 0, and it is freed [`CUT_LIMIT`] later if it is still there.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hit {
    /// Interleaved as in [`Rendered`], and exactly `length` long.
    pub samples: Vec<f32>,
    /// Whether it still ran when it was cut off.
    pub sounding_at_cut: bool,
    /// Whether it had to be freed, as it did not end by itself after the cut.
    pub overdue: bool,
    /// Whether it was still running at the end, without having been cut off.
    pub running: bool,
}

/// How much of a voice has to be rendered after its cut: [`CUT_LIMIT`], and a
/// block to start the cut on.
pub(crate) const CUT_ROOM: usize = CUT_LIMIT.as_millis() as usize * RATE as usize / 1000 + BLOCK;

/// Like [`render`], in a group of its own as a live voice, so that an engine
/// that frees its group still renders. `cut` is left out if there is not
/// [`CUT_ROOM`] after it within `voice.length`. Everything is freed at the end,
/// as `scsynth` 3.14.1 crashes if some units still run when it ends.
pub(crate) fn render_hit(scsynth: &Path, voice: &Voice, cut: Option<f64>) -> Result<Hit, String> {
    let directory =
        Scratch::new("render").map_err(|e| format!("could not make a temporary folder: {e}"))?;
    // Half a frame, so that the sum of two lengths cannot round to too much.
    let room = voice.length + 0.5 / f64::from(RATE);
    let cut = cut.filter(|cut| cut + seconds(CUT_ROOM) <= room);
    // `scsynth` can leave out the last block, and everything is freed after the
    // last look at the voice, so it renders a little more.
    let length = voice.length + seconds(3 * BLOCK);
    let score = hit_score(voice, cut, length);
    let (mut samples, posted) = play(scsynth, &directory, &score, length)?;
    let frames = (voice.length * f64::from(RATE)).round() as usize;
    samples.resize(frames * usize::from(CHANNELS), 0.0);

    let trees: Vec<_> = trees(&posted).collect();
    let asked = if cut.is_some() { 3 } else { 1 };
    if trees.len() != asked {
        return Err("scsynth did not play the score to its end".to_owned());
    }
    let holds = |tree: &str| holds_voice(tree, voice.engine);
    Ok(Hit {
        samples,
        sounding_at_cut: cut.is_some() && holds(trees[0]),
        overdue: cut.is_some() && holds(trees[1]),
        running: cut.is_none() && holds(trees[asked - 1]),
    })
}

/// What `scsynth` printed for each request for the node tree.
fn trees(posted: &str) -> impl Iterator<Item = &str> {
    posted.split("NODE TREE").skip(1)
}

fn holds_voice(tree: &str, engine: &str) -> bool {
    let voice = format!("{VOICE} {engine}");
    tree.lines().any(|line| line.trim() == voice)
}

/// Runs the score, and returns what was rendered in the first `length` seconds
/// and what `scsynth` printed.
fn play(
    scsynth: &Path,
    directory: &Scratch,
    score: &[u8],
    length: f64,
) -> Result<(Vec<f32>, String), String> {
    let path = |name: &str| directory.0.join(name);
    fs::write(path("score.osc"), score).map_err(|e| format!("could not write the score: {e}"))?;
    let posted = run(scsynth, &directory.0, length)?;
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
    let asked = (length * f64::from(RATE)).round() as usize;
    // A full disk ends the file early without failing the render.
    if frames + 2 * BLOCK < asked {
        return Err(unreadable(format!("it holds only {frames} frames")));
    }
    // It ends with a whole block.
    samples.truncate(asked * usize::from(CHANNELS));
    Ok((samples, posted))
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
        .args(["-m", MEMORY_KB])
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
        // What it complained about before may be the reason.
        let problem =
            problem(&posted).map(|problem| format!("; before that it reported: {problem}"));
        return Err(format!(
            "scsynth crashed (signal {signal}){}",
            problem.unwrap_or_default()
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
/// bus `out`. `generator` is the number of its random generator, which no other
/// voice that sounds at the same time may have.
pub(crate) fn start_voice(
    engine: &str,
    id: i32,
    group: i32,
    out: i32,
    seed: u32,
    generator: i32,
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
        Arg::Text("voice"),
        Arg::Int(generator),
    ]);
    message("/s_new", &args)
}

/// Turns off error messages for the rest of a bundle.
pub(crate) fn ignore_errors() -> Vec<u8> {
    message("/error", &[Arg::Int(-1)])
}

/// The messages that start a voice in `group`, and then give it a group of its
/// own with the node ID after its own. An engine can free or pause the nodes
/// around it when it ends, or free its whole group, and this way that never
/// reaches another voice or `group`.
pub(crate) fn voice_in_own_group(
    engine: &str,
    id: i32,
    group: i32,
    out: i32,
    seed: u32,
    generator: i32,
    params: &Params,
) -> [Vec<u8>; 4] {
    let own = id + 1;
    [
        start_voice(engine, id, group, out, seed, generator, params),
        // The group comes second, so that a voice that did not start leaves no
        // group behind. Only the failure of the voice is worth reporting.
        ignore_errors(),
        message("/g_new", &[Arg::Int(own), Arg::Int(AFTER), Arg::Int(id)]),
        message("/g_head", &[Arg::Int(own), Arg::Int(id)]),
    ]
}

fn seconds(frames: usize) -> f64 {
    frames as f64 / f64::from(RATE)
}

/// The score of a [`Hit`]. `scsynth` looks at the tree after the whole bundle
/// that asks for it, so each look comes a block before what frees the voice.
fn hit_score(voice: &Voice, cut: Option<f64>, end: f64) -> Vec<u8> {
    let start = voice_in_own_group(
        voice.engine,
        VOICE,
        GROUP,
        0,
        voice.seed,
        GENERATOR,
        voice.params,
    );
    let group = [Arg::Int(GROUP), Arg::Int(0), Arg::Int(0)];
    let tree = message("/g_dumpTree", &[Arg::Int(GROUP), Arg::Int(0)]);
    let gate = message(
        "/n_set",
        &[Arg::Int(VOICE), Arg::Text("gate"), Arg::Float(0.0)],
    );
    let mut score = [
        bundle(0.0, message("/d_recv", &[Arg::Blob(voice.synthdef)])),
        bundle(0.0, message("/g_new", &group)),
        entry(0.0, &start),
    ]
    .concat();
    // `scsynth` changes a gate at the start of a block. The next one after the
    // cut, so that the voice does not fade before the hit that cuts it.
    let cut = cut.map(|cut| {
        let frame = (cut * f64::from(RATE)).round() as usize;
        seconds(frame.next_multiple_of(BLOCK)) + seconds(1) / 2.0
    });
    // A release that comes before the cut still counts.
    let limit = cut.unwrap_or(voice.length);
    if let Some(time) = voice.release.filter(|release| *release < limit) {
        score.extend(entry(time, &[ignore_errors(), gate.clone()]));
    }
    if let Some(time) = cut {
        score.extend(entry(time, &[tree.clone(), ignore_errors(), gate]));
        let free = time + CUT_LIMIT.as_secs_f64();
        score.extend(entry(free - seconds(BLOCK), std::slice::from_ref(&tree)));
        let message = message("/n_free", &[Arg::Int(VOICE)]);
        score.extend(entry(free, &[ignore_errors(), message]));
    }
    score.extend(entry(end - seconds(2 * BLOCK), &[tree]));
    let free_all = message("/g_freeAll", &[Arg::Int(GROUP)]);
    score.extend(entry(end, &[free_all]));
    score
}

fn score(voice: &Voice) -> Vec<u8> {
    let start = start_voice(
        voice.engine,
        VOICE,
        GROUP,
        0,
        voice.seed,
        GENERATOR,
        voice.params,
    );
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
    // This prints whether the voice is still there.
    let tree = [Arg::Int(GROUP), Arg::Int(0)];
    score.extend(bundle(voice.length, message("/g_dumpTree", &tree)));
    // Rendering ends at the last bundle. `scsynth` 3.14.1 crashes if some units
    // still run then, so this frees the voice. It comes after the frames that
    // are kept, and in a later block than the tree, which is printed after all
    // of its own block's bundles.
    let free = message("/g_freeAll", &[Arg::Int(GROUP)]);
    score.extend(bundle(voice.length + seconds(2 * BLOCK), free));
    score
}

/// One entry of a score: a bundle of one message, after its size.
fn bundle(seconds: f64, message: Vec<u8>) -> Vec<u8> {
    entry(seconds, &[message])
}

/// Like [`bundle`], with any number of messages.
fn entry(seconds: f64, messages: &[Vec<u8>]) -> Vec<u8> {
    let time = (seconds * (1u64 << 32) as f64) as u64;
    let body = osc::bundle(time, messages);
    let mut entry = (body.len() as i32).to_be_bytes().to_vec();
    entry.extend(body);
    entry
}
