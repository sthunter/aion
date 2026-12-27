//! Saving files while Aion plays them, muted: see [`common`].

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, Instant};

use aion_engine::diagnostic::Diagnostic;
use aion_engine::live::Preview;
use aion_engine::osc::{self, Arg, message};
use aion_engine::pattern::Pattern;
use aion_engine::play::{Change, Line, Reason, Reload, Request};
use aion_engine::report::Error;
use aion_engine::timeline::{Moment, Phase};
use common::*;
use tempfile::TempDir;

/// The longest that a new parameter may take to reach a voice.
const LIMIT: Duration = Duration::from_millis(200);

fn save(library: &TempDir, file: &str, text: &str) {
    fs::write(library.path().join(file), text).unwrap();
}

/// Saves as many editors do: writes another file and moves it into place.
fn replace(library: &TempDir, file: &str, text: &str) {
    let path = library.path().join(file);
    let new = path.with_extension("new");
    fs::write(&new, text).unwrap();
    fs::rename(new, path).unwrap();
}

/// Another client of the `scsynth` that a session plays with.
struct Asker(UdpSocket);

impl Asker {
    fn new(session: &Session) -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.connect((Ipv4Addr::LOCALHOST, session.port)).unwrap();
        let limit = Some(Duration::from_secs(5));
        socket.set_read_timeout(limit).unwrap();
        Self(socket)
    }

    /// The value that a control of a voice has. `None` if there is no such
    /// voice.
    fn control(&self, voice: i32, name: &str) -> Option<f64> {
        let ask = message("/s_get", &[Arg::Int(voice), Arg::Text(name)]);
        self.0.send(&ask).unwrap();
        let mut packet = [0; 4096];
        let size = self.0.recv(&mut packet).unwrap();
        let reply = osc::parse(&packet[..size]).unwrap();
        (reply.address == "/n_set").then(|| reply.args[2].number().unwrap())
    }
}

trait Reloads {
    fn next_reload(&self) -> Reload;
    fn next_error(&self) -> Error;
}

impl Reloads for Session {
    /// Skips the bars. Anything else is a failure.
    #[track_caller]
    fn next_reload(&self) -> Reload {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "nothing was reported");
            match self.next() {
                Line::Reload(reload) => return reload,
                Line::Bar { .. } => {}
                line => panic!("{line:?}"),
            }
        }
    }

    #[track_caller]
    fn next_error(&self) -> Error {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            assert!(Instant::now() < deadline, "nothing was reported");
            match self.next() {
                Line::Error {
                    code,
                    message,
                    diagnostics,
                } => {
                    let mut error = Error::new(code, message);
                    error.diagnostics = diagnostics;
                    return error;
                }
                Line::Bar { .. } => {}
                line => panic!("{line:?}"),
            }
        }
    }
}

fn problems(error: &Error) -> Vec<String> {
    error.diagnostics.iter().map(ToString::to_string).collect()
}

/// Fails if there is any line but bars.
#[track_caller]
fn assert_only_bars(lines: &[Line]) {
    let mut others = lines
        .iter()
        .filter(|line| !matches!(line, Line::Bar { .. }));
    assert_eq!(others.next(), None);
}

/// The voices with this value of the control `id`.
fn with_id(voices: &[Voice], id: f64) -> Vec<&Voice> {
    let voices = voices.iter();
    voices
        .filter(|v| v.controls.get("id") == Some(&id))
        .collect()
}

/// Checks that voices are the hits of these patterns, one pattern after another,
/// each from its first hit, for a whole number of bars and without a gap. All
/// but the first one are said to have been saved at a time, and have to start at
/// the next bar line, or the one after if there was no time left.
#[track_caller]
fn assert_plays_in_turn(voices: &[Voice], patterns: &[(Option<u64>, Pattern)]) {
    let mut voices = voices.iter().peekable();
    let mut start = voices.peek().unwrap().due;
    for (index, (_, pattern)) in patterns.iter().enumerate() {
        let structure = &pattern.structure;
        let cycle = structure.cycle_seconds();
        let bar = cycle / f64::from(structure.bars);
        // Where the next one has to start.
        let end = patterns.get(index + 1).map(|(saved, _)| {
            let since = apart(start, saved.unwrap()).max(0.0);
            let next = (since / bar).floor() + 1.0;
            // 100 ms ahead, and what it takes to notice and evaluate a change.
            let is_late = next * bar - since < 0.1 + 0.15;
            (next, if is_late { next + 1.0 } else { next })
        });
        let mut hits = 0;
        let started = 'hits: loop {
            for event in &pattern.events {
                let time = (hits / pattern.events.len()) as f64 * cycle + event.time;
                let Some(voice) = voices.peek() else {
                    assert!(end.is_none(), "pattern {index} was the last one");
                    break 'hits start;
                };
                let error = apart(start, voice.due) - time;
                let id = event.params()["id"];
                if let Some((first, last)) = end
                    && voice.controls["id"] != id
                {
                    // The first hit of the next pattern, which is on a bar line.
                    let bars = (apart(start, voice.due) / bar).round();
                    assert!((first..=last).contains(&bars), "{bars}: {first} to {last}");
                    assert!((apart(start, voice.due) - bars * bar).abs() < 1e-6);
                    // Nothing is missing before it.
                    assert!(time >= bars * bar - 1e-6, "pattern {index}: {time}");
                    break 'hits voice.due;
                }
                assert!(error.abs() < 1e-6, "pattern {index}, hit {hits}: {error}");
                assert_eq!(voice.controls["id"], id, "pattern {index}, hit {hits}");
                let cycle = (hits / pattern.events.len()) as u64 + 1;
                assert_eq!(voice.controls["seed"] as u32, event.synth_seed(cycle));
                // In time for scsynth.
                assert!(apart(voice.at, voice.due) > 0.04, "{index}: {voice:?}");
                hits += 1;
                voices.next();
            }
        };
        assert!(hits > 0, "pattern {index} was not played");
        start = started;
    }
}

#[test]
fn a_parameter_reaches_sounding_voices_and_later_hits_but_not_overrides() {
    // Bars of 2 seconds, and no voice ends before the next bar.
    let text = |id: u32, amp: &str| {
        format!(
            "const hold = sound('hold', {{ id: {id}{amp} }})
            export default pattern({{ bpm: 120 }}, [
                hold.play([{{}}, ...Array(15).fill(null)]),
                hold.play([{{ id: 500 }}, ...Array(15).fill(null)]),
                sound('hold', {{ id: 600 }}).play([{{}}, ...Array(15).fill(null)]),
            ])"
        )
    };
    let library = library(&text(1, ", amp: 0.05"));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let asker = Asker::new(&session);
    session.wait_for_bar((1, 1));
    sleep(200);
    let voices = session.voices();
    let ids: Vec<_> = voices.iter().map(|voice| voice.id).collect();
    let [plain, overriding, other] = ids[..] else {
        panic!("{voices:?}");
    };
    assert_eq!(asker.control(plain, "id"), Some(1.0));

    let mut slowest = Duration::ZERO;
    for id in 2..=9 {
        let saved = Instant::now();
        save(&library, "main.js", &text(id, ", amp: 0.05"));
        while asker.control(plain, "id") != Some(f64::from(id)) {
            assert!(saved.elapsed() < LIMIT, "{id}");
        }
        slowest = slowest.max(saved.elapsed());
        let reload = session.next_reload();
        assert_eq!(reload.change, Change::Parameter);
        assert_eq!(reload.engines, Vec::<String>::new());
        let tracks = &reload.pattern.as_ref().unwrap().tracks;
        assert_eq!(tracks[0].sound().unwrap().params["id"], f64::from(id));
    }
    println!("the slowest took {slowest:?}");
    // Without a value of its own, a parameter goes back to the engine's.
    save(&library, "main.js", &text(9, ""));
    assert_eq!(session.next_reload().change, Change::Parameter);
    sleep(50);
    let amp = asker.control(plain, "amp").unwrap();
    assert!((amp - 0.1).abs() < 1e-6, "{amp}");
    assert_eq!(asker.control(plain, "id"), Some(9.0));
    // An override only guards its own parameter.
    let amp = asker.control(overriding, "amp").unwrap();
    assert!((amp - 0.1).abs() < 1e-6, "{amp}");
    assert_eq!(asker.control(overriding, "id"), Some(500.0));
    assert_eq!(asker.control(other, "id"), Some(600.0));
    for change in session.sent.about("/n_set", overriding) {
        let args = &change.message.args;
        assert!(args.iter().all(|arg| arg.text() != Some("id")), "{args:?}");
    }

    let lines = session.wait_for_bar((3, 1));
    assert_only_bars(&lines);
    session.finish(Reason::Interrupted);
    let voices = session.voices();
    assert!(voices.len() >= 9);
    for (index, voice) in voices[3..].iter().enumerate() {
        let id = [9.0, 500.0, 600.0][index % 3];
        assert_eq!(voice.controls["id"], id);
        assert!(!voice.controls.contains_key("amp"));
        // The beat goes on.
        let due = apart(voices[0].due, voice.due);
        assert!((due - (index / 3 + 1) as f64 * 2.0).abs() < 1e-6, "{due}");
    }
}

