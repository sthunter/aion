use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;

use tempfile::TempDir;

use super::*;

const MONITOR: Presentation = Presentation::Monitor { keys: true };

fn env(vars: &[(&str, &Path)]) -> impl Fn(&str) -> Option<OsString> {
    let vars: HashMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.as_os_str().to_owned()))
        .collect();
    move |name| vars.get(name).cloned()
}

fn write(config: &Path, text: impl AsRef<[u8]>) {
    fs::create_dir_all(config.join("aion")).unwrap();
    fs::write(config.join("aion/theme.json"), text).unwrap();
}

/// What `aion play` in a terminal gets with `config` as `XDG_CONFIG_HOME`.
fn start(config: &TempDir) -> (Theme, Option<String>) {
    Theme::at_startup(MONITOR, env(&[("XDG_CONFIG_HOME", config.path())]))
}

#[test]
fn an_absolute_xdg_config_home_comes_before_home() {
    let (xdg, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(xdg.path(), r##"{"error": "#000001"}"##);
    write(&home.path().join(".config"), r##"{"error": "#000002"}"##);
    let error = |xdg_value: Option<&Path>| {
        let mut vars = vec![("HOME", home.path())];
        vars.extend(xdg_value.map(|value| ("XDG_CONFIG_HOME", value)));
        let (theme, warning) = Theme::at_startup(MONITOR, env(&vars));
        assert_eq!(warning, None);
        theme.0[Role::Error as usize]
    };
    assert_eq!(error(Some(xdg.path())), Rgb(0, 0, 1));
    assert_eq!(error(None), Rgb(0, 0, 2));
    assert_eq!(error(Some(Path::new(""))), Rgb(0, 0, 2));
    assert_eq!(error(Some(Path::new("relative/config"))), Rgb(0, 0, 2));
    // An absolute one is used even if it holds no theme.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(error(Some(empty.path())), Theme::default().0[2]);

    assert_eq!(path(env(&[])), None);
    assert_eq!(path(env(&[("HOME", Path::new("relative"))])), None);
}

#[test]
fn a_missing_file_gives_the_defaults_and_is_not_created() {
    let config = tempfile::tempdir().unwrap();
    assert_eq!(start(&config), (Theme::default(), None));
    assert_eq!(fs::read_dir(config.path()).unwrap().count(), 0);
}

#[test]
fn the_sample_of_the_readme_is_the_built_in_palette() {
    let readme = include_str!("../../../../../README.md");
    let (_, after) = readme.split_once("### Colors").unwrap();
    let sample = after.split_once("```json\n").unwrap().1;
    let sample = sample.split_once("```").unwrap().0;
    let entries: serde_json::Map<String, Value> = serde_json::from_str(sample).unwrap();
    assert_eq!(entries.len(), ROLES.len());
    assert_eq!(parse(Some(sample.as_bytes())), Ok(Theme::default()));
}

#[test]
fn one_key_changes_one_role() {
    let new = Rgb(0x12, 0xab, 0xef);
    for (index, (role, name)) in ROLES.iter().enumerate() {
        assert_eq!(*role as usize, index);
        let config = tempfile::tempdir().unwrap();
        write(config.path(), format!(r##"{{"{name}": "#12abEF"}}"##));
        let mut expected = Theme::default();
        expected.0[index] = new;
        assert_eq!(start(&config), (expected, None), "{name}");
    }
}

#[test]
fn libraries_share_the_palette_and_an_edit_counts_from_the_next_start() {
    let config = tempfile::tempdir().unwrap();
    write(config.path(), r##"{"playhead": "#010203"}"##);
    // Neither a library's configuration nor a file in it has a part.
    let libraries = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    for library in &libraries {
        write(library.path(), r##"{"playhead": "#ffffff"}"##);
        fs::write(library.path().join("theme.json"), "{").unwrap();
    }
    // Where it is looked for does not depend on the library.
    let found = path(env(&[("XDG_CONFIG_HOME", config.path())])).unwrap();
    assert_eq!(found, config.path().join("aion/theme.json"));

    let first = start(&config).0;
    assert_eq!(first.0[0], Rgb(1, 2, 3));
    write(config.path(), r##"{"playhead": "#040506"}"##);
    // What was loaded stays as it was, and the next start sees the edit.
    assert_eq!(first.0[0], Rgb(1, 2, 3));
    assert_eq!(start(&config).0.0[0], Rgb(4, 5, 6));
    fs::remove_file(found).unwrap();
    assert_eq!(start(&config), (Theme::default(), None));
}

#[test]
fn anything_wrong_is_one_warning_and_the_defaults() {
    let cases: [(&[u8], &str); 14] = [
        (b"", "is not valid JSON"),
        (b"{\"error\": \"#000000\",}", "is not valid JSON"),
        (b"\xff", "is not valid JSON"),
        (b"[]", "is not a JSON object"),
        (b"\"#000000\"", "is not a JSON object"),
        (b"{\"accent\": \"#000000\"}", "unknown role \"accent\""),
        (b"{\"Error\": \"#000000\"}", "unknown role \"Error\""),
        (b"{\"error\": \"#000\"}", "error is not a"),
        (b"{\"error\": \"000000\"}", "error is not a"),
        (b"{\"error\": \"#00000g\"}", "error is not a"),
        (b"{\"error\": \"#+00000\"}", "error is not a"),
        (b"{\"error\": \"red\"}", "error is not a"),
        (b"{\"error\": null}", "error is not a"),
        // One good entry does not survive a bad one.
        (
            b"{\"error\": \"#000000\", \"success\": 1}",
            "success is not a",
        ),
    ];
    let config = tempfile::tempdir().unwrap();
    for (text, issue) in cases {
        write(config.path(), text);
        let (theme, warning) = start(&config);
        let warning = warning.unwrap();
        assert_eq!(theme, Theme::default(), "{warning}");
        assert!(warning.contains(issue), "{warning}");
        assert!(warning.contains("aion/theme.json\": "), "{warning}");
        assert!(
            warning.ends_with("; using the built-in colors"),
            "{warning}"
        );
        assert_eq!(warning.lines().count(), 1, "{warning}");
    }
}

#[test]
fn a_file_that_cannot_be_read_is_a_warning() {
    let config = tempfile::tempdir().unwrap();
    let file = config.path().join("aion/theme.json");
    let warned = |issue: &str| {
        let (theme, warning) = start(&config);
        let warning = warning.unwrap();
        assert_eq!(theme, Theme::default());
        assert!(warning.contains(issue), "{warning}");
    };
    fs::create_dir_all(&file).unwrap();
    warned("is not a file");
    fs::remove_dir(&file).unwrap();
    write(config.path(), " ".repeat(MAX_BYTES as usize + 1));
    warned("is too large");
    write(config.path(), "{}");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    warned("cannot be read");
}

#[test]
fn a_warning_holds_no_control_codes_from_the_user() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("a\x1b[2J\n\u{9b}b\u{202e}");
    let evil = "\\u001b]0;x\\u0007\\u009b\\u202e\\n".repeat(20);
    for text in [
        format!(r#"{{"{evil}": "x"}}"#),
        format!(r#"{{"error": "{evil}"}}"#),
        "\x1b[2J".to_owned(),
    ] {
        write(&config, text);
        let vars = [("XDG_CONFIG_HOME", config.as_path())];
        let warning = Theme::at_startup(MONITOR, env(&vars)).1.unwrap();
        let unsafe_char = |c: char| c.is_control() || c == '\u{202e}';
        assert!(!warning.contains(unsafe_char), "{warning:?}");
        assert!(warning.len() < 400, "{warning}");
    }
}

#[test]
fn a_line_log_and_json_look_at_nothing() {
    for presentation in [Presentation::Plain, Presentation::Json] {
        let looked = |name: &str| -> Option<OsString> { panic!("looked at {name}") };
        let chosen = Theme::at_startup(presentation, looked);
        assert_eq!(chosen, (Theme::default(), None));
    }
}

fn palette(theme: Theme, vars: &[(&str, &str)]) -> Palette {
    Palette::new(theme, |name| {
        let found = vars.iter().find(|(var, _)| *var == name);
        found.map(|(_, value)| value.into())
    })
}

#[test]
fn colors_are_as_the_terminal_can_show_them() {
    let painted = |vars: &[(&str, &str)]| {
        let palette = palette(Theme::default(), vars);
        ROLES.map(|(role, _)| palette.paint(role, "x"))
    };
    let wrapped = |codes: [&str; 4]| codes.map(|code| format!("\x1b[{code}mx\x1b[39m"));

    let true_color = wrapped([
        "38;2;118;184;255",
        "38;2;192;181;255",
        "38;2;255;145;201",
        "38;2;96;229;185",
    ]);
    for vars in [
        &[("COLORTERM", "truecolor"), ("TERM", "xterm")][..],
        &[("COLORTERM", "24bit")],
        &[("TERM", "xterm-direct")],
    ] {
        assert_eq!(painted(vars), true_color, "{vars:?}");
    }
    let indexed = wrapped(["38;5;111", "38;5;147", "38;5;212", "38;5;79"]);
    assert_eq!(painted(&[("TERM", "xterm-256color")]), indexed);
    let basic = wrapped(["34", "34", "35", "36"]);
    assert_eq!(painted(&[("TERM", "xterm")]), basic);
    assert_eq!(painted(&[]), basic);
    let none = [("NO_COLOR", "1"), ("COLORTERM", "truecolor")];
    assert_eq!(painted(&none), ["x"; 4]);
    let empty = [("NO_COLOR", ""), ("TERM", "xterm")];
    assert_eq!(painted(&empty), basic);
}

#[test]
fn grays_stay_gray_and_the_ends_stay_the_ends() {
    let both = |rgb| (nearest_256(rgb), nearest_16(rgb));
    assert_eq!(both(Rgb(0, 0, 0)), (16, 30));
    assert_eq!(both(Rgb(255, 255, 255)), (231, 97));
    assert_eq!(both(Rgb(128, 128, 128)), (244, 90));
    assert_eq!(both(Rgb(200, 200, 200)), (251, 37));
    assert_eq!(both(Rgb(255, 0, 0)), (196, 31));
    assert_eq!(both(Rgb(255, 255, 0)), (226, 33));
    assert_eq!(both(Rgb(0, 255, 0)), (46, 32));
    // Nearer to red from the other side of the circle.
    assert_eq!(nearest_16(Rgb(255, 0, 40)), 31);
}
