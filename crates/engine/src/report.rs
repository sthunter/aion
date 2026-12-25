//! The JSON envelope printed by every command under `--json`.
//!
//! ```json
//! {"ok": true,  "result": {}, "diagnostics": []}
//! {"ok": false, "error": {"code": "...", "message": "..."}, "diagnostics": []}
//! ```
//!
//! A command that did part of its work fails with a `result` as well.

use serde::Serialize;

use crate::diagnostic::Diagnostic;

/// A failed operation. `code` is stable and meant for programs; `message` is
/// meant for people and says what to do next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    /// Reported next to the error in the envelope, not inside it.
    #[serde(skip)]
    pub diagnostics: Vec<Diagnostic>,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            diagnostics: Vec::new(),
        }
    }

    pub fn with_diagnostic(mut self, diagnostic: Diagnostic) -> Self {
        self.diagnostics.push(diagnostic);
        self
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Envelope<T> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
    pub diagnostics: Vec<Diagnostic>,
}

impl<T: Serialize> Envelope<T> {
    pub fn success(result: T, diagnostics: Vec<Diagnostic>) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
            diagnostics,
        }
    }

    pub fn failure(mut error: Error) -> Self {
        let diagnostics = std::mem::take(&mut error.diagnostics);
        Self {
            ok: false,
            result: None,
            error: Some(error),
            diagnostics,
        }
    }

    /// A failure that still got something done.
    pub fn partial(result: T, error: Error) -> Self {
        Self {
            result: Some(result),
            ..Self::failure(error)
        }
    }

    /// The envelope as a single line of JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|e| {
            let error = Error::new("internal", format!("could not encode the result: {e}"));
            // Strings only, so encoding this one cannot fail.
            serde_json::json!({"ok": false, "error": error, "diagnostics": []}).to_string()
        })
    }
}