/// Voices are sent 100 ms before they start, so some have old parameters when
/// a change comes.
#[test]
fn a_parameter_reaches_voices_that_were_sent_but_have_not_started() {
    // 21 hits a second, which all sound for two seconds.
    let text = |id: u32| {
        format!(
            "const hold = sound('hold', {{ id: {id}, amp: 0.001 }}, {{ duration: 2 }})
            export default pattern({{ bpm: 320 }}, [
                hold.play('x'),
                hold.play([{{ id: 500 }}]),
            ])"
        )
    };
    let library = library(&text(1));
    let mut session = Session::start(&library, &request(Preview::Stereo));
    let asker = Asker::new(&session);
    session.wait_for_bar((1, 1));
    let mut early = 0;
    for id in 2..=12 {
        sleep(137);
        save(&library, "main.js", &text(id));
        assert_eq!(session.next_reload().change, Change::Parameter);
        // All that were sent before have started by then.
        sleep(150);
        let voices = session.voices();
        let now = osc::now();
        let sounding = voices.iter().filter(|v| {
            let age = apart(v.due, now);
            (0.05..1.9).contains(&age)
        });
        let mut count = 0;
        for voice in sounding {
            let expected = if voice.controls["id"] == 500.0 {
                500.0
            } else {
                f64::from(id)
            };
            assert_eq!(asker.control(voice.id, "id"), Some(expected), "{voice:?}");
            count += 1;
        }
        assert!(count > 10, "{count}");
        let sent = voices.iter().flat_map(|voice| {
            let changes = session.sent.about("/n_set", voice.id);
            changes
                .into_iter()
                .filter(|change| change.message.args[1].text() == Some("id"))
                .map(|change| change.due == Some(voice.due))
        });
        early = sent.filter(|is_early| *is_early).count();
    }
    // The test did cover such voices.
    assert!(early > 5, "{early}");
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(warnings(&lines), Vec::<String>::new());
}

#[test]
fn a_parameter_and_a_step_change_together_at_the_next_bar() {
    let text = |id: u32, steps: &str| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('hold', {{ id: {id} }}).play('{steps}'),
            ])"
        )
    };
    let library = library(&text(1, "x... x... x... x..."));
    let before = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((2, 1));
    sleep(300);
    let saved = osc::now();
    save(&library, "main.js", &text(2, "x.x. x... x... x..."));
    let reload = session.next_reload();
    assert_eq!(reload.change, Change::Structural);
    assert_eq!(
        reload.pattern.unwrap().tracks[0].sound().unwrap().params["id"],
        2.0
    );
    // Counts from 1 again.
    let lines = session.wait_for_bar((1, 1));
    assert_eq!(lines.len(), 1, "{lines:?}");
    session.wait_for_bar((3, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);

    let voices = session.voices();
    let patterns = [(None, before), (Some(saved), evaluated(&library))];
    assert_plays_in_turn(&voices, &patterns);
    // No voice got the parameter before.
    for voice in with_id(&voices, 1.0) {
        for change in session.sent.about("/n_set", voice.id) {
            assert_eq!(change.message.args[1].text(), Some("gate"));
        }
    }
}

#[test]
fn structural_changes_start_on_bar_lines_and_count_cycles_from_1() {
    // Everything that is structural changes at least once. The first hit of
    // each has the number of the pattern as its `id`.
    let texts = [
        "pattern({ bpm: 300, bars: 2 }, [hold(0).play('x... x..x')])",
        // A step.
        "pattern({ bpm: 300, bars: 2 }, [hold(1).play('x... x.xx')])",
        // Swing.
        "pattern({ bpm: 300, bars: 2, swing: 65 }, [hold(2).play('x... x.xx')])",
        // The tempo, to one that is not a round number of seconds.
        "pattern({ bpm: 263.7, bars: 2, swing: 65 }, [hold(3).play('x... x.xx')])",
        // The number of bars.
        "pattern({ bpm: 263.7, bars: 3, swing: 65 }, [hold(4).play('x... x.xx')])",
        // The seed.
        "pattern({ bpm: 263.7, bars: 3, swing: 65, seed: 9 }, [hold(5).play('x... x.xx')])",
        // Tracks.
        "pattern({ bpm: 263.7, bars: 1 }, [hold(6).play('x..x'), hold(6).play('x.')])",
        // An override.
        "pattern({ bpm: 263.7, bars: 1 }, [hold(7).play([{ amp: 0.2 }, null])])",
        // The engine.
        "pattern({ bpm: 310.1, bars: 1 }, [sound('hush', { id: 8 }, { seed: 1 }).play('x.')])",
        // Nothing on the first beat, which must not matter.
        "pattern({ bpm: 310.1, bars: 1 }, [hold(9).play('x... ...x ...x ....')])",
    ];
    let text = |index: usize| {
        format!(
            "const hold = (id) => sound('hold', {{ id }}, {{ vary: true, seed: 4 }})
            export default {}",
            texts[index]
        )
    };
    let library = library(&text(0));
    let hush = HOLD.replace("\\hold", "\\hush");
    save(&library, "engines/hush.scd", &hush);
    let mut patterns = vec![(None, evaluated(&library))];
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    for index in 1..texts.len() {
        // At another moment of the bar each time, and long enough for all of
        // them to be heard.
        sleep(2100 + index as u64 * 83);
        let saved = osc::now();
        if index % 2 == 0 {
            save(&library, "main.js", &text(index));
        } else {
            replace(&library, "main.js", &text(index));
        }
        assert_eq!(session.next_reload().change, Change::Structural, "{index}");
        patterns.push((Some(saved), evaluated(&library)));
    }
    session.wait_for_bar((3, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    assert_plays_in_turn(&session.voices(), &patterns);
}

#[test]
fn a_change_close_to_a_bar_line_neither_loses_nor_doubles_a_hit() {
    // Bars of 250 ms, so that many of the saves come just before one.
    let text = |id: u32| {
        let steps = ["x.xx", "xx.x", "x..x"][id as usize % 3];
        format!(
            "export default pattern({{ bpm: 960 }}, [
                sound('blip', {{ length: 0.01 + {id} / 10000 }}).play('{steps}'),
            ])"
        )
    };
    let library = library(&text(0));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    for id in 1..=20 {
        sleep(263);
        save(&library, "main.js", &text(id));
        assert_eq!(session.next_reload().change, Change::Structural);
    }
    session.wait_for_bar((3, 1));
    session.finish(Reason::Interrupted);

    // The voices of each pattern make up whole bars.
    let voices = session.voices();
    let mut index = 0;
    let mut start = voices[0].due;
    let mut seen = BTreeSet::new();
    let step = 0.25 / 16.0;
    while index + 12 <= voices.len() {
        let length = voices[index].controls["length"];
        let id = ((length - 0.01) * 10000.0).round() as usize;
        seen.insert(id);
        let steps = [[0, 2, 3], [0, 1, 3], [0, 3, 3]][id % 3];
        let steps = &steps[..if id % 3 == 2 { 2 } else { 3 }];
        for beat in 0..4 {
            for at in steps {
                let voice = &voices[index];
                let expected = f64::from(beat * 4 + at) * step;
                let error = apart(start, voice.due) - expected;
                assert!(error.abs() < 1e-6, "hit {index} of pattern {id}: {error}");
                assert_eq!(voice.controls["length"], length);
                index += 1;
            }
        }
        start = osc::after(start, Duration::from_millis(250));
    }
    assert_eq!(seen, (0..=20).collect());
}

