use aion_engine::check::{MidiSettings, SoundSettings};
use aion_engine::pattern::Params;

use super::*;

const UNICODE: Style = Style {
    unicode: true,
    color: false,
};
const ASCII: Style = Style {
    unicode: false,
    color: false,
};
const LARGE: Size = Size {
    width: 80,
    height: 24,
};
const SMALL: Size = Size {
    width: 48,
    height: 12,
};
const TINY: Size = Size {
    width: 32,
    height: 6,
};

/// A track from a step string, as `play` reads one. `m` is a mapped hit.
fn track(instrument: InspectedInstrument, written: &str) -> InspectedTrack {
    let mut steps = Vec::new();
    let mut ties = Vec::new();
    for c in written.chars().filter(|c| !c.is_whitespace()) {
        match c {
            'x' => steps.push(Some(Params::new())),
            'm' => steps.push(Some(Params::from([("amp".to_owned(), 0.1)]))),
            '-' => {
                ties.push(steps.len());
                steps.push(None);
            }
            _ => steps.push(None),
        }
    }
    InspectedTrack {
        instrument,
        steps,
        ties,
    }
}

fn synth(engine: &str, written: &str) -> InspectedTrack {
    let settings = SoundSettings {
        engine: engine.to_owned(),
        params: Params::new(),
        duration: None,
        seed: 0,
        vary: false,
    };
    track(InspectedInstrument::Sound(settings), written)
}

fn midi(channel: u8, written: &str) -> InspectedTrack {
    let settings = MidiSettings { channel, note: 60 };
    track(InspectedInstrument::Midi { midi: settings }, written)
}

fn pattern(tracks: Vec<InspectedTrack>) -> InspectedPattern {
    InspectedPattern {
        bpm: 126.0,
        bars: 4,
        swing: 54.0,
        seed: 0,
        tracks,
    }
}

/// Four bars with a seven-step track, ties, mapped steps, a MIDI track and two
/// tracks of the same engine.
fn groove() -> InspectedPattern {
    pattern(vec![
        synth("kick", "x... x... x... x..."),
        synth("snare", ".... x... .... m..."),
        synth("hat", "x.m. ..x"),
        synth("bass", "x--- .... m-x. ...."),
        synth("bass", ".... .... ...x ..m-"),
        midi(3, "x... .... x... ...."),
    ])
}

fn view(pattern: &InspectedPattern) -> View<'_> {
    View {
        file: "relay.js",
        pattern,
        at: Some(At {
            cycle: 3,
            bar: 1,
            step: 8,
        }),
        paused: false,
        muted: false,
        keys: true,
        pending: false,
        reloaded: false,
        clipping: None,
        failure: None,
    }
}

fn failure() -> Diagnostic {
    Diagnostic::error("Unknown step \"?\"")
        .in_file("relay.js")
        .at_line(18)
}

#[track_caller]
fn assert_frame(view: &View, size: Size, style: Style, expected: &str) {
    let lines = frame(view, size, style);
    assert_fits(&lines, size);
    assert_eq!(lines.join("\n"), expected.trim_matches('\n'));
}

#[track_caller]
fn assert_fits(lines: &[String], size: Size) {
    assert!(lines.len() < size.height.max(2), "{size:?}: {lines:#?}");
    for line in lines {
        let plain = line.replace(ACCENT.0, "").replace(ACCENT.1, "");
        assert!(!plain.chars().any(char::is_control), "{line:?}");
        let cells = unicode_width::UnicodeWidthStr::width(plain.as_str());
        assert!(cells < size.width.max(1), "{size:?}: {line:?}");
    }
}

#[test]
fn playing_at_80_by_24_and_48_by_12() {
    let groove = groove();
    let expected = "
relay.js    126 BPM    swing 54%    bar 1/4    loop 3
                     ^
01 kick    ■··· ■··· ■··· ■···
02 snare   ···· ■··· ···· ■···
03 hat     ■·■· ··■■ ·■·· ·■■·
04 bass    ■─── ···· ■─■· ····
05 bass    ···· ···· ···■ ··■─
06 MIDI 3  ■··· ···· ■··· ····
Playing   Space pause    Ctrl-C stop";
    assert_frame(&view(&groove), LARGE, UNICODE, expected);
    let small = expected.replace(
        "relay.js    126 BPM    swing 54%    bar 1/4    loop 3",
        "relay.js  126 BPM  swing 54%  bar 1/4  loop 3",
    );
    assert_frame(&view(&groove), SMALL, UNICODE, &small);
}

