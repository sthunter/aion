use std::sync::LazyLock;
use std::time::Duration;

use aion_engine::check::{MidiSettings, SoundSettings};
use aion_engine::pattern::Params;

use super::*;

fn style(unicode: bool, vars: &[(&str, &str)]) -> Style {
    let palette = Palette::new(Theme::default(), |name| {
        let found = vars.iter().find(|(var, _)| *var == name);
        found.map(|(_, value)| value.into())
    });
    Style { unicode, palette }
}

pub(super) static UNICODE: LazyLock<Style> = LazyLock::new(|| style(true, &[("NO_COLOR", "1")]));
pub(super) static ASCII: LazyLock<Style> = LazyLock::new(|| style(false, &[("NO_COLOR", "1")]));

/// The text without the color codes.
fn uncolored(line: &str) -> String {
    let mut parts = line.split('\x1b');
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (code, rest) = part.split_once('m').expect("a color code");
        assert!(code.starts_with('['), "{line:?}");
        plain.push_str(rest);
    }
    plain
}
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

pub(super) fn synth(engine: &str, written: &str) -> InspectedTrack {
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
pub(super) fn groove() -> InspectedPattern {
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
        state: State::Playing,
        muted: false,
        keys: true,
        pending: false,
        reloaded: false,
        clipping: None,
        failure: None,
        mix: None,
    }
}