#[test]
fn undoing_a_change_before_its_bar_leaves_the_pattern_alone() {
    let text = |steps: &str, id: u32| {
        format!(
            "export default pattern({{ bpm: 60 }}, [
                sound('hold', {{ id: {id} }}).play('{steps}'),
            ])"
        )
    };
    let library = library(&text("x...", 1));
    let before = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    // Bars of 4 seconds.
    session.wait_for_bar((1, 1));
    save(&library, "main.js", &text("x.", 1));
    assert_eq!(session.next_reload().change, Change::Structural);
    save(&library, "main.js", &text("x...", 1));
    assert_eq!(session.next_reload().change, Change::None);
    // The same when only a parameter is left of it.
    save(&library, "main.js", &text("x.", 2));
    assert_eq!(session.next_reload().change, Change::Structural);
    save(&library, "main.js", &text("x...", 1));
    assert_eq!(session.next_reload().change, Change::None);
    // Where things are in the file is not a change.
    save(
        &library,
        "main.js",
        &format!("// New.\n\n{}", text("x...", 1)),
    );
    let lines = session.wait_for_bar((2, 1));
    assert_only_bars(&lines);
    session.finish(Reason::Interrupted);
    assert_plays_in_turn(&session.voices(), &[(None, before)]);
}

/// The `id` of the first track of the pattern that is heard, where its bar
/// starts, and whether another one is to come.
fn shown(session: &Session) -> (f64, u64, bool) {
    let moment = session.timeline.look(osc::now());
    let (bar, _) = moment.heard.expect("nothing is heard yet");
    let sound = bar.pattern.tracks[0].sound().unwrap();
    (sound.params["id"], bar.at, moment.pending)
}

#[test]
fn a_new_pattern_is_pending_until_it_is_heard() {
    let text = |steps: &str, id: u32| {
        format!(
            "export default pattern({{ bpm: 120 }}, [
                sound('hold', {{ id: {id} }}).play('{steps}'),
            ])"
        )
    };
    // Bars of 2 seconds.
    let library = library(&text("x...", 1));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let (_, first, pending) = shown(&session);
    assert!(!pending);

    // A parameter is no reason to wait.
    save(&library, "main.js", &text("x...", 2));
    assert_eq!(session.next_reload().change, Change::Parameter);
    assert!(!shown(&session).2);

    // Two saves soon after each other.
    for (steps, id) in [("xx..", 3), ("xxx.", 4)] {
        save(&library, "main.js", &text(steps, id));
        assert_eq!(session.next_reload().change, Change::Structural);
        let (id, at, pending) = shown(&session);
        assert_eq!((id, at, pending), (1.0, first, true));
    }
    let new = loop {
        let (id, at, pending) = shown(&session);
        if at != first {
            assert_eq!((id, pending), (4.0, false));
            break at;
        }
        assert_eq!((id, pending), (1.0, true));
    };
    assert!((apart(first, new) - 2.0).abs() < 1e-6);

    // Undone.
    save(&library, "main.js", &text("x.x.", 5));
    assert_eq!(session.next_reload().change, Change::Structural);
    assert_eq!(shown(&session), (4.0, new, true));
    save(&library, "main.js", &text("xxx.", 4));
    assert_eq!(session.next_reload().change, Change::None);
    assert_eq!(shown(&session), (4.0, new, false));
    session.wait_for_bar((2, 1));
    sleep(50);
    let (id, _, pending) = shown(&session);
    assert_eq!((id, pending), (4.0, false));
    session.finish(Reason::Interrupted);
    assert!(with_id(&session.voices(), 5.0).is_empty());
}

/// Many of the saves come after the next bar was sent, and some of them after a
/// new pattern was sent that is not heard yet.
#[test]
fn whenever_it_is_saved_the_timeline_shows_what_is_heard() {
    // Bars of 250 ms.
    let text = |id: u32| {
        let steps = ["x.xx", "xx.x", "x..x"][id as usize % 3];
        format!(
            "export default pattern({{ bpm: 960 }}, [
                sound('hold', {{ id: {id} }}).play('{steps}'),
            ])"
        )
    };
    let library = library(&text(0));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let mut seen = BTreeMap::new();
    let mut late = 0;
    for id in 1..=24 {
        let saved = Instant::now();
        save(&library, "main.js", &text(id));
        let mut is_told = false;
        while !is_told || saved.elapsed() < Duration::from_millis(263) {
            for line in session.lines.try_iter() {
                if let Line::Reload(reload) = line {
                    assert_eq!(reload.change, Change::Structural);
                    is_told = true;
                    // Sent before the save was loaded, and not heard yet.
                    let (shown, ..) = shown(&session);
                    late += u32::from(shown < f64::from(id) - 1.0);
                }
            }
            let (shown, at, pending) = shown(&session);
            seen.insert(at, shown);
            if is_told {
                assert_eq!(pending, shown != f64::from(id), "{id}: {shown}");
            }
            sleep(1);
        }
    }
    // The test did cover such saves.
    assert!(late > 0);
    session.finish(Reason::Interrupted);
    // Each bar starts with a hit.
    let voices = session.voices();
    assert!(seen.len() > 20);
    for (at, id) in seen {
        let first = voices
            .iter()
            .find(|voice| apart(at, voice.due).abs() < 1e-6);
        assert_eq!(first.unwrap().controls["id"], id);
    }
}

/// Bars of 2 seconds. The last hit of the second track is on a step that is not
/// on the beat.
fn paused_text(id: u32, steps: &str) -> String {
    format!(
        "export default pattern({{ bpm: 120, bars: 2, swing: 60 }}, [
            sound('hold', {{ id: {id} }}).play('{steps}'),
            sound('hold', {{ id: 500 }}).play('.... ...x'),
        ])"
    )
}

/// Pauses in the second bar, before step 26.
#[track_caller]
fn pause_in_bar_2(session: &Session) {
    session.wait_for_step(1, 9.4);
    session.transport().pause();
    assert_eq!(session.wait_for_pause().0, 26);
}

/// Fails if anything but errors and reloads happens.
#[track_caller]
fn assert_stays_paused(session: &Session, count: usize) {
    sleep(400);
    assert_eq!(session.lines.try_iter().next(), None);
    assert_eq!(session.voices().len(), count);
    assert_eq!(session.phase(), Phase::Paused);
}

