//! Finding the file and line that an error belongs to.
//!
//! Most errors carry a stack. The rest are found by looking through the source
//! text, which only recognizes statements that start on their own line.

use std::collections::BTreeMap;

/// The text of every loaded file, by module name.
pub(super) type Sources = BTreeMap<String, String>;

/// A file and, if known, the line in it.
pub(super) type Location = (String, Option<u32>);

/// A stack line that [`first_frame`] reads back. Line 0 means unknown.
pub(super) fn frame(file: &str, line: Option<u32>) -> String {
    format!("    at {file}:{}:1\n", line.unwrap_or(0))
}

/// The innermost frame of `stack` that is in a library file, skipping the
/// engine's own functions and `api.js`.
pub(super) fn first_frame(stack: &str, sources: &Sources) -> Option<Location> {
    stack.lines().find_map(|frame| {
        // `at name (file:line:column)` or `at file:line:column`.
        let frame = frame.trim().strip_prefix("at ")?;
        let frame = frame.strip_suffix(')').unwrap_or(frame);
        let (rest, _column) = frame.rsplit_once(':')?;
        let (rest, line) = rest.rsplit_once(':')?;
        let line: u32 = line.parse().ok()?;
        // File names may hold spaces and parentheses, so compare with the
        // names that exist.
        let file = sources.keys().find(|name| {
            rest.strip_suffix(name.as_str())
                .is_some_and(|before| before.is_empty() || before.ends_with(" ("))
        })?;
        Some((file.clone(), (line > 0).then_some(line)))
    })
}

/// The line where the call to `function` starts that the engine placed on
/// `line`. The engine records no position for the call itself, so for a call
/// written over several lines `line` is that of one of its arguments.
pub(super) fn call_line(source: &str, line: u32, function: &str) -> Option<u32> {
    let calls = |text: &str| {
        text.match_indices(function).any(|(start, _)| {
            words(&text[start..]).next() == Some(function)
                && words(&text[..start + function.len()]).next_back() == Some(function)
                && text[start + function.len()..].trim_start().starts_with('(')
        })
    };
    let before: Vec<_> = source.lines().take(line as usize).collect();
    before.iter().rposition(|text| calls(text)).map(line_number)
}

/// The line that declares the export `name`, or else the one that exports it.
pub(super) fn export_line(source: &str, name: &str) -> Option<u32> {
    let declares = |line: &str| {
        let mut words = words(line).skip_while(|word| *word == "export");
        matches!(words.next(), Some("const" | "let" | "var")) && words.next() == Some(name)
    };
    let exports = |line: &str| {
        let mut words = words(line);
        words.next() == Some("export") && words.any(|word| word == name)
    };
    source
        .lines()
        .position(declares)
        .or_else(|| source.lines().position(exports))
        .map(line_number)
}

/// The line holding the path of the import of `specifier`.
pub(super) fn import_line(source: &str, specifier: &str) -> Option<u32> {
    imports(source)
        .find(|import| import.specifier == specifier)
        .map(|import| line_number(import.line + newlines(import.clause)))
}

/// Locates an import of a name that the other file does not export, from the
/// engine's message about it. `resolve` maps an importing file and a specifier
/// to a module name.
pub(super) fn missing_export(
    message: &str,
    sources: &Sources,
    resolve: impl Fn(&str, &str) -> Option<String>,
) -> Option<Location> {
    let rest = message.strip_prefix("Could not find export '")?;
    let (export, rest) = rest.split_once("' in module '")?;
    let module = rest.strip_suffix('\'')?;
    sources.iter().find_map(|(file, source)| {
        imports(source).find_map(|import| {
            let offset = import
                .clause
                .split('\n')
                .position(|line| words(line).any(|word| word == export))?;
            (resolve(file, import.specifier).as_deref() == Some(module))
                .then(|| (file.clone(), Some(line_number(import.line + offset))))
        })
    })
}

struct Import<'a> {
    /// 0-based line of the statement's first word.
    line: usize,
    /// Everything before the quoted path.
    clause: &'a str,
    specifier: &'a str,
}

/// The static `import` and `export ... from` statements in `source`.
fn imports(source: &str) -> impl Iterator<Item = Import<'_>> {
    let mut start = 0;
    source
        .split_inclusive('\n')
        .enumerate()
        .filter_map(move |(line, text)| {
            let statement = &source[start..];
            start += text.len();
            if !matches!(words(text).next(), Some("import" | "export")) {
                return None;
            }
            let quote = statement.find(['"', '\''])?;
            let (clause, quoted) = statement.split_at(quote);
            if !matches!(words(clause).last(), Some("import" | "from")) || clause.contains(';') {
                return None;
            }
            let end = quoted[1..].find(&quoted[..1])?;
            Some(Import {
                line,
                clause,
                specifier: &quoted[1..=end],
            })
        })
}

/// The identifiers and keywords in `text`. A comment marker counts as a word,
/// so that a commented-out line does not start with a keyword.
fn words(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '/' | '*')))
        .filter(|word| !word.is_empty())
}

fn newlines(text: &str) -> usize {
    text.matches('\n').count()
}

fn line_number(index: usize) -> u32 {
    u32::try_from(index + 1).unwrap_or(u32::MAX)
}