/// Two seconds in which each of four hits fades away.
fn mix() -> Reading {
    let hit = [-10.0, -20.0, -25.0, -40.0, -50.0, -70.0];
    let levels = (0..40).map(|column| {
        let level = hit.get(column % 10).map(|db: &f32| 10f32.powf(db / 20.0));
        Some(level.unwrap_or(0.0))
    });
    Reading {
        sound: None,
        levels: levels.collect(),
        column: Duration::from_millis(50),
        is_live: true,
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
        let plain = uncolored(line);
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
                               ▾
01 kick    • · · ·   • · · ·   • · · ·   • · · ·
02 snare   · · · ·   • · · ·   · · · ·   • · · ·
03 hat     • · • ·   · · • •   · • · ·   · • • ·
04 bass    • ─ ─ ─   · · · ·   • ─ • ·   · · · ·
05 bass    · · · ·   · · · ·   · · · •   · · • ─
06 MIDI 3  • · · ·   · · · ·   • · · ·   · · · ·
Playing   Space pause    Ctrl-C stop";
    assert_frame(&view(&groove), LARGE, *UNICODE, expected);
    let small = "
relay.js  126 BPM  swing 54%  bar 1/4  loop 3
                             ▾
01 kick    • · · ·  • · · ·  • · · ·  • · · ·
02 snare   · · · ·  • · · ·  · · · ·  • · · ·
03 hat     • · • ·  · · • •  · • · ·  · • • ·
04 bass    • ─ ─ ─  · · · ·  • ─ • ·  · · · ·
05 bass    · · · ·  · · · ·  · · · •  · · • ─
06 MIDI 3  • · · ·  · · · ·  • · · ·  · · · ·
Playing   Space pause    Ctrl-C stop";
    assert_frame(&view(&groove), SMALL, *UNICODE, small);
}

#[test]
fn ascii_uses_the_same_spacing() {
    let groove = groove();
    let expected = "
relay.js    126 BPM    swing 54%    bar 1/4    loop 3
                               v
01 kick    x . . .   x . . .   x . . .   x . . .
02 snare   . . . .   x . . .   . . . .   x . . .
03 hat     x . x .   . . x x   . x . .   . x x .
04 bass    x - - -   . . . .   x - x .   . . . .
05 bass    . . . .   . . . .   . . . x   . . x -
06 MIDI 3  x . . .   . . . .   x . . .   . . . .
Playing   Space pause    Ctrl-C stop";
    assert_frame(&view(&groove), LARGE, *ASCII, expected);
}

#[test]
fn paused_and_muted() {
    let groove = groove();
    let view = View {
        state: State::Paused,
        muted: true,
        ..view(&groove)
    };
    let footer = "Paused    Muted    Space resume    Ctrl-C stop";
    for size in [LARGE, SMALL] {
        assert_eq!(frame(&view, size, *UNICODE).last().unwrap(), footer);
    }
    assert_frame(&view, TINY, *UNICODE, "Paused  muted  bar 1/4  step 9");
    let playing = View {
        state: State::Playing,
        keys: false,
        ..view
    };
    let lines = frame(&playing, LARGE, *UNICODE);
    assert_eq!(lines.last().unwrap(), "Playing   Muted    Ctrl-C stop");
}

#[test]
fn a_request_shows_apart_from_what_the_player_has_done() {
    let groove = groove();
    for (state, footer) in [
        (State::Playing, "Playing   Space pause    Ctrl-C stop"),
        (State::Pausing, "Pausing   Space resume    Ctrl-C stop"),
        (State::Paused, "Paused    Space resume    Ctrl-C stop"),
        (State::Resuming, "Resuming  Space pause    Ctrl-C stop"),
    ] {
        let view = View {
            state,
            ..view(&groove)
        };
        assert_eq!(frame(&view, LARGE, *UNICODE).last().unwrap(), footer);
        let line = format!("{}  bar 1/4  step 9", state.name());
        assert!(frame(&view, TINY, *UNICODE)[0].starts_with(&line));
    }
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
                             ▾
01 kick    • · · ·  • · · ·  • · · ·  • · · ·
02 snare   · · · ·  • · · ·  · · · ·  • · · ·
03 hat     • · • ·  · · • •  · • · ·  · • • ·
04 bass    • ─ ─ ─  · · · ·  • ─ • ·  · · · ·
05 bass    · · · ·  · · · ·  · · · •  · · • ─
06 MIDI 3  • · · ·  · · · ·  • · · ·  · · · ·
Playing   Space pause    Ctrl-C stop
Reload pending  starts at the next bar";
    assert_frame(&view, SMALL, *UNICODE, expected);
    let large = frame(&view, LARGE, *UNICODE);
    assert_eq!(
        large.last().unwrap(),
        "Reload pending  starts at the next bar"
    );
    let paused = View {
        state: State::Paused,
        ..view
    };
    assert_eq!(
        frame(&paused, LARGE, *UNICODE).last().unwrap(),
        "Reload pending  starts at bar 1 on resume"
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
    let large = frame(&failed, LARGE, *UNICODE);
    assert_fits(&large, LARGE);
    assert_eq!(
        large.last().unwrap(),
        "relay.js:18  Unknown step \"?\"  ·  Playing last valid pattern"
    );
    let small = frame(&failed, SMALL, *UNICODE);
    assert_eq!(small.last().unwrap(), "relay.js:18  Unknown step \"?\"");
    // The grid goes on as it was.
    assert_eq!(small[..9], frame(&view(&groove), SMALL, *UNICODE));
    assert_frame(&failed, TINY, *UNICODE, "Playing bar 1 step 9 aion check");

    let recovered = View {
        reloaded: true,
        ..view(&groove)
    };
    for size in [LARGE, SMALL] {
        let lines = frame(&recovered, size, *UNICODE);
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
    let lines = frame(&view, SMALL, *UNICODE);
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
        state: State::Paused,
        muted: true,
        pending: true,
        clipping: Some(1.0),
        failure: Some(&failure),
        ..view(&groove)
    };
    assert_frame(&view, TINY, *UNICODE, "Paused muted 1:9 aion check");
}

#[test]
fn clipping() {
    let groove = groove();
    let view = View {
        clipping: Some(1.25),
        ..view(&groove)
    };
    for size in [LARGE, SMALL] {
        let lines = frame(&view, size, *UNICODE);
        assert_fits(&lines, size);
        assert_eq!(
            lines.last().unwrap(),
            "Clipping  1.2 dB too loud, lower amp"
        );
    }
    assert_frame(&view, TINY, *UNICODE, "Playing  bar 1/4  step 9");
    let wide = Size {
        width: 60,
        height: 6,
    };
    assert_frame(
        &view,
        wide,
        *UNICODE,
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
        frame(&view, LARGE, *ASCII)[2..4].to_vec()
    };
    assert_eq!(
        bar(1),
        [
            "01 hat    x . x -   . . x x   . x - .   . x x .",
            "02 none   . . . .   . . . .   . . . .   . . . ."
        ]
    );
    // Step 16 of the cycle is the third written step.
    assert_eq!(bar(2)[0], "01 hat    x - . .   x x . x   - . . x   x . x -");
}

#[test]
fn a_tie_does_not_carry_over_into_a_repetition() {
    // As `play` never writes a tie first, a dash there is not drawn as one by
    // the track before it either.
    let pattern = pattern(vec![synth("pad", "..x--")]);
    assert_eq!(
        frame(&view(&pattern), LARGE, *ASCII)[2],
        "01 pad    . . x -   - . . x   - - . .   x - - ."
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
        *UNICODE,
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
        *ASCII,
        "
relay.js  126 BPM  swing 54%  bar 1/4  loop 3
                              v
01 kick   x . . .   x . . .   x . . .   x . . .
+11 more tracks
Playing   Space pause    Ctrl-C stop
relay.js:18  Unknown step \"?\"",
    );
    let medium = frame(&view, SMALL, *ASCII);
    assert_fits(&medium, SMALL);
    assert_eq!(medium[7], "+7 more tracks");
    let large = frame(&view, LARGE, *ASCII);
    assert_eq!(large.len(), 17);
    assert!(!large.join("\n").contains("more track"));

    let before = frame(&view, LARGE, *ASCII);
    for width in 0..=90 {
        for height in 0..=30 {
            let size = Size { width, height };
            for style in [*ASCII, *UNICODE] {
                assert_fits(&frame(&view, size, style), size);
            }
        }
    }
    assert_eq!(frame(&view, LARGE, *ASCII), before);
}

#[test]
fn the_caret_follows_each_step_as_the_gaps_shrink() {
    let pattern = pattern(vec![synth("kick", "x-..")]);
    let mut view = view(&pattern);
    let color = style(true, &[("COLORTERM", "truecolor")]);
    for (width, beat_gap) in [(48, 3), (47, 2), (45, 2), (44, 1), (33, 1)] {
        let size = Size { width, height: 12 };
        for step in 0..16 {
            view.at.as_mut().unwrap().step = step;
            let lines = frame(&view, size, color);
            assert_fits(&lines, size);
            let row = uncolored(&lines[2]);
            let columns: Vec<_> = row
                .chars()
                .enumerate()
                .filter_map(|(i, c)| matches!(c, '•' | '·' | '─').then_some(i))
                .collect();
            assert_eq!(columns.len(), 16);
            assert_eq!(columns[4] - columns[3], beat_gap + 1);
            assert_eq!(uncolored(&lines[1]).find('▾'), Some(columns[step as usize]));
            let symbol = match step % 4 {
                0 => "\x1b[1m•\x1b[22m",
                1 => "─",
                _ => "\x1b[2m·\x1b[22m",
            };
            assert!(lines[2].contains(&color.palette.paint(Role::Playhead, symbol)));
        }
    }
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
            assert_fits(&frame(&view, size, *UNICODE), size);
        }
    }
    let lines = frame(&view, SMALL, *UNICODE);
    assert!(lines[0].ends_with("…  bar 1/4"), "{}", lines[0]);
    // The grid stays in its columns whatever the names are made of. A wide
    // character that only half fits is left out whole.
    assert_eq!(lines[2], "01 long_engine_namelong_e…  •··· •··· •··· •···");
    assert_eq!(lines[3], "02 太鼓太鼓太鼓太鼓太鼓太…  •··· •··· •··· •···");
    assert_eq!(
        lines[4],
        "03 e\u{301}🥁                      •··· •··· •··· •···"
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
        let lines = frame(&view, size, *UNICODE);
        assert_fits(&lines, size);
    }
    assert!(frame(&view, LARGE, *UNICODE)[0].starts_with("a?[2J????1Ab    126 BPM"));
    let start = Start {
        device: Some(evil.to_owned()),
        midi: Some(evil.to_owned()),
        ..start()
    };
    assert_fits(&startup(&start, LARGE, *UNICODE), LARGE);
    // Without Unicode, a name cannot take more cells than are counted.
    assert_eq!(
        startup(
            &Start {
                midi: Some("Tâkt".to_owned()),
                ..start
            },
            LARGE,
            *ASCII
        )[1],
        "MIDI   T?kt"
    );
}