#[test]
fn a_parameter_that_is_saved_while_paused_plays_from_the_next_step() {
    let library = library(&paused_text(1, "x... x--- .x.. x-.."));
    let before = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    pause_in_bar_2(&session);
    let count = session.voices().len();
    // Two saves, of which the last one counts.
    for id in [2, 3] {
        save(&library, "main.js", &paused_text(id, "x... x--- .x.. x-.."));
        assert_eq!(session.next_reload().change, Change::Parameter);
        assert_stays_paused(&session, count);
        let moment = session.timeline.look(osc::now());
        assert!(!moment.pending);
        assert_eq!(count_of(&moment), 26);
    }
    session.resume(26);
    let lines = session.wait_for_bar((2, 1));
    // Bar 2 is not told again.
    assert_eq!(lines.len(), 1, "{lines:?}");
    session.finish(Reason::Interrupted);
    let after = evaluated(&library);
    let voices = session.voices();
    let (old, new) = voices.split_at(count);
    assert_continues(old, &before, &[]);
    // The rest of the cycle, with the new value.
    let rest = after.events.iter().chain(&after.events);
    let rest: Vec<_> = rest.skip(count).collect();
    assert!(new.len() >= 3);
    for (voice, event) in new.iter().zip(rest) {
        assert_eq!(voice.controls["id"], event.params()["id"]);
        assert_eq!(voice.controls["seed"] as u32, event.synth_seed(1));
        let time = apart(new[0].due, voice.due);
        let first = &after.events[count % after.events.len()];
        let cycle = after.structure.cycle_seconds();
        let expected = (event.time - first.time).rem_euclid(cycle);
        assert!((time - expected).abs() < 1e-6, "{time}: {expected}");
    }
}

/// The step that is shown, counted over all cycles.
fn count_of(moment: &Moment) -> u64 {
    let (bar, step) = moment.heard.as_ref().unwrap();
    count(bar, *step)
}

#[test]
fn a_pattern_that_is_saved_while_paused_starts_with_bar_1_on_resume() {
    // The new one has more tracks, other steps, and another length.
    let library = library(&paused_text(1, "x... x--- .x.. x-.."));
    let before = evaluated(&library);
    for preview in [Preview::Digitakt, Preview::Stereo] {
        save(&library, "main.js", &paused_text(1, "x... x--- .x.. x-.."));
        let mut session = Session::start(&library, &request(preview));
        pause_in_bar_2(&session);
        let count = session.voices().len();
        for id in [2, 3] {
            let text = format!(
                "const hold = sound('hold', {{ id: {id} }})
                export default pattern({{ bpm: 150 }}, [
                    hold.play('.x-- x...'), hold.play('x--'), hold.play('...x'),
                ])"
            );
            save(&library, "main.js", &text);
            let reload = session.next_reload();
            assert_eq!(reload.change, Change::Structural);
            assert_stays_paused(&session, count);
            // What comes next is its first step.
            let moment = session.timeline.look(osc::now());
            assert!(moment.pending);
            assert_eq!(count_of(&moment), 0);
            let (bar, _) = moment.heard.unwrap();
            assert_eq!(Some(&*bar.pattern), reload.pattern.as_ref());
            assert_eq!(bar.revision, 1);
        }
        session.resume(0);
        assert!(!session.timeline.look(osc::now()).pending);
        let mut lines = session.wait_for_bar((3, 1));
        lines.extend(session.finish(Reason::Interrupted));
        let bars = lines.iter().zip(1..);
        for (line, number) in bars {
            assert_eq!(
                *line,
                Line::Bar {
                    cycle: number,
                    bar: 1
                }
            );
        }
        let voices = session.voices();
        let (old, new) = voices.split_at(count);
        assert_continues(old, &before, &[]);
        assert_continues(new, &evaluated(&library), &[]);
        assert_eq!(new[0].controls["id"], 3.0);
    }
}

#[test]
fn an_undone_or_broken_save_leaves_the_pause_as_it_was() {
    let good = paused_text(1, "x... x--- .x.. x-..");
    let library = library(&good);
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    pause_in_bar_2(&session);
    let count = session.voices().len();
    session.lines.try_iter().for_each(drop);

    save(&library, "main.js", &paused_text(1, "xxxx"));
    assert_eq!(session.next_reload().change, Change::Structural);
    assert_eq!(count_of(&session.timeline.look(osc::now())), 0);
    save(&library, "main.js", &good);
    assert_eq!(session.next_reload().change, Change::None);
    assert_stays_paused(&session, count);
    let moment = session.timeline.look(osc::now());
    assert_eq!((count_of(&moment), moment.pending), (26, false));

    save(&library, "main.js", "nothing()");
    session.next_error();
    assert_stays_paused(&session, count);
    let moment = session.timeline.look(osc::now());
    assert_eq!((count_of(&moment), moment.pending), (26, false));
    assert!(moment.failure.is_some());
    // It goes on with what played, and can pause again.
    session.resume(26);
    session.wait_for_step(2, 3.4);
    session.transport().pause();
    // Step 36 was sent already.
    assert_eq!(session.wait_for_pause().0, 37);
    save(&library, "main.js", &good);
    assert_eq!(session.next_reload().change, Change::None);
    assert_eq!(session.timeline.look(osc::now()).failure, None);
    session.resume(37);
    let lines = session.wait_for_bar((2, 2));
    assert_only_bars(&lines);
    session.finish(Reason::Interrupted);
    assert_continues(&session.voices(), &pattern, &[26, 37]);
}

/// A save that waits for a bar line when a pause is asked for.
#[test]
fn a_pattern_that_was_waiting_when_paused_starts_on_resume() {
    let library = library(&paused_text(1, "x... x--- .x.. x-.."));
    let before = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_step(0, 4.0);
    save(&library, "main.js", &paused_text(2, "xx.. x--- .x.. x-.."));
    assert_eq!(session.next_reload().change, Change::Structural);
    session.wait_for_step(0, 9.4);
    // Shown as it plays until the pause.
    session.transport().pause();
    let moment = session.timeline.look(osc::now());
    assert_eq!((count_of(&moment), moment.phase), (9, Phase::Pausing));
    let (step, bar) = session.wait_for_pause();
    assert_eq!((step, bar.revision), (0, 1));
    let count = session.voices().len();
    assert_stays_paused(&session, count);
    session.resume(0);
    session.wait_for_bar((1, 2));
    session.finish(Reason::Interrupted);
    let voices = session.voices();
    let (old, new) = voices.split_at(count);
    // Up to the hit on step 9, as step 10 was the first one left out.
    assert_continues(old, &before, &[]);
    assert_eq!(count, before.events.iter().filter(|e| e.step < 10).count());
    assert_continues(new, &evaluated(&library), &[]);
}

