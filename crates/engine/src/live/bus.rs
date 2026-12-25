//! The safety bus. Voices play to an internal bus, and the master synth, last
//! in the node tree, is the only one that plays to the hardware.

use crate::osc::{Arg, Message, NOW, Value, bundle, message};
use crate::pattern::Params;
use crate::render::start_voice;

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

/// The node ID of the master synth.
pub const MASTER: i32 = 2;

/// The address of the master synth's reports.
pub const LEVELS: &str = "/aion/levels";

/// Where a new node goes: first in a group, or after another node.
const HEAD: i32 = 0;
const AFTER: i32 = 3;

/// `master.scd`, compiled.
const SYNTHDEF: &[u8] = include_bytes!("master.scsyndef");

/// The messages that make the bus in a server without any nodes. If `silent`,
/// it plays only zeros to the hardware, but still reports the levels.
pub fn setup(silent: bool) -> [Vec<u8>; 3] {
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

/// The node ID of the group that only holds the voice `id`.
fn group_of(id: i32) -> i32 {
    id + 1
}

/// Turns off error messages for the rest of a bundle.
fn ignore_errors() -> Vec<u8> {
    message("/error", &[Arg::Int(-1)])
}

/// The packet that starts a voice, in a group of its own. An engine can free or
/// pause the nodes around it when it ends, or free its whole group, and this
/// way that never reaches another voice or [`VOICE_GROUP`].
pub(super) fn voice(engine: &str, id: i32, seed: u32, params: &Params) -> Vec<u8> {
    let group = group_of(id);
    let messages = [
        start_voice(engine, id, VOICE_GROUP, VOICE_BUS, seed, params),
        // The group comes second, so that a voice that did not start leaves no
        // group behind. Only the failure of the voice is worth reporting.
        ignore_errors(),
        message("/g_new", &[Arg::Int(group), Arg::Int(AFTER), Arg::Int(id)]),
        message("/g_head", &[Arg::Int(group), Arg::Int(id)]),
    ];
    bundle(NOW, &messages)
}

/// The packet to send after `heard`: if it says that a voice ended, its group
/// has to go too.
pub(super) fn clean_up(heard: &Message) -> Option<Vec<u8>> {
    if heard.address != "/n_end" {
        return None;
    }
    let id = heard.args.first().and_then(Value::int)?;
    let is_voice = id >= FIRST_VOICE && (id - FIRST_VOICE) % 2 == 0;
    is_voice.then(|| {
        let free = message("/n_free", &[Arg::Int(group_of(id))]);
        // The voice may have freed it already.
        bundle(NOW, &[ignore_errors(), free])
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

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
}