pub(super) fn start() -> Start {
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
        startup(&start(), LARGE, *UNICODE),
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
            startup(&routed, size, *UNICODE),
            [
                "Audio, muted  Scarlett 2i2  stereo",
                "MIDI   Elektron Digitakt"
            ]
        );
    }
}

#[test]
fn the_locale_picks_the_symbols_and_no_color_leaves_none() {
    let from_env = |vars: &[(&str, &str)]| {
        Style::from_env(Theme::default(), |name| {
            let found = vars.iter().find(|(var, _)| *var == name);
            found.map(|(_, value)| value.into())
        })
    };
    let color = from_env(&[("LANG", "en_GB.UTF-8")]);
    assert_eq!(color, style(true, &[]));
    let monochrome = from_env(&[("LANG", "en_GB.UTF-8"), ("NO_COLOR", "1")]);
    assert_eq!(monochrome, *UNICODE);
    let empty = from_env(&[("LANG", "en_GB.UTF-8"), ("NO_COLOR", "")]);
    assert_eq!(empty, color);
    for vars in [
        &[][..],
        &[("LANG", "C")],
        &[("LANG", "ja_JP.UTF-8")],
        &[("LC_ALL", "POSIX"), ("LANG", "en_GB.UTF-8")],
    ] {
        assert!(!from_env(vars).unicode, "{vars:?}");
    }
}