/// The bar line at which a new pattern takes over is sent late, when a pause was
/// asked for already. The steps of the old pattern say nothing about the new one.
#[test]
fn a_pause_does_not_count_the_steps_of_the_pattern_before() {
    // Bars of 2 seconds, and then shorter and longer ones.
    let text = |steps: &str, bpm: u32| {
        format!(
            "export default pattern({{ bpm: {bpm} }}, [
                sound('blip', {{ length: 0.02 }}).play('{steps}'),
            ])"
        )
    };
    for bpm in [140, 100, 140, 100] {
        let library = library(&text("x...", 120));
        let mut session = Session::start(&library, &request(Preview::Digitakt));
        session.wait_for_bar((2, 1));
        save(&library, "main.js", &text("x.x.", bpm));
        assert_eq!(session.next_reload().change, Change::Structural);
        // The bar line is sent after 15.2 steps, and heard after 16.
        session.wait_for_step(1, 14.8);
        // Too late for the player to look at it before.
        session.transport().pause();
        freeze(180);
        let woke = Instant::now();
        let (step, bar) = session.wait_for_pause();
        let took = woke.elapsed();
        println!(
            "{bpm}: revision {}, step {step} after {took:?}",
            bar.revision
        );
        assert!(took < Duration::from_millis(400), "{bpm}: {took:?}");
        // Before the first step of the new one, or soon after it.
        assert_eq!(bar.revision, 1);
        assert!(step <= 3, "{bpm}: {step}");
        let sent = session.voices().len();
        // Eight of the old one, and those of the new one up to that step.
        assert_eq!(sent, 8 + (0..step).step_by(2).count(), "{bpm}");
        session.resume(step);
        session.wait_for_bar((2, 1));
        session.finish(Reason::Interrupted);
        let voices = session.voices();
        let pauses = if step == 0 { vec![] } else { vec![step] };
        waits(&voices[8..], &evaluated(&library), &pauses);
    }
}

/// Requests and saves in a hurry, in no particular order.
#[test]
fn no_save_is_lost_between_pauses() {
    let library = library(&paused_text(0, "x..."));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    for id in 1..=20_u32 {
        let steps = ["x...", "x.x.", "xx.."][id as usize / 2 % 3];
        save(&library, "main.js", &paused_text(id, steps));
        for turn in 0..4 {
            session.transport().toggle();
            sleep(u64::from(id * 37 + turn * 53) % 90);
        }
        let wanted = f64::from(id);
        let changed = Instant::now();
        // It reaches what plays or waits, whatever the pauses do.
        let has_told = |reload: &Reload| {
            let tracks = &reload.pattern.as_ref().unwrap().tracks;
            tracks[0].sound().unwrap().params["id"] == wanted
        };
        while !has_told(&session.next_reload()) {
            assert!(changed.elapsed() < Duration::from_secs(5));
        }
    }
    assert_ne!(session.phase(), Phase::Pausing);
    session.wait_for_bar((1, 2));
    sleep(200);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    let voices = session.voices();
    let mut ids = voices.iter().map(|voice| voice.controls["id"]);
    let last = ids.rfind(|id| *id != 500.0);
    assert_eq!(last, Some(20.0));
    // And nothing was sent twice.
    for pair in voices.windows(2) {
        assert!(apart(pair[0].due, pair[1].due) > 0.0);
    }
}

/// What is wrong now, not what was reported last.
#[test]
fn the_timeline_names_a_failure_until_it_is_mended() {
    let good = "export default pattern({ bpm: 240 }, [sound('hold', { id: 1 }).play('x...')])";
    let library = library(good);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let failure = |session: &Session| session.timeline.look(osc::now()).failure;
    assert_eq!(failure(&session), None);

    save(&library, "main.js", "\n\nnope()");
    let error = session.next_error();
    let problem = failure(&session).unwrap();
    assert_eq!(problem, error.diagnostics[0]);
    assert_eq!(problem.file.as_deref(), Some("main.js"));
    assert_eq!(problem.line, Some(3));

    // An engine breaks too, and stays broken when the pattern is mended.
    save(&library, "engines/hold.scd", "SynthDef(\\hold, {");
    session.next_error();
    let is_engine =
        |problem: Option<Diagnostic>| problem.unwrap().file.as_deref() == Some("engines/hold.scd");
    assert!(is_engine(failure(&session)));
    save(&library, "main.js", good);
    sleep(600);
    assert!(is_engine(failure(&session)));
    assert_eq!(shown(&session).0, 1.0);

    save(&library, "engines/hold.scd", HOLD);
    let deadline = Instant::now() + Duration::from_secs(20);
    while failure(&session).is_some() {
        assert!(Instant::now() < deadline, "{:?}", failure(&session));
        sleep(10);
    }
    session.finish(Reason::Interrupted);
}

#[test]
fn voices_ring_into_a_new_pattern_only_on_tracks_that_go_on() {
    let text = |tracks: &str| {
        format!(
            "const hold = (id) => sound('hold', {{ id }})
            export default pattern({{ bpm: 240 }}, [{tracks}])"
        )
    };
    let once = "x... .... .... ....";
    let library = library(&text(&format!(
        "hold(0).play('{once}'), hold(1).play('{once}'), hold(2).play('{once}')"
    )));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    sleep(200);
    // The first track goes on with a later hit, the second one has none, and
    // the third one is gone.
    save(
        &library,
        "main.js",
        &text("hold(3).play('.... x... .... ....'), hold(4).play('.')"),
    );
    assert_eq!(session.next_reload().change, Change::Structural);
    session.wait_for_bar((1, 1));
    session.wait_for_bar((2, 1));
    session.finish(Reason::Interrupted);
    let voices = session.voices();
    let next = with_id(&voices, 3.0)[0].due;
    let first = voices[0].due;
    assert!((apart(first, next) - 1.25).abs() < 1e-6);
    let releases = |id: f64| session.release_of(with_id(&voices, id)[0]);
    assert_eq!(releases(0.0), [next]);
    for id in [1.0, 2.0] {
        let [release] = releases(id)[..] else {
            panic!("voice {id} was not cut off");
        };
        assert!((apart(first, release) - 1.0).abs() < 1e-6);
    }
}

#[test]
fn a_changed_engine_plays_from_the_next_hit() {
    let library =
        library("export default pattern({ bpm: 240 }, [sound('hold', { id: 1 }).play('x...')])");
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let asker = Asker::new(&session);
    session.wait_for_bar((1, 1));
    // Only engine version 2 has this control.
    let newer = HOLD
        .replace("id = 0|", "id = 0, version = 2|")
        .replace("(specs: (", "(specs: (version: [0, 9], ");
    replace(&library, "engines/hold.scd", &newer);
    let reload = session.next_reload();
    assert_eq!(reload.change, Change::Engine);
    assert_eq!(
        (reload.engines, reload.pattern),
        (vec!["hold".into()], None)
    );
    let told = osc::now();
    // Asks while a voice is in the middle of its 250 ms.
    let started = loop {
        sleep(10);
        let mut voices = session.voices().into_iter();
        let now = osc::now();
        if let Some(voice) =
            voices.find(|v| apart(told, v.due) > 0.0 && (0.05..0.15).contains(&apart(v.due, now)))
        {
            break voice;
        }
    };
    assert_eq!(asker.control(started.id, "version"), Some(2.0));
    // It was compiled for real, and the next change is quicker as sclang runs.
    save(&library, "engines/hold.scd", HOLD);
    assert_eq!(session.next_reload().change, Change::Engine);

    // A comment changes nothing that can be heard.
    save(&library, "engines/hold.scd", &format!("// New.\n{HOLD}"));
    sleep(1500);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    assert_plays_in_turn(&session.voices(), &[(None, pattern)]);
}