#[test]
fn the_ascii_fallback_is_that_of_the_sketch() {
    let groove = groove();
    let expected = "
relay.js    126 BPM    swing 54%    bar 1/4    loop 3
                     ^
01 kick    x... x... x... x...
02 snare   .... x... .... x...
03 hat     x.x. ..xx .x.. .xx.
04 bass    x--- .... x-x. ....
05 bass    .... .... ...x ..x-
06 MIDI 3  x... .... x... ....
Playing   Space pause    Ctrl-C stop";
    assert_frame(&view(&groove), LARGE, ASCII, expected);
}

#[test]
fn paused_and_muted() {
    let groove = groove();
    let view = View {
        paused: true,
        muted: true,
        ..view(&groove)
    };
    let footer = "Paused    Muted    Space resume    Ctrl-C stop";
    for size in [LARGE, SMALL] {
        assert_eq!(frame(&view, size, UNICODE).last().unwrap(), footer);
    }
    assert_frame(&view, TINY, UNICODE, "Paused  muted  bar 1/4  step 9");
    let playing = View {
        paused: false,
        keys: false,
        ..view
    };
    let lines = frame(&playing, LARGE, UNICODE);
    assert_eq!(lines.last().unwrap(), "Playing   Muted    Ctrl-C stop");
}

#[test]
fn a_pending_reload() {
    let groove = groove();
    let view = View {
        pending: true,
        ..view(&groove)
    };
    let expected = "
relay.js  126 BPM  swing 54%  bar 1/4  loop 3
                     ^
01 kick    ■··· ■··· ■··· ■···
02 snare   ···· ■··· ···· ■···
03 hat     ■·■· ··■■ ·■·· ·■■·
04 bass    ■─── ···· ■─■· ····
05 bass    ···· ···· ···■ ··■─
06 MIDI 3  ■··· ···· ■··· ····
Playing   Space pause    Ctrl-C stop
Reload pending  starts at the next bar";
    assert_frame(&view, SMALL, UNICODE, expected);
    let large = frame(&view, LARGE, UNICODE);
    assert_eq!(
        large.last().unwrap(),
        "Reload pending  starts at the next bar"
    );
}

#[test]
fn a_failed_save_and_the_recovery_from_it() {
    let groove = groove();
    let failure = failure();
    let failed = View {
        failure: Some(&failure),
        ..view(&groove)
    };
    let large = frame(&failed, LARGE, UNICODE);
    assert_fits(&large, LARGE);
    assert_eq!(
        large.last().unwrap(),
        "relay.js:18  Unknown step \"?\"  ·  Playing last valid pattern"
    );
    let small = frame(&failed, SMALL, UNICODE);
    assert_eq!(small.last().unwrap(), "relay.js:18  Unknown step \"?\"");
    // The grid goes on as it was.
    assert_eq!(small[..9], frame(&view(&groove), SMALL, UNICODE));
    assert_frame(&failed, TINY, UNICODE, "Playing bar 1 step 9 aion check");

    let recovered = View {
        reloaded: true,
        ..view(&groove)
    };
    for size in [LARGE, SMALL] {
        let lines = frame(&recovered, size, UNICODE);
        assert_eq!(lines.last().unwrap(), "Reloaded");
        assert!(!lines.join("\n").contains("Unknown"));
    }
}

#[test]
fn a_long_failure_keeps_the_line_and_a_way_to_all_of_it() {
    let groove = groove();
    let long = Diagnostic::error(
        "play(): unknown step character \"?\" at position 3; use \"x\" for a hit\nsecond",
    )
    .in_file("patterns/a/very/deep/directory/of/grooves/relay.js")
    .at_line(18);
    let view = View {
        failure: Some(&long),
        ..view(&groove)
    };
    let lines = frame(&view, SMALL, UNICODE);
    assert_fits(&lines, SMALL);
    assert_eq!(
        lines.last().unwrap(),
        "patterns/a/v…:18  play(): unknow…  (aion check)"
    );
}

#[test]
fn muted_and_failed_still_fit_the_smallest_line() {
    let groove = groove();
    let failure = failure();
    let view = View {
        paused: true,
        muted: true,
        pending: true,
        clipping: Some(1.0),
        failure: Some(&failure),
        ..view(&groove)
    };
    assert_frame(&view, TINY, UNICODE, "Paused muted 1:9 aion check");
}

