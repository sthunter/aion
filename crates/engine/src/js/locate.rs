//! Finding the file and line that an error belongs to.
//!
//! Most errors carry a stack. Some errors have none, and for a call written
//! over several lines the engine gives the position of an argument, so the
//! rest is found by looking through the source.

use std::collections::BTreeMap;

use super::tokens::{Kind, Token, tokens};

/// The text of every loaded file, by module name.
pub(super) type Sources = BTreeMap<String, String>;

/// A file and, if known, the line in it.
pub(super) type Location = (String, Option<u32>);

/// A place in a library file, taken from an error's stack.
#[derive(Debug, PartialEq)]
pub(super) struct Frame {
    pub file: String,
    /// `None` if the stack came from [`stack`] without a line.
    pub line: Option<u32>,
    /// In bytes, as the engine counts them.
    pub column: usize,
    /// The functions called from there, innermost first, as the engine
    /// describes them.
    pub callees: Vec<String>,
}

/// A stack that [`innermost_frame`] reads back. Line 0 means unknown.
pub(super) fn stack(file: &str, line: Option<u32>) -> String {
    format!("    at {file}:{}:1\n", line.unwrap_or(0))
}

/// The innermost frame of `stack` that is in a library file, skipping the
/// engine's own functions and `api.js`.
pub(super) fn innermost_frame(stack: &str, sources: &Sources) -> Option<Frame> {
    let mut callees = Vec::new();
    for frame in stack.lines() {
        if let Some((file, line, column)) = parse_frame(frame, sources) {
            return Some(Frame {
                file: file.to_owned(),
                line: (line > 0).then_some(line),
                column,
                callees,
            });
        }
        callees.push(frame.to_owned());
    }
    None
}

/// Reads `at name (file:line:column)` or `at file:line:column`.
fn parse_frame<'a>(frame: &str, sources: &'a Sources) -> Option<(&'a str, u32, usize)> {
    let frame = frame.trim().strip_prefix("at ")?;
    let frame = frame.strip_suffix(')').unwrap_or(frame);
    let (rest, column) = frame.rsplit_once(':')?;
    let (rest, line) = rest.rsplit_once(':')?;
    // File names may hold spaces and parentheses, so compare with the names
    // that exist.
    let file = sources.keys().find(|name| {
        rest.strip_suffix(name.as_str())
            .is_some_and(|before| before.is_empty() || before.ends_with(" ("))
    })?;
    Some((file, line.parse().ok()?, column.parse().ok()?))
}

/// The line of the called function's name, given the position that the engine
/// reports for the call. That is either in the expression before the
/// parentheses or, if arguments need evaluating, between them. Among the calls
/// that span the position, this picks the innermost one to `function`. Without
/// one, the function has another name there, and this picks the innermost call.
pub(super) fn call_line(
    source: &str,
    line: u32,
    column: usize,
    function: Option<&str>,
) -> Option<u32> {
    let lines_before = line as usize - 1;
    let line_start: usize = source
        .split_inclusive('\n')
        .take(lines_before)
        .map(str::len)
        .sum();
    // The engine counts columns from 1, except on the first line.
    let position = line_start + column - usize::from(line > 1 && column > 0);

    let tokens = tokens(source);
    let pairs = bracket_pairs(&tokens);
    let mut spanning: Vec<(usize, &Token)> = (1..tokens.len())
        .filter(|open| tokens[*open].is("("))
        .filter_map(|open| {
            let name = match &tokens[..open] {
                [.., question, dot] if question.is("?") && dot.is(".") => open.checked_sub(3)?,
                _ => open - 1,
            };
            let end = pairs[open].map_or(source.len(), |close| tokens[close].start);
            let start = tokens[expression_start(&tokens, &pairs, name)].start;
            (tokens[name].ends_value() && (start..=end).contains(&position))
                .then(|| (end, &tokens[name]))
        })
        .collect();
    // Of two calls around the same position, the inner one ends first.
    spanning.sort_by_key(|(end, _)| *end);
    spanning
        .iter()
        .find(|(_, name)| function.is_some_and(|function| name.is(function)))
        .or(spanning.first())
        .map(|(_, name)| name.line)
}

/// For each bracket, the index of the one it pairs with.
fn bracket_pairs(tokens: &[Token]) -> Vec<Option<usize>> {
    let mut pairs = vec![None; tokens.len()];
    let mut open = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if ["(", "[", "{"].iter().any(|bracket| token.is(bracket)) {
            open.push(index);
        } else if [")", "]", "}"].iter().any(|bracket| token.is(bracket))
            && let Some(start) = open.pop()
        {
            pairs[start] = Some(index);
            pairs[index] = Some(start);
        }
    }
    pairs
}