#[test]
fn a_changed_engine_and_pattern_can_be_saved_together() {
    let library =
        library("export default pattern({ bpm: 240 }, [sound('hold', { id: 1 }).play('x...')])");
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    // Neither is right without the other: `id` is now called `name`.
    save(&library, "engines/hold.scd", &HOLD.replace("id", "name"));
    let text = "export default pattern({ bpm: 240 }, [sound('hold', { name: 3 }).play('x.')])";
    save(&library, "main.js", text);
    let first = session.next_reload();
    assert_eq!(first.change, Change::Engine);
    assert_eq!(session.next_reload().change, Change::Structural);
    session.wait_for_bar((2, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    let voices = session.voices();
    assert_eq!(voices.last().unwrap().controls["name"], 3.0);
}

#[test]
fn broken_files_are_reported_while_the_last_good_version_plays() {
    let text = |id: u32| {
        format!(
            "import {{ steps }} from './lib/steps.js'
            export default pattern({{ bpm: 240 }}, [sound('hold', {{ id: {id} }}).play(steps)])"
        )
    };
    let library = library("");
    fs::create_dir(library.path().join("lib")).unwrap();
    save(&library, "lib/steps.js", "export const steps = 'x...'");
    save(&library, "main.js", &text(1));
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));

    // Each is broken, reported at its line, and fixed again.
    let parameter = |id: u32| format!("{}\n\n}}{{", text(id));
    let import = text(1).replace("steps.js", "later.js");
    let broken = [
        (
            "lib/steps.js",
            "export const steps = 'x.-.'".to_owned(),
            "export const steps = 'x...'".to_owned(),
            "main.js:2: error: ",
        ),
        ("main.js", parameter(1), text(1), "main.js:4: error: "),
        (
            "lib/steps.js",
            "\nexport const steps = 'x..y'".to_owned(),
            "export const steps = 'x...'".to_owned(),
            "main.js:2: error: ",
        ),
        (
            "lib/steps.js",
            "export const steps = 'x...'\n\nnothing()".to_owned(),
            "export const steps = 'x...'".to_owned(),
            "lib/steps.js:3: error: ",
        ),
        (
            "main.js",
            text(5000),
            text(1),
            "main.js:2: error: track 1: id is 5000",
        ),
        ("main.js", String::new(), text(1), ""),
        (
            "main.js",
            import,
            text(1),
            "main.js:1: error: cannot import",
        ),
        (
            "engines/hold.scd",
            HOLD.replace("DC.ar(amp)", "DC.ar(amp"),
            HOLD.to_owned(),
            "engines/hold.scd:5: error: ",
        ),
        (
            "aion.json",
            "{\n\"sc\": 1}".to_owned(),
            CONFIG.to_owned(),
            "aion.json:2: error: ",
        ),
    ];
    for (file, bad, good, expected) in &broken {
        save(&library, file, bad);
        let error = session.next_error();
        let found = problems(&error);
        if expected.is_empty() {
            assert_eq!(error.code, "no_pattern");
        } else {
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].starts_with(expected), "{expected}: {found:?}");
        }
        assert!(
            error.message.ends_with("what played before goes on"),
            "{error}"
        );
        save(&library, file, good);
        // It says that all is well again.
        let reload = session.next_reload();
        assert_eq!(reload.change, Change::None, "{file}: {expected}");
    }

    // A file that is imported before it is there.
    save(
        &library,
        "main.js",
        &text(1).replace("steps.js", "later.js"),
    );
    session.next_error();
    save(&library, "lib/later.js", "export const steps = 'x...'");
    assert_eq!(session.next_reload().change, Change::None);

    sleep(1200);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    // Not a hit was lost or moved in all that time.
    assert_plays_in_turn(&session.voices(), &[(None, pattern)]);
}

#[test]
fn a_broken_engine_does_not_hold_up_changes_of_the_pattern() {
    let text = |engine: &str, id: u32| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('{engine}', {{ id: {id} }}).play('x...'),
            ])"
        )
    };
    let library = library(&text("hold", 1));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let broken = HOLD.replace("DC.ar(amp)", "DC.ar(amp");
    save(&library, "engines/hold.scd", &broken);
    let error = session.next_error();
    assert_eq!(error.code, "engine_failed");
    // The last good one is still used, and its problem is not repeated.
    save(&library, "main.js", &text("hold", 2));
    assert_eq!(session.next_reload().change, Change::Parameter);

    // One that never worked cannot be used, and that says why.
    save(
        &library,
        "engines/fresh.scd",
        &broken.replace("hold", "fresh"),
    );
    assert_eq!(session.next_error().code, "engine_failed");
    save(&library, "main.js", &text("fresh", 3));
    let error = session.next_error();
    assert_eq!(error.code, "play_failed");
    let found = problems(&error);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("engines/fresh.scd:5: error: "),
        "{found:?}"
    );
    save(
        &library,
        "engines/fresh.scd",
        &HOLD.replace("hold", "fresh"),
    );
    assert_eq!(session.next_reload().change, Change::Structural);
    session.wait_for_bar((1, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    let voices = session.voices();
    let last = voices.last().unwrap();
    assert_eq!((last.engine.as_str(), last.controls["id"]), ("fresh", 3.0));
}

#[test]
fn rapid_saves_and_replaced_files_settle_on_the_last_version() {
    let text = |id: u32| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('hold', {{ id: {id} }}).play('x...'),
            ])"
        )
    };
    let library = library(&text(0));
    let path = library.path().join("main.js");
    let backup = library.path().join("main.js~");
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let mut id = 0;
    for round in 0..12 {
        for pause in [0, 3, 12, 45, 1, 25] {
            id += 1;
            match (id + round) % 4 {
                0 => save(&library, "main.js", &text(id)),
                1 => replace(&library, "main.js", &text(id)),
                2 => {
                    // As vim does it, but slower.
                    fs::rename(&path, &backup).unwrap();
                    sleep(60);
                    save(&library, "main.js", &text(id));
                }
                _ => {
                    // Empties the file and takes a while to fill it.
                    save(&library, "main.js", "");
                    sleep(60);
                    save(&library, "main.js", &text(id));
                }
            }
            sleep(pause);
        }
        // Nothing but new parameters, up to the last one.
        loop {
            let reload = session.next_reload();
            assert_eq!(reload.change, Change::Parameter);
            let pattern = reload.pattern.unwrap();
            if pattern.tracks[0].sound().unwrap().params["id"] == f64::from(id) {
                break;
            }
        }
        // The next hits have it as well.
        let count = session.voices().len();
        sleep(300);
        let voices = session.voices();
        assert!(voices.len() > count);
        assert_eq!(voices.last().unwrap().controls["id"], f64::from(id));
    }
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
}

#[test]
fn a_broken_version_that_was_replaced_meanwhile_is_not_reported() {
    let text = |id: u32| {
        format!(
            "export default pattern({{ bpm: 240 }}, [
                sound('hold', {{ id: {id} }}).play('x...'),
            ])"
        )
    };
    let library = library(&text(1));
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    // It takes 2 seconds until this is an error.
    save(&library, "main.js", "while (true) {}");
    sleep(700);
    save(&library, "main.js", &text(2));
    assert_eq!(session.next_reload().change, Change::Parameter);
    // An engine that fails, but is fixed while the pattern is evaluated.
    save(&library, "engines/hold.scd", "oops");
    save(&library, "main.js", "while (true) {}");
    sleep(1500);
    save(&library, "engines/hold.scd", HOLD);
    save(&library, "main.js", &text(3));
    assert_eq!(session.next_reload().change, Change::Parameter);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
}

#[test]
fn settings_that_need_a_restart_are_named() {
    let library = library("export default pattern({ bpm: 240 }, [sound('hold').play('x...')])");
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let with = |setting: &str| CONFIG.replace('}', &format!(", {setting}}}"));
    save(&library, "aion.json", &with("\"headroom_dbfs\": -3"));
    sleep(200);
    save(&library, "aion.json", &with("\"audio_device\": \"Other\""));
    sleep(200);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(
        warnings(&lines),
        ["aion.json: warning: the change of audio_device applies when you start aion play again"]
    );
}

fn sounds_request(sound: &str) -> Request<'_> {
    Request {
        sound: Some(sound),
        once: false,
        ..request(Preview::Digitakt)
    }
}