#[test]
fn colors_go_by_role_and_the_words_stay_without_them() {
    let groove = groove();
    let failure = failure();
    let view = View {
        muted: true,
        pending: true,
        reloaded: true,
        clipping: Some(2.0),
        failure: Some(&failure),
        ..view(&groove)
    };
    let color = style(true, &[]);
    let paint = |role, text| color.palette.paint(role, text);
    // How many of the six tracks fit above the four messages.
    for (size, rows) in [(LARGE, 6), (SMALL, 3)] {
        let plain = frame(&view, size, *UNICODE).join("\n");
        assert!(!plain.contains('\x1b'));
        let lines = frame(&view, size, color);
        assert_fits(&lines, size);
        let colored = lines.join("\n");
        assert_eq!(uncolored(&colored), plain);
        // The caret and the column of each track.
        let caret = paint(Role::Playhead, "▾");
        assert!(lines[1].ends_with(&caret), "{:?}", lines[1]);
        let playhead = caret.split('▾').next().unwrap();
        assert_eq!(colored.matches(playhead).count(), 1 + rows);
        // Only the label of a message, never the header or the state.
        for (role, label) in [
            (Role::Error, "relay.js:18"),
            (Role::Error, "Clipping"),
            (Role::Success, "Reloaded"),
        ] {
            let label = paint(role, label);
            assert!(lines.iter().any(|l| l.starts_with(&label)), "{colored:?}");
        }
        let styled = plain
            .lines()
            .skip(2)
            .take(rows)
            .map(|row| row.matches(['•', '·']).count())
            .sum::<usize>();
        assert_eq!(
            colored.matches('\x1b').count(),
            2 * (1 + rows + 3 + styled),
            "{colored:?}"
        );
        // Braille is for the audio strip.
        let braille = |c| ('\u{2800}'..='\u{28ff}').contains(&c);
        assert!(!plain.contains(braille));
    }

    let compact = frame(&view, TINY, color);
    assert_eq!(
        uncolored(&compact[0]),
        frame(&view, TINY, *UNICODE)[0],
        "{compact:?}"
    );
    assert!(compact[0].contains(&paint(Role::Error, "aion check")));
    let wide = Size {
        width: 100,
        height: 6,
    };
    let compact = &frame(&view, wide, color)[0];
    for (role, field) in [
        (Role::Error, "error: aion check"),
        (Role::Error, "clipping"),
        (Role::Success, "reloaded"),
    ] {
        assert!(compact.contains(&paint(role, field)), "{compact:?}");
    }
    assert_eq!(compact.matches('\x1b').count(), 6, "{compact:?}");
}

#[test]
fn a_failure_is_colored_however_it_is_cut() {
    let groove = groove();
    let color = style(true, &[]);
    let failures = [
        failure(),
        Diagnostic::error("No MIDI port"),
        Diagnostic::error("a long cause ".repeat(20)),
        Diagnostic::error("cause")
            .in_file("long/".repeat(30))
            .at_line(3),
    ];
    for failure in &failures {
        let view = View {
            failure: Some(failure),
            ..view(&groove)
        };
        for width in 33..=90 {
            let size = Size { width, height: 24 };
            let lines = frame(&view, size, color);
            assert_fits(&lines, size);
            let last = lines.last().unwrap();
            assert!(last.starts_with("\x1b["), "{last:?}");
            let plain = frame(&view, size, *UNICODE);
            assert_eq!(uncolored(last), *plain.last().unwrap());
        }
    }
}

