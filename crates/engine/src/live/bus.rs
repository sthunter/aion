//! The safety bus. Voices play to an internal bus, and the master synth, last
//! in the node tree, is the only one that plays to the hardware.

use crate::osc::{Arg, message};

/// The peak level that live audio is held to: -1 dBFS.
pub const CEILING: f32 = 0.891_250_9;

/// Where voices play. It is far from bus 2, which `SoundIn` reads when there
/// are two outputs and no inputs.
pub const VOICE_BUS: i32 = 64;

/// The group that holds the voices. The master synth is outside it, so that
/// nothing that frees voices can free the master.
pub const VOICE_GROUP: i32 = 1;

/// The node ID of the master synth.
pub const MASTER: i32 = 2;

/// The address of the master synth's reports.
pub const LEVELS: &str = "/aion/levels";

/// `master.scd`, compiled.
const SYNTHDEF: &[u8] = include_bytes!("master.scsyndef");

/// The messages that make the bus in a server without any nodes. If `silent`,
/// it plays only zeros to the hardware, but still reports the levels.
pub fn setup(silent: bool) -> [Vec<u8>; 3] {
    const HEAD: i32 = 0;
    const AFTER: i32 = 3;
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