/// The names and parameters of the next sounds, which have to follow directly.
#[track_caller]
fn next_sounds(session: &Session, count: usize) -> Vec<(String, BTreeMap<String, f64>)> {
    let mut sounds = Vec::new();
    for _ in 0..count {
        let Line::Sound(sound) = session.next() else {
            panic!("this is not a sound");
        };
        sounds.push((sound.name, sound.settings.params));
    }
    sounds
}

#[test]
fn a_sound_plays_again_after_each_save() {
    let text = |length: &str| {
        format!(
            "export const one = sound('blip', {{ length: {length} }})
            export const set = [one, sound('blip', {{ length: 0.05 }})]
            export const long = sound('hold', {{}}, {{ duration: 9 }})"
        )
    };
    let library = library(&text("0.05"));
    let mut session = Session::start(&library, &sounds_request("one"));
    assert_eq!(next_sounds(&session, 1)[0].1["length"], 0.05);
    for (length, change) in [
        ("0.06", Change::Parameter),
        // Every save counts.
        ("0.06", Change::None),
        ("0.07", Change::Parameter),
        ("0.07 }, { seed: 3", Change::Structural),
    ] {
        sleep(300);
        save(&library, "main.js", &text(length));
        assert_eq!(session.next_reload().change, change, "{length}");
        let sounds = next_sounds(&session, 1);
        let number: f64 = length[..4].parse().unwrap();
        assert_eq!(sounds[0].1["length"], number);
    }
    // Errors do not end it, and nothing plays again until they are fixed.
    save(&library, "main.js", "nothing()");
    assert_eq!(problems(&session.next_error()).len(), 1);
    save(&library, "main.js", "");
    assert_eq!(session.next_error().code, "sound_not_found");
    save(&library, "engines/blip.scd", &format!("{BLIP}("));
    let error = session.next_error();
    assert_eq!(error.code, "engine_failed");
    assert_eq!(problems(&error).len(), 1);
    save(&library, "main.js", &text("0.08"));
    // The engine is still broken, so its last good version plays.
    assert_eq!(session.next_reload().change, Change::Structural);
    next_sounds(&session, 1);
    // A save that only breaks something is no reason to play again.
    save(&library, "engines/blip.scd", &format!("{BLIP}(("));
    assert_eq!(session.next_error().code, "engine_failed");
    sleep(300);
    let louder = BLIP.replace("amp = 0.1", "amp = 0.2");
    save(&library, "engines/blip.scd", &louder);
    let reload = session.next_reload();
    assert_eq!(reload.change, Change::Engine);
    assert_eq!(reload.engines, ["blip"]);
    next_sounds(&session, 1);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(lines, []);
    assert_eq!(session.voices().len(), 7);
}

#[test]
fn a_save_starts_a_batch_over() {
    let text = |id: u32| {
        format!("export const set = [1, 2, 3].map((n) => sound('hold', {{ id: {id} + n }}))")
    };
    let library = library(&text(0));
    let mut session = Session::start(&library, &sounds_request("set"));
    assert_eq!(next_sounds(&session, 1)[0].0, "set-1");
    // Each of them plays for 3 seconds.
    sleep(3100);
    let saved = osc::now();
    save(&library, "main.js", &text(10));
    assert_eq!(next_sounds(&session, 1)[0].0, "set-2");
    assert_eq!(session.next_reload().change, Change::Parameter);
    let sounds = next_sounds(&session, 3);
    let names: Vec<_> = sounds.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["set-1", "set-2", "set-3"]);
    let lines = session.finish(Reason::Interrupted);
    assert_eq!(lines, []);

    let voices = session.voices();
    let ids: Vec<_> = voices.iter().map(|v| v.controls["id"]).collect();
    assert_eq!(ids, [1.0, 2.0, 11.0, 12.0, 13.0]);
    // The one that played makes way at once.
    assert_eq!(session.release_of(&voices[1]), [voices[2].due]);
    let wait = apart(saved, voices[2].due);
    assert!((0.1..0.35).contains(&wait), "{wait}");
}

/// Makes `sclang` note its process ID whenever it is started.
fn note_compilers(library: &TempDir) {
    let path = library.path().join("stand-ins/sclang");
    let script = fs::read_to_string(&path).unwrap();
    let pids = library.path().join("pids");
    let note = format!("#!/bin/sh\necho $$ >> '{}'", pids.display());
    fs::write(&path, script.replace("#!/bin/sh", &note)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The process ID of each `sclang` so far.
fn compilers(library: &TempDir) -> Vec<String> {
    let pids = fs::read_to_string(library.path().join("pids")).unwrap();
    pids.lines().map(str::to_owned).collect()
}

/// An engine whose compile is given up after 10 seconds.
const HANGING: &str = "loop { }";

#[track_caller]
fn assert_is_hanging(error: &Error, engine: &str) {
    assert_eq!(error.code, "engine_failed");
    let found = problems(error);
    let expected = format!("engines/{engine}.scd: error: stopped compiling after 10 seconds");
    assert!(
        found.len() == 1 && found[0].starts_with(&expected),
        "{found:?}"
    );
}

#[test]
fn a_compile_that_hangs_holds_up_neither_saves_nor_its_error() {
    // The first voice sounds all the time.
    let text = |id: u32| {
        format!(
            "export default pattern({{ bpm: 60 }}, [
                sound('hold', {{ id: {id}, amp: 0.001 }}, {{ duration: 60 }})
                    .play('x... .... .... ....'),
            ])"
        )
    };
    let library = library(&text(1));
    note_compilers(&library);
    let mut session = Session::start(&library, &request(Preview::Stereo));
    let asker = Asker::new(&session);
    session.wait_for_bar((1, 1));
    sleep(200);
    let voice = session.voices()[0].id;

    // The engine that plays, so it matters to every version of the pattern.
    save(&library, "engines/hold.scd", HANGING);
    let broken = Instant::now();
    sleep(100);
    let mut slowest = Duration::ZERO;
    let mut id = 1;
    let error = 'saves: loop {
        id += 1;
        if id == 5 {
            // So is what is wrong with the pattern.
            save(&library, "main.js", "nothing()");
            assert_eq!(problems(&session.next_error()).len(), 1);
        }
        let saved = Instant::now();
        save(&library, "main.js", &text(id));
        while asker.control(voice, "id") != Some(f64::from(id)) {
            assert!(saved.elapsed() < LIMIT, "{id}");
        }
        slowest = slowest.max(saved.elapsed());
        loop {
            match session.next() {
                Line::Reload(reload) => {
                    assert_eq!(reload.change, Change::Parameter);
                    break;
                }
                Line::Bar { .. } => {}
                Line::Error {
                    code,
                    message,
                    diagnostics,
                } => {
                    let mut error = Error::new(code, message);
                    error.diagnostics = diagnostics;
                    break 'saves error;
                }
                line => panic!("{line:?}"),
            }
        }
        assert!(broken.elapsed() < Duration::from_secs(14), "{id}");
        sleep(400);
    };
    println!("the slowest of {id} took {slowest:?}");
    assert!(id > 10, "{id}");
    assert_is_hanging(&error, "hold");
    assert_eq!(session.next_reload().change, Change::Parameter);

    // It is neither compiled nor reported again.
    let count = compilers(&library).len();
    for _ in 0..3 {
        id += 1;
        save(&library, "main.js", &text(id));
        assert_eq!(session.next_reload().change, Change::Parameter);
        sleep(300);
    }
    assert_eq!(compilers(&library).len(), count);
    save(&library, "engines/hold.scd", HOLD);
    assert_eq!(session.next_reload().change, Change::None);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
}