/// The first token of an expression such as `a.b[c](d).e`, given its last.
fn expression_start(tokens: &[Token], pairs: &[Option<usize>], last: usize) -> usize {
    let mut start = last;
    loop {
        let bracket = pairs[start].filter(|open| *open < start);
        start = bracket.unwrap_or(start);
        start = match &tokens[..start] {
            [.., question, dot] if question.is("?") && dot.is(".") && start > 2 => start - 3,
            [.., dot] if dot.is(".") && start > 1 => start - 2,
            [.., before] if bracket.is_some() && before.ends_value() => start - 1,
            _ => return start,
        };
    }
}

/// The line that declares the export `name`, or else the one that exports it.
pub(super) fn export_line(source: &str, name: &str) -> Option<u32> {
    let mut tokens = tokens(source);
    // What is left of a list is `{`, its names and `}`.
    tokens.retain(|token| token.depth == 0 || (token.depth == 1 && token.kind != Kind::Literal));

    let mut star = Vec::new();
    for (index, export) in tokens.iter().enumerate() {
        if export.depth > 0 || !export.is("export") {
            continue;
        }
        let Some(next) = tokens.get(index + 1) else {
            break;
        };
        if next.is("default") && name == "default" {
            return Some(export.line);
        } else if next.is("*") {
            star.push(export.line);
        } else if next.is("{") {
            let list: Vec<_> = tokens[index + 2..]
                .iter()
                .take_while(|token| token.depth == 1)
                .collect();
            for entry in list.split(|token| token.is(",")) {
                let (Some(local), Some(exported)) = (entry.first(), entry.last()) else {
                    continue;
                };
                if exported.text == name {
                    let from_other_file = tokens
                        .get(index + 2 + list.len() + 1)
                        .is_some_and(|token| token.is("from"));
                    let declared = declaration_line(&tokens, local.text);
                    return declared
                        .filter(|_| !from_other_file)
                        .or(Some(exported.line));
                }
            }
        }
    }
    declaration_line(&tokens, name).or(match star[..] {
        [line] => Some(line),
        _ => None,
    })
}

/// The line of the top-level variable `name`. `tokens` are those at depth 0
/// and 1.
fn declaration_line(tokens: &[Token], name: &str) -> Option<u32> {
    let is_keyword =
        |token: &Token| token.depth == 0 && ["const", "let", "var"].iter().any(|k| token.is(k));
    let destructured = tokens.windows(2).enumerate().find_map(|(index, window)| {
        let opens = window[1].is("{") || window[1].is("[");
        tokens[index + 2..]
            .iter()
            .take_while(|token| token.depth == 1)
            .find(|token| token.is(name))
            .filter(|_| is_keyword(&window[0]) && opens)
    });
    let top_level: Vec<_> = tokens.iter().filter(|token| token.depth == 0).collect();
    top_level
        .windows(3)
        .find(|window| {
            window[1].is(name)
                && (is_keyword(window[0]) || (window[0].is(",") && window[2].is("=")))
        })
        .map(|window| window[1].line)
        .or(destructured.map(|token| token.line))
}

/// The line holding the path of the import of `specifier`.
pub(super) fn import_line(source: &str, specifier: &str) -> Option<u32> {
    let tokens = tokens(source);
    imports(&tokens)
        .find(|import| import.specifier.text == specifier)
        .map(|import| import.specifier.line)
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
        let tokens = tokens(source);
        imports(&tokens).find_map(|import| {
            let name = import.clause.iter().find(|token| token.is(export))?;
            (resolve(file, import.specifier.text).as_deref() == Some(module))
                .then(|| (file.clone(), Some(name.line)))
        })
    })
}

struct Import<'a> {
    /// Everything between the first keyword and the path.
    clause: &'a [Token<'a>],
    specifier: Token<'a>,
}

/// The static `import` and `export ... from` statements.
fn imports<'a>(tokens: &'a [Token<'a>]) -> impl Iterator<Item = Import<'a>> {
    let starts = |token: &Token| token.depth == 0 && (token.is("import") || token.is("export"));
    tokens
        .iter()
        .enumerate()
        .filter(move |(_, token)| starts(token))
        .filter_map(move |(index, _)| {
            let statement = &tokens[index + 1..];
            let path = statement
                .iter()
                .position(|token| token.depth == 0 && token.kind == Kind::String)?;
            let clause = &statement[..path];
            let is_import = match clause {
                [] => tokens[index].is("import"),
                [.., last] => last.is("from") && !clause.iter().any(|t| starts(t) || t.is(";")),
            };
            is_import.then_some(Import {
                clause,
                specifier: statement[path],
            })
        })
}