#[test]
fn the_mix_is_a_strip_below_the_grid() {
    let groove = groove();
    let mix = mix();
    let view = View {
        mix: Some(&mix),
        muted: true,
        ..view(&groove)
    };
    let expected = "
relay.js  126 BPM  swing 54%  bar 1/4  loop 3
                             ▾
01 kick    • · · ·  • · · ·  • · · ·  • · · ·
02 snare   · · · ·  • · · ·  · · · ·  • · · ·
03 hat     • · • ·  · · • •  · • · ·  · • • ·
04 bass    • ─ ─ ─  · · · ·  • ─ • ·  · · · ·
05 bass    · · · ·  · · · ·  · · · •  · · • ─
06 MIDI 3  • · · ·  · · · ·  • · · ·  · · · ·
Mix       ⣧⣄⡀  ⣧⣄⡀  ⣧⣄⡀  ⣧⣄⡀     2 s
Playing   Muted    Space pause    Ctrl-C stop";
    assert_frame(&view, SMALL, *UNICODE, expected);
    let ascii = frame(&view, SMALL, *ASCII);
    assert_fits(&ascii, SMALL);
    assert_eq!(ascii[8], "Mix       #:.  #:.  #:.  #:.     2 s");
    // The same two seconds, however wide it is.
    let wide = Size {
        width: 300,
        height: 60,
    };
    assert_eq!(
        frame(&view, wide, *UNICODE)[8],
        frame(&view, SMALL, *UNICODE)[8]
    );

    // Before there is anything to show, its place is there.
    let silence = Reading {
        levels: vec![None; 40],
        ..mix.clone()
    };
    let view = View {
        mix: Some(&silence),
        ..view
    };
    let blank = format!("Mix       {}   2 s", " ".repeat(20));
    assert_eq!(frame(&view, SMALL, *UNICODE)[8], blank);
}

#[test]
fn a_pattern_without_sounds_has_no_mix() {
    let mix = mix();
    for tracks in [vec![midi(1, "x..."), midi(2, "x...")], Vec::new()] {
        let pattern = pattern(tracks);
        let view = view(&pattern);
        let expected = frame(&view, LARGE, *UNICODE);
        let view = View {
            mix: Some(&mix),
            ..view
        };
        assert_eq!(frame(&view, LARGE, *UNICODE), expected);
    }
}

#[test]
fn the_mix_goes_before_anything_else_does() {
    let groove = groove();
    let failure = failure();
    let mix = mix();
    let news = [
        view(&groove),
        View {
            clipping: Some(1.0),
            failure: Some(&failure),
            pending: true,
            reloaded: true,
            ..view(&groove)
        },
    ];
    let color = style(true, &[]);
    for without in news {
        let with = View {
            mix: Some(&mix),
            ..without.clone()
        };
        let mut seen = [false; 2];
        for width in 0..=90 {
            for height in 0..=30 {
                let size = Size { width, height };
                for style in [*ASCII, *UNICODE, color] {
                    let mut lines = frame(&with, size, style);
                    assert_fits(&lines, size);
                    let at = lines.iter().position(|line| line.starts_with("Mix "));
                    seen[usize::from(at.is_some())] = true;
                    if let Some(at) = at {
                        // Right above the state.
                        assert!(lines[at + 1].starts_with("Playing "), "{lines:#?}");
                        assert!(lines[at].ends_with("2 s"));
                        lines.remove(at);
                    }
                    assert_eq!(lines, frame(&without, size, style), "{size:?}");
                }
            }
        }
        assert_eq!(seen, [true, true]);
    }
}

