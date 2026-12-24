//! Finds the pieces of SQL text that matter for splitting, highlighting, and
//! checks. It never fails: text cut short gives an unfinished token.

use std::ops::Range;

/// How a database reads its SQL. New databases describe themselves here
/// instead of bringing their own lexer.
#[derive(Debug, Clone, Copy)]
pub struct LexRules {
    /// `/* a /* b */ c */` is one comment.
    pub nested_comments: bool,
    /// `# comment`
    pub hash_comments: bool,
    /// `$tag$ text $tag$`
    pub dollar_quotes: bool,
    /// `E'it\'s'`
    pub escape_strings: bool,
    /// `'it\'s'`
    pub backslash_in_strings: bool,
    /// `"text"` is a string instead of a name.
    pub double_quoted_strings: bool,
    /// `` `name` ``
    pub backtick_identifiers: bool,
    /// `[name]`
    pub bracket_identifiers: bool,
    /// The body of a routine may be `begin … end` with semicolons inside.
    pub routine_bodies: bool,
    /// The parts that only MySQL and its relatives have, such as `@name`.
    ///
    /// `/*! code */` is run, so it is a [`TokenKind::Symbol`] and no comment.
    /// Two dashes only start a comment before white space, and only a line
    /// feed ends one.
    pub mysql: bool,
    /// The words that only SQLite has, such as `insert or ignore`.
    pub sqlite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Comment,
    Word,
    QuotedIdentifier,
    /// Any string literal, with its prefix and quotes.
    String,
    Number,
    /// `$1`
    Parameter,
    Semicolon,
    /// Any other single character, or a whole `/*! … */`.
    Symbol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub range: Range<usize>,
    /// False if the text ended inside the token.
    pub finished: bool,
}

/// The tokens of `sql`, without the white space between them.
pub fn tokens<'a>(sql: &'a str, rules: &'a LexRules) -> impl Iterator<Item = Token> + 'a {
    let mut lexer = Lexer {
        bytes: sql.as_bytes(),
        at: 0,
        rules,
    };
    std::iter::from_fn(move || lexer.next())
}

struct Lexer<'a> {
    bytes: &'a [u8],
    at: usize,
    rules: &'a LexRules,
}

fn is_space(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == 0x0b
}