#[test]
fn clipping() {
    let groove = groove();
    let view = View {
        clipping: Some(1.25),
        ..view(&groove)
    };
    for size in [LARGE, SMALL] {
        let lines = frame(&view, size, UNICODE);
        assert_fits(&lines, size);
        assert_eq!(
            lines.last().unwrap(),
            "Clipping  1.2 dB too loud, lower amp"
        );
    }
    assert_frame(&view, TINY, UNICODE, "Playing  bar 1/4  step 9");
    let wide = Size {
        width: 60,
        height: 6,
    };
    assert_frame(
        &view,
        wide,
        UNICODE,
        "Playing  bar 1/4  step 9  clipping  relay.js",
    );
}

#[test]
fn a_short_track_repeats_from_the_start_of_the_cycle() {
    let pattern = pattern(vec![synth("hat", "x.m- ..x"), synth("none", "")]);
    let bar = |bar| {
        let view = View {
            at: Some(At {
                cycle: 1,
                bar,
                step: 0,
            }),
            ..view(&pattern)
        };
        frame(&view, LARGE, ASCII)[2..4].to_vec()
    };
    assert_eq!(
        bar(1),
        [
            "01 hat    x.x- ..xx .x-. .xx.",
            "02 none   .... .... .... ...."
        ]
    );
    // Step 16 of the cycle is the third written step.
    assert_eq!(bar(2)[0], "01 hat    x-.. xx.x -..x x.x-");
}

#[test]
fn a_tie_does_not_carry_over_into_a_repetition() {
    // As `play` never writes a tie first, a dash there is not drawn as one by
    // the track before it either.
    let pattern = pattern(vec![synth("pad", "..x--")]);
    assert_eq!(
        frame(&view(&pattern), LARGE, ASCII)[2],
        "01 pad    ..x- -..x --.. x--."
    );
}

#[test]
fn no_tracks_and_no_position_yet() {
    let pattern = pattern(Vec::new());
    let view = View {
        at: None,
        ..view(&pattern)
    };
    assert_frame(
        &view,
        SMALL,
        UNICODE,
        "
relay.js  126 BPM  swing 54%  bar 1/4  loop 1

Playing   Space pause    Ctrl-C stop",
    );
}

#[test]
fn shrinking_bounds_the_rows_and_growing_brings_them_back() {
    let tracks = (0..12).map(|_| synth("kick", "x...")).collect();
    let pattern = pattern(tracks);
    let failure = failure();
    let view = View {
        pending: true,
        failure: Some(&failure),
        ..view(&pattern)
    };
    let short = Size {
        width: 48,
        height: 7,
    };
    assert_frame(
        &view,
        short,
        ASCII,
        "
relay.js  126 BPM  swing 54%  bar 1/4  loop 3
                    ^
01 kick   x... x... x... x...
+11 more tracks
Playing   Space pause    Ctrl-C stop
relay.js:18  Unknown step \"?\"",
    );
    let medium = frame(&view, SMALL, ASCII);
    assert_fits(&medium, SMALL);
    assert_eq!(medium[7], "+7 more tracks");
    let large = frame(&view, LARGE, ASCII);
    assert_eq!(large.len(), 17);
    assert!(!large.join("\n").contains("more track"));

    let before = frame(&view, LARGE, ASCII);
    for width in 0..=90 {
        for height in 0..=30 {
            let size = Size { width, height };
            for style in [ASCII, UNICODE] {
                assert_fits(&frame(&view, size, style), size);
            }
        }
    }
    assert_eq!(frame(&view, LARGE, ASCII), before);
}

#[test]
fn long_and_wide_names_are_cut_between_cells() {
    let pattern = pattern(vec![
        synth(&"long_engine_name".repeat(8), "x..."),
        synth("太鼓太鼓太鼓太鼓太鼓太鼓太鼓太鼓", "x..."),
        synth("e\u{301}\u{200d}🥁", "x..."),
    ]);
    let failure = Diagnostic::error("太鼓".repeat(40)).in_file("太鼓".repeat(40));
    let view = View {
        file: &"ドラム".repeat(30),
        failure: Some(&failure),
        ..view(&pattern)
    };
    for width in 1..=90 {
        for height in [1, 6, 12, 24] {
            let size = Size { width, height };
            assert_fits(&frame(&view, size, UNICODE), size);
        }
    }
    let lines = frame(&view, SMALL, UNICODE);
    assert!(lines[0].ends_with("…  bar 1/4"), "{}", lines[0]);
    // The grid stays in its columns whatever the names are made of. A wide
    // character that only half fits is left out whole.
    assert_eq!(lines[2], "01 long_engine_namelong_e…  ■··· ■··· ■··· ■···");
    assert_eq!(lines[3], "02 太鼓太鼓太鼓太鼓太鼓太…  ■··· ■··· ■··· ■···");
    assert_eq!(
        lines[4],
        "03 e\u{301}🥁                      ■··· ■··· ■··· ■···"
    );
}

