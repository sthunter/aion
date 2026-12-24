//! Finding the line of a problem in SuperCollider code.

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
    // The one message that leaves out what it is about.
    let class = (message == "Class not defined.")
        .then(|| word_ending_at(source, line, column))
        .flatten();
    let message = match class {
        Some(class) => format!("Class {class} not defined."),
        None => message.to_owned(),
    };
    (message, Some(line))
}

/// The word in `line` that ends before the 0-based byte `column`.
fn word_ending_at(source: &str, line: u32, column: usize) -> Option<&str> {
    let before = source.lines().nth(line as usize - 1)?.get(..column)?;
    let start = before
        .rfind(|c: char| !is_word(c))
        .map_or(0, |index| index + 1);
    Some(&before[start..]).filter(|word| !word.is_empty())
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The line of `word` if the code holds it exactly once, leaving out comments,
/// strings and symbols.
pub(super) fn only_line_of(source: &str, word: &str) -> Option<u32> {
    let code = code_only(source);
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

/// `source` with comments, strings, symbols and character literals blanked out.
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
    fn unexpected_text_still_gives_a_message() {
        let (message, line) = syntax_error("ERROR: something else\n", "");
        assert_eq!((message.as_str(), line), ("something else", None));
        let (message, line) = syntax_error("", "");
        assert_eq!((message.as_str(), line), ("the file does not parse", None));
    }
}