#[test]
fn an_engine_that_hangs_is_reported_even_if_it_keeps_changing() {
    let library = library("export default pattern({ bpm: 240 }, [sound('hold').play('x...')])");
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    // One that was fixed meanwhile is not reported.
    save(&library, "engines/hold.scd", HANGING);
    sleep(2000);
    let louder = HOLD.replace("amp = 0.1", "amp = 0.2");
    save(&library, "engines/hold.scd", &louder);
    assert_eq!(session.next_reload().change, Change::Engine);

    let broken = Instant::now();
    let error = 'saves: loop {
        let text = format!("{HANGING} // {:?}", broken.elapsed());
        save(&library, "engines/hold.scd", &text);
        // Two seconds.
        for _ in 0..2 {
            match session.next() {
                Line::Bar { .. } => {}
                Line::Error {
                    code,
                    message,
                    diagnostics,
                } => {
                    let mut error = Error::new(code, message);
                    error.diagnostics = diagnostics;
                    break 'saves error;
                }
                line => panic!("{line:?}"),
            }
        }
        assert!(broken.elapsed() < Duration::from_secs(28));
    };
    assert_is_hanging(&error, "hold");
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
}

#[test]
fn only_engines_that_changed_are_compiled() {
    let library = library("export default pattern({ bpm: 240 }, [sound('hold').play('x...')])");
    note_compilers(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    save(&library, "engines/deaf.scd", HANGING);
    assert_is_hanging(&session.next_error(), "deaf");
    let count = compilers(&library).len();

    let saved = Instant::now();
    let louder = HOLD.replace("amp = 0.1", "amp = 0.2");
    save(&library, "engines/hold.scd", &louder);
    let reload = session.next_reload();
    assert_eq!(
        (reload.change, &*reload.engines),
        (Change::Engine, &["hold".into()][..])
    );
    let took = saved.elapsed();
    println!("it took {took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
    // Another one that is broken is reported alone.
    save(&library, "engines/blip.scd", "oops");
    let found = problems(&session.next_error());
    assert!(
        found.len() == 1 && found[0].starts_with("engines/blip.scd:"),
        "{found:?}"
    );
    // One was started after the one that hung, and is still used.
    assert_eq!(compilers(&library).len(), count + 1);

    // All is well once none of them is broken, which includes one that is gone.
    save(&library, "engines/blip.scd", BLIP);
    sleep(1000);
    fs::remove_file(library.path().join("engines/deaf.scd")).unwrap();
    assert_eq!(session.next_reload().change, Change::None);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
}

#[test]
fn engines_are_compiled_after_all_once_sclang_works_again() {
    let text = "export default pattern({ bpm: 240 }, [sound('hold').play('x...')])";
    let library = library(text);
    note_compilers(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    let path = library.path().join("stand-ins/sclang");
    let working = fs::read_to_string(&path).unwrap();
    fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
    // The one that is kept for the next compile.
    let pid = compilers(&library).pop().unwrap();
    let mut kill = Command::new("/bin/kill");
    assert!(kill.args(["-9", &pid]).status().unwrap().success());
    let louder = HOLD.replace("amp = 0.1", "amp = 0.2");
    save(&library, "engines/hold.scd", &louder);
    assert_eq!(session.next_error().code, "sclang_failed");
    fs::write(&path, working).unwrap();
    // Any save is a reason to try again.
    save(&library, "main.js", &format!("// New.\n{text}"));
    assert_eq!(session.next_reload().change, Change::Engine);
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
}

#[test]
fn a_broken_pattern_does_not_hold_up_engines() {
    let text = |sound: &str, steps: &str| {
        format!("export default pattern({{ bpm: 240 }}, [sound('hold', {sound}).play('{steps}')])")
    };
    let library = library(&text("{ id: 1 }", "x..."));
    let pattern = evaluated(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    let asker = Asker::new(&session);
    session.wait_for_bar((1, 1));
    // The control tells the versions of the engine apart.
    let version = |number: u32| {
        HOLD.replace("id = 0|", &format!("id = 0, version = {number}|"))
            .replace("(specs: (", "(specs: (version: [0, 9], ")
    };
    // One that cannot be evaluated, and one that does not fit the engine.
    let broken = ["nothing()".to_owned(), text("{ id: 5000 }", "x...")];
    for (text, number) in broken.iter().zip([2, 3]) {
        save(&library, "main.js", text);
        let error = session.next_error();
        assert_eq!(problems(&error).len(), 1, "{error}");
        save(&library, "engines/hold.scd", &version(number));
        if number == 3 {
            // Still so with the new engine.
            assert_eq!(problems(&session.next_error()), problems(&error));
        }
        let reload = session.next_reload();
        assert_eq!(reload.change, Change::Engine);
        assert_eq!(reload.engines, ["hold"]);
        let told = osc::now();
        let voice = loop {
            sleep(10);
            let now = osc::now();
            let mut voices = session.voices().into_iter();
            if let Some(voice) = voices
                .find(|v| apart(told, v.due) > 0.0 && (0.05..0.15).contains(&apart(v.due, now)))
            {
                break voice;
            }
        };
        assert_eq!(voice.controls["id"], 1.0);
        let found = asker.control(voice.id, "version");
        assert_eq!(found, Some(f64::from(number)));
    }
    save(&library, "main.js", &text("{ id: 1 }", "x..."));
    assert_eq!(session.next_reload().change, Change::None);

    // One that does not fit what plays has to wait, and says so.
    save(&library, "main.js", "nothing()");
    session.next_error();
    save(&library, "engines/hold.scd", &HOLD.replace("id", "name"));
    let error = session.next_error();
    assert_eq!(error.code, "play_failed");
    assert!(error.message.contains("wait until main.js is fixed"));
    sleep(500);
    let saved = osc::now();
    save(&library, "main.js", &text("{ name: 3 }", "x."));
    assert_eq!(session.next_reload().change, Change::Engine);
    assert_eq!(session.next_reload().change, Change::Structural);
    session.wait_for_bar((2, 1));
    let lines = session.finish(Reason::Interrupted);
    assert_only_bars(&lines);
    let voices = session.voices();
    let end = voices.iter().position(|v| v.controls.contains_key("name"));
    let (before, after) = voices.split_at(end.unwrap());
    assert_plays_in_turn(before, &[(None, pattern)]);
    assert!(apart(saved, after[0].due) < 1.3);
}

#[test]
fn stopping_ends_a_compile_that_hangs() {
    let library = library("export default pattern({ bpm: 240 }, [sound('hold').play('x...')])");
    note_compilers(&library);
    let mut session = Session::start(&library, &request(Preview::Digitakt));
    session.wait_for_bar((1, 1));
    save(&library, "engines/hold.scd", HANGING);
    // It is still compiling, and the pattern goes on.
    session.wait_for_bar((4, 1));
    let stopped = Instant::now();
    let lines = session.finish(Reason::Interrupted);
    assert!(
        stopped.elapsed() < Duration::from_secs(2),
        "{:?}",
        stopped.elapsed()
    );
    assert_only_bars(&lines);
    let pids = compilers(&library);
    assert!(!pids.is_empty());
    for pid in &pids {
        let mut kill = Command::new("/bin/sh");
        kill.args(["-c", "kill -0 \"$0\" 2>/dev/null", pid]);
        assert!(!kill.status().unwrap().success(), "sclang {pid} is running");
    }
    let cache = fs::read_dir(library.path().join(".cache")).unwrap();
    let mut names = cache.map(|entry| entry.unwrap().file_name());
    assert!(!names.any(|name| name.to_str().unwrap().ends_with(".tmp")));
}
