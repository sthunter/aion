//! Finding the line of a problem in SuperCollider code.
//!
//! A line ends with `\n`, `\r\n` or `\r`, as in most editors. `sclang` counts
//! `\r\n` as two line ends.

/// `source` with every line end written as `\n`.
fn with_plain_line_ends(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

/// The line that `sclang` means by its own line number `counted`.
fn line_from_sclang(source: &str, counted: u32) -> u32 {
    let is_end = |c: char| c == '\r' || c == '\n';
    let start = source
        .match_indices(is_end)
        .nth((counted as usize).saturating_sub(2))
        .filter(|_| counted > 1)
        .map_or(0, |(index, _)| index + 1);
    let before = &source[..start];
    // Between `\r` and `\n` is still the line that they end.
    let split = before.ends_with('\r') && source[start..].starts_with('\n');
    let ends = with_plain_line_ends(before).matches('\n').count() - usize::from(split);
    ends as u32 + 1
}

/// The message and line that `sclang` posted about a file that does not parse:
///
/// ```text
/// ERROR: Variable 'x' not defined.
///   in interpreted text
///   line 2 char 18:
/// ```
pub(super) fn syntax_error(posted: &str, source: &str) -> (String, Option<u32>) {
    let lines: Vec<_> = posted.lines().collect();
    let found = lines.windows(3).find_map(|window| {
        let message = window[0].strip_prefix("ERROR: ")?;
        let rest = window[2].trim().strip_prefix("line ")?;
        let (line, rest) = rest.split_once(" char ")?;
        let column = rest.trim_end_matches(':').parse::<usize>().ok()?;
        Some((message, line.parse::<u32>().ok()?, column))
    });
    let Some((message, line, column)) = found else {
        let first = lines.iter().find_map(|line| line.strip_prefix("ERROR: "));
        return (first.unwrap_or("the file does not parse").to_owned(), None);
    };
    let line = line_from_sclang(source, line);
    // The one message that leaves out what it is about.
    let class = (message == "Class not defined.")
        .then(|| word_ending_at(&with_plain_line_ends(source), line, column))
        .flatten();
    let message = match class {
        Some(class) => format!("Class {class} not defined."),
        None => message.to_owned(),
    };
    (message, Some(line))
}

/// The word in `line` that ends before the 0-based byte `column`.
fn word_ending_at(source: &str, line: u32, column: usize) -> Option<String> {
    let before = source.lines().nth(line as usize - 1)?.get(..column)?;
    let start = before
        .rfind(|c: char| !is_word(c))
        .map_or(0, |index| index + 1);
    Some(before[start..].to_owned()).filter(|word| !word.is_empty())
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The line of `word` if the code holds it exactly once, leaving out comments,
/// strings and symbols.
pub(super) fn only_line_of(source: &str, word: &str) -> Option<u32> {
    let code = code_only(&with_plain_line_ends(source));
    let mut found = None;
    for (index, line) in code.lines().enumerate() {
        for _ in line.split(|c| !is_word(c)).filter(|w| *w == word) {
            if found.replace(index as u32 + 1).is_some() {
                return None;
            }
        }
    }
    found
}

/// `source`, which has plain line ends, with comments, strings, symbols and character literals blanked out.
fn code_only(source: &str) -> String {
    let mut code = String::with_capacity(source.len());
    let mut characters = source.chars().peekable();
    // Keeps the line breaks of whatever is left out.
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    while let Some(c) = characters.next() {
        match (c, characters.peek()) {
            ('/', Some('/')) => while characters.next_if(|c| *c != '\n').is_some() {},
            ('/', Some('*')) => {
                characters.next();
                // Comments nest.
                let mut depth = 1;
                while depth > 0
                    && let Some(c) = characters.next()
                {
                    code.push(blank(c));
                    if c == '*' && characters.next_if_eq(&'/').is_some() {
                        depth -= 1;
                    } else if c == '/' && characters.next_if_eq(&'*').is_some() {
                        depth += 1;
                    }
                }
            }
            ('"' | '\'', _) => {
                code.push(' ');
                while let Some(inner) = characters.next().filter(|inner| *inner != c) {
                    code.push(blank(inner));
                    if inner == '\\'
                        && let Some(escaped) = characters.next()
                    {
                        code.push(blank(escaped));
                    }
                }
            }
            ('$', Some(_)) => {
                let literal = characters.next();
                if literal == Some('\\') {
                    characters.next();
                }
                code.push(' ');
                code.extend(literal.map(blank));
            }
            ('\\', _) => {
                code.push(' ');
                while characters.next_if(|c| is_word(*c)).is_some() {}
            }
            _ => code.push(c),
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_found_only_in_code() {
        let source = "// SynthDef\n/* SynthDef /* \n */ SynthDef */\n\"SynthDef \\\" SynthDef\n\"; \
                      $\" ; 'SynthDef'; \\SynthDef;\nMySynthDef; SynthDef(\\a)";
        assert_eq!(only_line_of(source, "SynthDef"), Some(6));
        assert_eq!(only_line_of("a\na", "a"), None);
        assert_eq!(only_line_of("a", "b"), None);
    }

    #[test]
    fn lines_do_not_depend_on_how_they_end() {
        // Each end that `sclang` counts, with the line it closes.
        let mixed = "1\r\n2\n3\r4\r\n\r\n6";
        let lines = [1, 1, 2, 3, 4, 4, 5, 5, 6];
        for (index, line) in lines.into_iter().enumerate() {
            let counted = index as u32 + 1;
            assert_eq!(line_from_sclang(mixed, counted), line, "{counted}");
        }
        for source in ["\n// a\na", "\r\n// a\r\na", "\r// a\ra"] {
            assert_eq!(only_line_of(source, "a"), Some(3), "{source:?}");
        }
    }

    #[test]
    fn unexpected_text_still_gives_a_message() {
        let (message, line) = syntax_error("ERROR: something else\n", "");
        assert_eq!((message.as_str(), line), ("something else", None));
        let (message, line) = syntax_error("", "");
        assert_eq!((message.as_str(), line), ("the file does not parse", None));
    }
}
