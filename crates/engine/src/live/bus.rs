//! The safety bus. Voices play to an internal bus, and the master synth, last
//! in the node tree, is the only one that plays to the hardware.

use std::time::Duration;

use super::Preview;
use crate::osc::{Arg, Message, NOW, Value, after, bundle, message};
use crate::pattern::Params;
use crate::render::{ignore_errors, voice_in_own_group};

/// The peak level that live audio is held to: -1 dBFS.
pub const CEILING: f32 = 0.891_250_9;

/// Where voices play. It is far from bus 2, which `SoundIn` reads when there
/// are two outputs and no inputs.
pub const VOICE_BUS: i32 = 64;

/// The group that holds the voices. The master synth is outside it, so that
/// nothing that frees voices can free the master.
pub const VOICE_GROUP: i32 = 1;

/// The first node ID for voices. The IDs below are for the bus itself.
const FIRST_VOICE: i32 = 1000;

/// How many random generators the live `scsynth` has, for its `-r`. With the
/// default of 64, all voices with a higher number would share one.
pub const GENERATORS: i32 = 8192;

/// The node ID of the master synth.
pub const MASTER: i32 = 2;

/// How long a voice may take to end after it was cut off.
pub const CUT_LIMIT: Duration = Duration::from_millis(50);

/// The address of the master synth's reports.
pub const LEVELS: &str = "/aion/levels";

/// The address of its reports of what goes into the limiter.
pub const LOUDEST: &str = "/aion/loudest";

/// Where a new node goes: first in a group, or after another node.
const HEAD: i32 = 0;
const AFTER: i32 = 3;

/// `master.scd`, compiled.
const SYNTHDEF: &[u8] = include_bytes!("master.scsyndef");

/// The messages that make the bus in a server without any nodes. If `silent`,
/// it plays only zeros to the hardware, but still reports the levels.
pub fn setup(preview: Preview, silent: bool) -> [Vec<u8>; 3] {
    const ROOT: i32 = 0;
    [
        message("/d_recv", &[Arg::Blob(SYNTHDEF)]),
        message(
            "/g_new",
            &[Arg::Int(VOICE_GROUP), Arg::Int(HEAD), Arg::Int(ROOT)],
        ),
        message(
            "/s_new",
            &[
                Arg::Text("aion-master"),
                Arg::Int(MASTER),
                Arg::Int(AFTER),
                Arg::Int(VOICE_GROUP),
                Arg::Text("in"),
                Arg::Int(VOICE_BUS),
                Arg::Text("ceiling"),
                Arg::Float(CEILING),
                Arg::Text("mono"),
                Arg::Int((preview == Preview::Digitakt).into()),
                Arg::Text("silent"),
                Arg::Int(silent.into()),
            ],
        ),
    ]
}

/// The node ID of the voice that is started as number `count`, from 0.
pub(super) fn voice_id(count: i32) -> i32 {
    FIRST_VOICE + 2 * count
}

/// The number of the random generator of the voice `id`. Consecutive voices have
/// different ones. A voice that still sounds after [`GENERATORS`] later ones have
/// started can share its own.
fn generator_of(id: i32) -> i32 {
    ((id - FIRST_VOICE) / 2).rem_euclid(GENERATORS)
}

/// The node ID of the group that only holds the voice `id`.
fn group_of(id: i32) -> i32 {
    id + 1
}

/// Whether a node with this ID is a voice.
fn is_voice(id: i32) -> bool {
    id >= FIRST_VOICE && (id - FIRST_VOICE) % 2 == 0
}

/// The packet that starts a voice at an OSC time, in a group of its own, so
/// that no engine can reach [`VOICE_GROUP`] or another voice.
pub(super) fn voice(time: u64, engine: &str, id: i32, seed: u32, params: &Params) -> Vec<u8> {
    let generator = generator_of(id);
    let messages = voice_in_own_group(engine, id, VOICE_GROUP, VOICE_BUS, seed, generator, params);
    bundle(time, &messages)
}

/// The packet that sets the gate of a voice to 0, if it is still there.
pub(super) fn release(time: u64, id: i32) -> Vec<u8> {
    let gate = [Arg::Int(id), Arg::Text("gate"), Arg::Float(0.0)];
    bundle(time, &[ignore_errors(), message("/n_set", &gate)])
}

/// The packet that changes parameters of a voice, if it is still there. At the
/// time that the voice starts, this comes after its start if it is sent later.
pub(super) fn set(time: u64, id: i32, params: &Params) -> Vec<u8> {
    let mut args = vec![Arg::Int(id)];
    for (name, value) in params {
        args.extend([Arg::Text(name), Arg::Float(*value as f32)]);
    }
    bundle(time, &[ignore_errors(), message("/n_set", &args)])
}

/// The packet that ends a voice for good, [`CUT_LIMIT`] after the time at which
/// it was cut off. `scsynth` answers it only if the voice was still there, see
/// [`overdue`].
pub(super) fn end(cut: u64, id: i32) -> Vec<u8> {
    let messages = [
        ignore_errors(),
        message("/n_query", &[Arg::Int(id)]),
        message("/n_free", &[Arg::Int(id)]),
    ];
    bundle(after(cut, CUT_LIMIT), &messages)
}

/// The packet that makes the master synth put this number into its reports from
/// an OSC time on.
pub(super) fn mark(time: u64, number: i32) -> Vec<u8> {
    let mark = [Arg::Int(MASTER), Arg::Text("mark"), Arg::Int(number)];
    bundle(time, &[message("/n_set", &mark)])
}

/// The voice that started, if that is what `heard` says.
pub(super) fn started(heard: &Message) -> Option<i32> {
    voice_in(heard, "/n_go")
}

