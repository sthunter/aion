//! The JSON shapes that scripts and agents rely on.

use aion_engine::diagnostic::Diagnostic;
use aion_engine::report::{Envelope, Error};
use serde_json::{Value, json};

fn parse(line: &str) -> Value {
    assert!(!line.contains('\n'), "{line}");
    serde_json::from_str(line).unwrap()
}

#[test]
fn diagnostic_always_has_all_four_keys() {
    let located = Diagnostic::error("bad")
        .in_file("engines/kick.scd")
        .at_line(3);
    assert_eq!(
        serde_json::to_value(&located).unwrap(),
        json!({"file": "engines/kick.scd", "line": 3, "message": "bad", "severity": "error"})
    );
    assert_eq!(located.to_string(), "engines/kick.scd:3: error: bad");

    let bare = Diagnostic::warning("odd");
    assert_eq!(
        serde_json::to_value(&bare).unwrap(),
        json!({"file": null, "line": null, "message": "odd", "severity": "warning"})
    );
    assert_eq!(bare.to_string(), "warning: odd");
}

#[test]
fn success_envelope() {
    let envelope = Envelope::success(json!({"n": 1}), vec![Diagnostic::warning("odd")]);
    assert_eq!(
        parse(&envelope.to_json()),
        json!({
            "ok": true,
            "result": {"n": 1},
            "diagnostics": [
                {"file": null, "line": null, "message": "odd", "severity": "warning"}
            ]
        })
    );
}

#[test]
fn error_envelope() {
    let error = Error::new("config_invalid", "two\nlines")
        .with_diagnostic(Diagnostic::error("bad").in_file("aion.json").at_line(2));
    assert_eq!(
        parse(&Envelope::<()>::failure(error).to_json()),
        json!({
            "ok": false,
            "error": {"code": "config_invalid", "message": "two\nlines"},
            "diagnostics": [
                {"file": "aion.json", "line": 2, "message": "bad", "severity": "error"}
            ]
        })
    );
}
