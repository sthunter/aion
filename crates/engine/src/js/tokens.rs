//! Splits JavaScript into just enough tokens to find statements and calls
//! without being fooled by comments, strings or nested code.
//!
//! It only runs on text that the engine has parsed, or to improve the line of
//! an error, so it accepts anything and does not report problems itself.

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Kind {
    /// An identifier, keyword or number.
    Word,
    /// A string without its quotes. Template and regular expression literals
    /// are [`Kind::Literal`].
    String,
    Literal,
    /// One character.
    Punctuation,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Token<'a> {
    pub kind: Kind,
    pub text: &'a str,
    /// Byte offset of the token, counting an opening quote.
    pub start: usize,
    /// 1-based.
    pub line: u32,
    /// How many brackets are open around it. A bracket counts as outside the
    /// pair it belongs to.
    pub depth: usize,
}

impl Token<'_> {
    pub fn is(&self, text: &str) -> bool {
        matches!(self.kind, Kind::Word | Kind::Punctuation) && self.text == text
    }

    /// Whether a value can end with this token. If so, a following `/` divides
    /// and a following `(` calls.
    pub fn ends_value(&self) -> bool {
        match self.kind {
            Kind::Word => !matches!(
                self.text,
                "await"
                    | "case"
                    | "catch"
                    | "delete"
                    | "do"
                    | "else"
                    | "for"
                    | "if"
                    | "in"
                    | "instanceof"
                    | "new"
                    | "of"
                    | "return"
                    | "switch"
                    | "throw"
                    | "typeof"
                    | "void"
                    | "while"
                    | "with"
                    | "yield"
            ),
            Kind::String | Kind::Literal => true,
            Kind::Punctuation => matches!(self.text, ")" | "]" | "}"),
        }
    }
}

pub(super) fn tokens(source: &str) -> Vec<Token<'_>> {
    let mut lexer = Lexer {
        source,
        at: 0,
        line: 1,
        depth: 0,
        templates: Vec::new(),
        tokens: Vec::new(),
    };
    lexer.run();
    lexer.tokens
}

struct Lexer<'a> {
    source: &'a str,
    at: usize,
    line: u32,
    depth: usize,
    /// The depth outside each `${` that is still open.
    templates: Vec<usize>,
    tokens: Vec<Token<'a>>,
}

impl<'a> Lexer<'a> {
    fn run(&mut self) {
        if self.source.starts_with("#!") {
            self.skip_past("\n");
        }
        while let Some(next) = self.source[self.at..].chars().next() {
            let rest = &self.source[self.at..];
            let start = self.at;
            let line = self.line;
            if rest.starts_with("//") {
                self.at += rest.find('\n').unwrap_or(rest.len());
            } else if rest.starts_with("/*") {
                self.at += 2;
                self.skip_past("*/");
            } else if is_word(next) {
                let length = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
                self.at += length;
                self.push(Kind::Word, &rest[..length], start, line);
            } else if matches!(next, '"' | '\'') {
                let length = self.skip_literal(next);
                self.push(Kind::String, &rest[1..length], start, line);
            } else if next == '`' {
                self.at += 1;
                self.template(start, line);
            } else if next == '/' && !self.tokens.last().is_some_and(Token::ends_value) {
                self.skip_literal('/');
                self.push(Kind::Literal, "", start, line);
            } else if next.is_whitespace() {
                self.skip_to(self.at + next.len_utf8());
            } else {
                self.at += next.len_utf8();
                self.punctuation(next, &rest[..next.len_utf8()], start);
            }
        }
    }

    fn punctuation(&mut self, character: char, text: &'a str, start: usize) {
        if matches!(character, ')' | ']' | '}') {
            self.depth = self.depth.saturating_sub(1);
        }
        self.push(Kind::Punctuation, text, start, self.line);
        if matches!(character, '(' | '[' | '{') {
            self.depth += 1;
        }
        if character == '}' && self.templates.last() == Some(&self.depth) {
            self.templates.pop();
            self.template(start, self.line);
        }
    }

    /// Reads template text up to its end or the next `${`.
    fn template(&mut self, start: usize, line: u32) {
        let bytes = self.source.as_bytes();
        let mut end = self.at;
        while end < bytes.len() {
            match bytes[end] {
                b'\\' => end += 1,
                b'`' => {
                    self.skip_to(end + 1);
                    self.push(Kind::Literal, "", start, line);
                    return;
                }
                b'$' if bytes.get(end + 1) == Some(&b'{') => {
                    self.skip_to(end + 2);
                    self.templates.push(self.depth);
                    self.push(Kind::Punctuation, "{", end + 1, self.line);
                    self.depth += 1;
                    return;
                }
                _ => {}
            }
            end += 1;
        }
        self.skip_to(bytes.len());
    }

    /// Skips a string or regular expression, which cannot span lines unless
    /// the line break is escaped. Returns the offset of the closing quote.
    fn skip_literal(&mut self, quote: char) -> usize {
        let rest = &self.source[self.at..];
        let mut escaped = false;
        let mut in_class = false;
        let mut length = rest.len();
        let mut closed = false;
        for (offset, character) in rest.char_indices().skip(1) {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '\n' || (character == quote && !in_class) {
                length = offset;
                closed = character == quote;
                break;
            } else if quote == '/' {
                in_class = character == '[' || (in_class && character != ']');
            }
        }
        self.skip_to(self.at + length + usize::from(closed));
        length
    }

    fn skip_past(&mut self, end: &str) {
        let rest = &self.source[self.at..];
        let length = rest.find(end).map_or(rest.len(), |found| found + end.len());
        self.skip_to(self.at + length);
    }

    /// Moves to `at`, which must be a character boundary, counting lines.
    fn skip_to(&mut self, at: usize) {
        let skipped = &self.source[self.at..at];
        self.line += skipped.matches('\n').count() as u32;
        self.at = at;
    }

    fn push(&mut self, kind: Kind, text: &'a str, start: usize, line: u32) {
        self.tokens.push(Token {
            kind,
            text,
            start,
            line,
            depth: self.depth,
        });
    }
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(source: &str) -> Vec<(&str, u32, usize)> {
        tokens(source)
            .iter()
            .filter(|token| token.kind == Kind::Word)
            .map(|token| (token.text, token.line, token.depth))
            .collect()
    }

    #[test]
    fn comments_strings_and_regular_expressions_hold_no_words() {
        let source = "a // b\n/* c\n */ d 'e // \\' f' \"g\" = /h[/'] i/.j";
        assert_eq!(words(source), [("a", 1, 0), ("d", 3, 0), ("j", 3, 0)]);
        assert_eq!(words("a / b / c").len(), 3);
        assert_eq!(words("f(1) / b / c").len(), 4);
    }

    #[test]
    fn code_inside_templates_is_read() {
        let source = "`a ${b({ c: `${d}\n` })} e\n${f} \\` ${`g`} h` + i";
        assert_eq!(
            words(source),
            [
                ("b", 1, 1),
                ("c", 1, 3),
                ("d", 1, 4),
                ("f", 3, 1),
                ("i", 3, 0)
            ]
        );
    }

    #[test]
    fn broken_code_does_not_panic() {
        for source in [
            "'é", "`é${", "}})", "/é", "/*", "\"\\", "`\\", "#!é", "`\\é`", "'\\\né",
        ] {
            tokens(source);
        }
    }
}