#[test]
fn the_strip_has_a_color_of_its_own_and_clipping_a_label() {
    let groove = groove();
    // Loud all the time, and nothing at all.
    for level in [Some(1.0), None] {
        let mix = Reading {
            levels: vec![level; 40],
            ..mix()
        };
        let color = style(true, &[]);
        let clipped = View {
            mix: Some(&mix),
            clipping: Some(2.0),
            ..view(&groove)
        };
        let lines = frame(&clipped, LARGE, color);
        let cell = if level.is_some() { "⣿" } else { " " };
        let strip = color.palette.paint(Role::Visualizer, &cell.repeat(20));
        assert_eq!(lines[8], format!("Mix       {strip}   2 s"));
        let label = color.palette.paint(Role::Error, "Clipping");
        assert_eq!(lines[10], format!("{label}  2.0 dB too loud, lower amp"));
        // Loud alone is not clipping.
        let loud = View {
            clipping: None,
            ..clipped
        };
        let lines = frame(&loud, LARGE, color).join("\n");
        assert!(!lines.contains("Clipping"));
    }
}

fn kick(is_live: bool) -> Reading {
    Reading {
        sound: Some("kick".to_owned()),
        levels: mix().levels[..5].to_vec(),
        is_live,
        ..mix()
    }
}

#[track_caller]
fn assert_audition(view: &Audition, size: Size, expected: &[&str]) {
    let lines = audition(view, size, *UNICODE);
    assert_fits(&lines, size);
    assert_eq!(lines, expected);
}

#[test]
fn a_sound_has_a_trace_with_its_name() {
    let trace = kick(true);
    let playing = Audition {
        trace: Some(&trace),
        ..Audition::default()
    };
    // The third cell has only its left half.
    let strip = "kick      ⣷⣦⡀                    2 s";
    assert_audition(&playing, LARGE, &[strip, "Playing   Ctrl-C stop"]);
    let trace = kick(false);
    let failure = failure();
    let held = Audition {
        trace: Some(&trace),
        muted: true,
        clipping: Some(3.0),
        failure: Some(&failure),
        ..Audition::default()
    };
    let state = "Ended     Muted    Ctrl-C stop";
    let cause = "relay.js:18  Unknown step \"?\"  ·  Keeping last valid sound";
    let clipping = "Clipping  3.0 dB too loud, lower amp";
    assert_audition(&held, LARGE, &[strip, state, cause, clipping]);
    // The strip is the first to go, whether the terminal is low or narrow.
    let low = Size {
        width: 80,
        height: 4,
    };
    assert_audition(&held, low, &[state, cause, clipping]);
    let narrow = Size {
        width: 35,
        height: 24,
    };
    let lines = audition(&held, narrow, *UNICODE);
    assert_eq!(lines[0], state);
    assert_eq!(lines.len(), 3);
    assert_audition(&Audition::default(), LARGE, &["          Ctrl-C stop"]);
}

#[test]
fn a_trace_fits_whatever_its_sound_is_called() {
    let failure = failure();
    for name in [
        "a",
        "sixteen_letters_",
        &"long_name".repeat(20),
        "太鼓太鼓太鼓",
    ] {
        let trace = Reading {
            sound: Some(name.to_owned()),
            column: Duration::from_millis(50 << 24),
            ..kick(false)
        };
        let view = Audition {
            trace: Some(&trace),
            muted: true,
            reloaded: true,
            clipping: Some(1.0),
            failure: Some(&failure),
        };
        for width in 0..=90 {
            for height in 0..=10 {
                let size = Size { width, height };
                for style in [*ASCII, *UNICODE, style(true, &[])] {
                    let lines = audition(&view, size, style);
                    assert_fits(&lines, size);
                    // What cannot be left out.
                    let has_state = lines.iter().any(|line| line.starts_with("Ended"));
                    assert_eq!(has_state, height > 0 && width > 6, "{size:?}: {lines:#?}");
                }
            }
        }
    }
    let trace = Reading {
        sound: Some("sixteen_letters_".to_owned()),
        ..kick(false)
    };
    let view = Audition {
        trace: Some(&trace),
        ..Audition::default()
    };
    let wide = &audition(&view, SMALL, *UNICODE)[0];
    assert_eq!(wide, "sixteen_letters_  ⣷⣦⡀                    2 s");
    let narrow = Size {
        width: 40,
        height: 12,
    };
    let cut = &audition(&view, narrow, *UNICODE)[0];
    assert_eq!(cut, "sixteen_le…  ⣷⣦⡀                    2 s");
}