/// The voice that ended, if that is what `heard` says.
pub(super) fn ended(heard: &Message) -> Option<i32> {
    voice_in(heard, "/n_end")
}

/// The voice that [`end`] had to free, if that is what `heard` says.
pub(super) fn overdue(heard: &Message) -> Option<i32> {
    voice_in(heard, "/n_info")
}

fn voice_in(heard: &Message, address: &str) -> Option<i32> {
    let id = heard.args.first().and_then(Value::int)?;
    (heard.address == address && is_voice(id)).then_some(id)
}

/// The packet to send once the voice `id` has ended: its group has to go too.
pub(super) fn clean_up(id: i32) -> Vec<u8> {
    let free = message("/n_free", &[Arg::Int(group_of(id))]);
    // The voice may have freed it already.
    bundle(NOW, &[ignore_errors(), free])
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::*;
    use crate::sclang::{Limits, Reply, Worker};
    use crate::supercollider::{SearchEnv, resolve};

    #[test]
    fn the_compiled_master_synth_matches_its_source() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/live/master.scd");
        let compiled = source.with_extension("scsyndef");
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("master.scsyndef");
        let sclang = resolve(None, &SearchEnv::from_process()).unwrap().sclang;
        let reply = Worker::new(&sclang, Limits::default()).compile(&source, &fresh);
        assert!(
            matches!(reply, Ok(Ok((Reply::Ok(_), _)))),
            "{source:?}: {reply:?}"
        );
        let fresh = std::fs::read(fresh).unwrap();
        if std::env::var_os("AION_UPDATE_MASTER").is_some() {
            std::fs::write(&compiled, &fresh).unwrap();
        }
        assert!(
            std::fs::read(&compiled).unwrap() == fresh,
            "master.scd has changed; run the tests once with AION_UPDATE_MASTER=1"
        );
    }

    #[test]
    fn consecutive_voices_have_different_generators() {
        let numbers = [0, 1, 2, 8190, 8191, 8192, 8193].map(|count| generator_of(voice_id(count)));
        assert_eq!(numbers, [0, 1, 2, 8190, 8191, 0, 1]);
    }

    /// What the hardware would get in half a second from voices of starter
    /// engines, given by their start in seconds, engine, count and level. It is
    /// played offline, with the messages and generators of the live server.
    fn heard(voices: &[(f64, &str, i32, f64)]) -> Vec<f32> {
        let binaries = resolve(None, &SearchEnv::from_process()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engines = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/init");
        let mut worker = Worker::new(&binaries.sclang, Limits::default());

        let osc_time = |seconds: f64| (seconds * (1u64 << 32) as f64) as u64;
        let mut packets = setup(Preview::Stereo, false)
            .map(|message| bundle(0, &[message]))
            .to_vec();
        for engine in ["snare", "hat"] {
            let compiled = dir.path().join(engine);
            let reply = worker.compile(&engines.join(format!("{engine}.scd")), &compiled);
            assert!(matches!(reply, Ok(Ok((Reply::Ok(_), _)))), "{reply:?}");
            let synthdef = std::fs::read(compiled).unwrap();
            packets.push(bundle(0, &[message("/d_recv", &[Arg::Blob(&synthdef)])]));
        }
        for (start, engine, count, amp) in voices {
            let params = Params::from([("amp".to_owned(), *amp)]);
            let id = voice_id(*count);
            packets.push(voice(osc_time(*start), engine, id, 7, &params));
        }
        // scsynth 3.14.1 crashes if a limiter still runs when it finishes.
        let free = message("/g_deepFree", &[Arg::Int(0)]);
        packets.push(bundle(osc_time(0.5), &[free]));
        let score: Vec<u8> = packets
            .iter()
            .flat_map(|packet| [&(packet.len() as i32).to_be_bytes(), &packet[..]].concat())
            .collect();

        std::fs::write(dir.path().join("score.osc"), score).unwrap();
        let output = Command::new(binaries.scsynth)
            .args(["-N", "score.osc", "_", "out.wav", "48000", "WAV", "float"])
            .args(["-i", "0", "-o", "2", "-D", "0"])
            .args(["-r", &GENERATORS.to_string()])
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let posted = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{}: {posted}", output.status);
        assert!(!posted.contains("FAILURE"), "{posted}");
        let wav = std::fs::read(dir.path().join("out.wav")).unwrap();
        crate::wav::read_float(&wav).unwrap().samples
    }

    #[test]
    fn a_noise_voice_is_the_same_with_other_voices_over_it() {
        const LAST: i32 = GENERATORS - 1;
        let snare = |count| (0.01, "snare", count, 0.5);
        // Three silent hats while the snare sounds. They seed their noise too.
        let with_hats = |count, hats: [i32; 3]| {
            let [a, b, c] = hats.map(|count| ("hat", count, 0.0));
            heard(&[
                snare(count),
                (0.03, a.0, a.1, a.2),
                (0.06, b.0, b.1, b.2),
                (0.09, c.0, c.1, c.2),
            ])
        };
        let alone = heard(&[snare(LAST)]);
        let peak = alone.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
        assert!(peak > 0.1, "{peak}");
        // Any generator gives the same noise, so an export has it too.
        assert!(heard(&[snare(0)]) == alone);

        // The numbers start over after the last one.
        assert!(with_hats(LAST, [LAST + 1, LAST + 2, LAST + 3]) == alone);
        // With the number of the snare, the hats change its noise.
        let sharing = [1, 2, 3].map(|round| LAST + round * GENERATORS);
        assert!(with_hats(LAST, sharing) != alone);
    }
}