fn starts_word(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn continues_word(byte: u8) -> bool {
    starts_word(byte) || byte.is_ascii_digit() || byte == b'$'
}

/// Tokens only ever end next to an ASCII byte or at the end of the text, so
/// every range falls on character boundaries.
impl Lexer<'_> {
    fn next(&mut self) -> Option<Token> {
        while self.peek(0).is_some_and(is_space) {
            self.at += 1;
        }
        let start = self.at;
        let (kind, finished) = self.scan(self.peek(0)?);
        Some(Token {
            kind,
            range: start..self.at,
            finished,
        })
    }

    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.at + ahead).copied()
    }

    fn scan(&mut self, first: u8) -> (TokenKind, bool) {
        let rules = self.rules;
        match (first, self.peek(1)) {
            (b'-', Some(b'-')) if self.dashes_comment() => {
                (TokenKind::Comment, self.line_comment())
            }
            (b'#', _) if rules.hash_comments => (TokenKind::Comment, self.line_comment()),
            (b'/', Some(b'*')) if rules.mysql && self.is_conditional() => {
                (TokenKind::Symbol, self.conditional())
            }
            (b'/', Some(b'*')) => (TokenKind::Comment, self.block_comment()),
            (b'\'', _) => (
                TokenKind::String,
                self.quoted(b'\'', rules.backslash_in_strings),
            ),
            (b'"', _) if rules.double_quoted_strings => (
                TokenKind::String,
                self.quoted(b'"', rules.backslash_in_strings),
            ),
            (b'"', _) => (TokenKind::QuotedIdentifier, self.quoted(b'"', false)),
            (b'`', _) if rules.backtick_identifiers => {
                (TokenKind::QuotedIdentifier, self.quoted(b'`', false))
            }
            (b'[', _) if rules.bracket_identifiers => {
                (TokenKind::QuotedIdentifier, self.quoted(b']', false))
            }
            (b'$', Some(b'0'..=b'9')) => {
                self.at += 1;
                self.skip_while(|b| b.is_ascii_digit());
                (TokenKind::Parameter, true)
            }
            (b'$', _) if rules.dollar_quotes => match self.dollar_tag() {
                Some(tag) => (TokenKind::String, self.dollar_quoted(tag)),
                None => self.symbol(),
            },
            (b'0'..=b'9', _) => self.number(),
            (b'.', Some(b'0'..=b'9')) => self.number(),
            (b';', _) => {
                self.at += 1;
                (TokenKind::Semicolon, true)
            }
            _ if starts_word(first) => self.word(),
            _ => self.symbol(),
        }
    }

    fn skip_while(&mut self, matches: impl Fn(u8) -> bool) {
        while self.peek(0).is_some_and(&matches) {
            self.at += 1;
        }
    }

    fn symbol(&mut self) -> (TokenKind, bool) {
        self.at += 1;
        (TokenKind::Symbol, true)
    }

    fn line_comment(&mut self) -> bool {
        let only_line_feed = self.rules.mysql;
        self.skip_while(|b| b != b'\n' && (only_line_feed || b != b'\r'));
        true
    }

    /// Whether two dashes here start a comment. In MySQL, `1--1` is 2.
    fn dashes_comment(&self) -> bool {
        !self.rules.mysql || self.peek(2).is_none_or(|b| b <= b' ' || b == 0x7f)
    }

    /// Whether the comment here is one whose content MySQL or MariaDB runs.
    fn is_conditional(&self) -> bool {
        matches!(
            (self.peek(2), self.peek(3)),
            (Some(b'!'), _) | (Some(b'M'), Some(b'!'))
        )
    }

    /// Reads `/*! … */`. What is inside is SQL, so its strings and comments can
    /// hold the closing characters.
    fn conditional(&mut self) -> bool {
        self.at += 3;
        while let Some(byte) = self.peek(0) {
            match (byte, self.peek(1)) {
                (b'*', Some(b'/')) => {
                    self.at += 2;
                    return true;
                }
                (b'\'' | b'"', _) => _ = self.quoted(byte, true),
                (b'`', _) => _ = self.quoted(byte, false),
                (b'/', Some(b'*')) => _ = self.block_comment(),
                (b'#', _) => _ = self.line_comment(),
                (b'-', Some(b'-')) if self.dashes_comment() => _ = self.line_comment(),
                _ => self.at += 1,
            }
        }
        false
    }

    fn block_comment(&mut self) -> bool {
        let mut depth = 0;
        while self.at < self.bytes.len() {
            match (self.peek(0), self.peek(1)) {
                (Some(b'/'), Some(b'*')) if depth == 0 || self.rules.nested_comments => {
                    depth += 1;
                    self.at += 2;
                }
                (Some(b'*'), Some(b'/')) => {
                    depth -= 1;
                    self.at += 2;
                    if depth == 0 {
                        return true;
                    }
                }
                _ => self.at += 1,
            }
        }
        false
    }

    /// Reads to the closing quote. A doubled quote stands for itself.
    fn quoted(&mut self, quote: u8, backslash: bool) -> bool {
        self.at += 1;
        while let Some(byte) = self.peek(0) {
            if byte == b'\\' && backslash {
                self.at = (self.at + 2).min(self.bytes.len());
            } else if byte != quote {
                self.at += 1;
            } else if self.peek(1) == Some(quote) {
                self.at += 2;
            } else {
                self.at += 1;
                return true;
            }
        }
        false
    }

    /// `E'…'`, which goes on after a line break if another quote follows, with
    /// the same meaning of backslashes.
    fn escape_string(&mut self) -> bool {
        loop {
            if !self.quoted(b'\'', true) {
                return false;
            }
            let end = self.at;
            let mut line_break = false;
            loop {
                match self.peek(0) {
                    Some(byte) if is_space(byte) => {
                        line_break |= byte == b'\n' || byte == b'\r';
                        self.at += 1;
                    }
                    Some(b'-') if self.peek(1) == Some(b'-') => {
                        self.line_comment();
                    }
                    _ => break,
                }
            }
            if !(line_break && self.peek(0) == Some(b'\'')) {
                self.at = end;
                return true;
            }
        }
    }

    /// The length of a dollar quote's opening `$tag$`, if there is one here.
    fn dollar_tag(&self) -> Option<usize> {
        let tag = self.bytes[self.at + 1..]
            .iter()
            .take_while(|b| continues_word(**b) && **b != b'$')
            .count();
        (self.peek(tag + 1) == Some(b'$')).then_some(tag + 2)
    }

    fn dollar_quoted(&mut self, tag_len: usize) -> bool {
        let tag = &self.bytes[self.at..self.at + tag_len];
        self.at += tag_len;
        while self.at < self.bytes.len() {
            if self.bytes[self.at..].starts_with(tag) {
                self.at += tag_len;
                return true;
            }
            self.at += 1;
        }
        false
    }

    fn number(&mut self) -> (TokenKind, bool) {
        let start = self.at;
        self.skip_while(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
        let text = &self.bytes[start..self.at];
        // `1e-5` is one number, but `1e--5` ends in a comment.
        if matches!(text.last(), Some(b'e' | b'E'))
            && !matches!(text.get(1), Some(b'x' | b'X'))
            && matches!(self.peek(0), Some(b'+' | b'-'))
            && self.peek(1).is_some_and(|b| b.is_ascii_digit())
        {
            self.at += 1;
            self.skip_while(|b| b.is_ascii_digit() || b == b'_');
        }
        (TokenKind::Number, true)
    }

    fn word(&mut self) -> (TokenKind, bool) {
        let start = self.at;
        self.skip_while(continues_word);
        let word = &self.bytes[start..self.at];
        match (word, self.peek(0)) {
            ([b'e' | b'E'], Some(b'\'')) if self.rules.escape_strings => {
                (TokenKind::String, self.escape_string())
            }
            ([b'b' | b'B' | b'x' | b'X' | b'n' | b'N'], Some(b'\'')) => (
                TokenKind::String,
                self.quoted(b'\'', self.rules.backslash_in_strings),
            ),
            ([b'u' | b'U'], Some(b'&'))
                if self.rules.escape_strings && self.peek(1) == Some(b'\'') =>
            {
                self.at += 1;
                (TokenKind::String, self.quoted(b'\'', false))
            }
            ([b'u' | b'U'], Some(b'&'))
                if self.rules.escape_strings && self.peek(1) == Some(b'"') =>
            {
                self.at += 1;
                (TokenKind::QuotedIdentifier, self.quoted(b'"', false))
            }
            _ => (TokenKind::Word, true),
        }
    }
}