#[test]
fn untrusted_text_cannot_move_the_cursor() {
    let evil = "a\x1b[2J\r\n\t\u{9b}1A\u{202e}b";
    let pattern = pattern(vec![synth(evil, "x...")]);
    let failure = Diagnostic::error(evil).in_file(evil);
    let view = View {
        file: evil,
        failure: Some(&failure),
        ..view(&pattern)
    };
    for size in [LARGE, SMALL, TINY] {
        let lines = frame(&view, size, UNICODE);
        assert_fits(&lines, size);
    }
    assert!(frame(&view, LARGE, UNICODE)[0].starts_with("a?[2J????1Ab    126 BPM"));
    let start = Start {
        device: Some(evil.to_owned()),
        midi: Some(evil.to_owned()),
        ..start()
    };
    assert_fits(&startup(&start, LARGE, UNICODE), LARGE);
    // Without Unicode, a name cannot take more cells than are counted.
    assert_eq!(
        startup(
            &Start {
                midi: Some("Tâkt".to_owned()),
                ..start
            },
            LARGE,
            ASCII
        )[1],
        "MIDI   T?kt"
    );
}

fn start() -> Start {
    Start {
        file: "relay.js".to_owned(),
        preview: Preview::Digitakt,
        device: None,
        midi: None,
        silent: false,
        pattern: None,
        sounds: None,
    }
}

#[test]
fn startup_names_where_audio_and_midi_go() {
    assert_eq!(
        startup(&start(), LARGE, UNICODE),
        ["Audio  default output  digitakt (mono)"]
    );
    let routed = Start {
        preview: Preview::Stereo,
        device: Some("Scarlett 2i2".to_owned()),
        midi: Some("Elektron Digitakt".to_owned()),
        silent: true,
        ..start()
    };
    for size in [LARGE, SMALL] {
        assert_eq!(
            startup(&routed, size, UNICODE),
            [
                "Audio, muted  Scarlett 2i2  stereo",
                "MIDI   Elektron Digitakt"
            ]
        );
    }
}

#[test]
fn color_marks_only_the_position_and_no_color_leaves_none() {
    let style = |vars: &[(&str, &str)]| {
        Style::from_env(|name| {
            let found = vars.iter().find(|(var, _)| *var == name);
            found.map(|(_, value)| value.into())
        })
    };
    let color = style(&[("LANG", "en_GB.UTF-8")]);
    let monochrome = style(&[("LANG", "en_GB.UTF-8"), ("NO_COLOR", "1")]);
    let empty = style(&[("LANG", "en_GB.UTF-8"), ("NO_COLOR", "")]);
    assert_eq!(
        color,
        Style {
            unicode: true,
            color: true
        }
    );
    assert_eq!(monochrome, UNICODE);
    assert_eq!(empty, color);
    for vars in [
        &[][..],
        &[("LANG", "C")],
        &[("LANG", "ja_JP.UTF-8")],
        &[("LC_ALL", "POSIX"), ("LANG", "en_GB.UTF-8")],
    ] {
        assert!(!style(vars).unicode, "{vars:?}");
    }

    let groove = groove();
    let failure = failure();
    let view = View {
        muted: true,
        pending: true,
        clipping: Some(2.0),
        failure: Some(&failure),
        ..view(&groove)
    };
    let plain = frame(&view, LARGE, monochrome).join("\n");
    assert!(!plain.contains('\x1b'));
    let colored = frame(&view, LARGE, color);
    assert_fits(&colored, LARGE);
    // The caret and the column of each of the six tracks.
    let colored = colored.join("\n");
    assert_eq!(colored.matches(ACCENT.0).count(), 7);
    assert_eq!(colored.replace(ACCENT.0, "").replace(ACCENT.1, ""), plain);
    // Braille is for the audio strip.
    assert!(
        !plain
            .chars()
            .any(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
    );
}
