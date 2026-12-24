//! Finds the statements and variables in the code of a PL/pgSQL routine.

use std::collections::BTreeSet;

use super::super::dialect::RULES;
use crate::dialect::{Token, TokenKind, tokens};

/// What [`scan`] found. Lines count from 1.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// Where a statement starts that the debugger can stop at.
    pub lines: BTreeSet<usize>,
    pub first: Option<First>,
    /// Names that were declared, as they are compared.
    pub declared: Vec<String>,
}

/// The statement that runs first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct First {
    pub line: usize,
    /// It is in a block of its own. Then nothing tells the start of the
    /// routine from the start of that block.
    pub is_nested: bool,
}

struct Scanner<'a> {
    text: &'a str,
    tokens: Vec<Token>,
    at: usize,
    found: Scan,
    blocks: usize,
}

pub fn scan(text: &str) -> Scan {
    let tokens = tokens(text, &RULES).filter(|token| token.kind != TokenKind::Comment);
    let mut scanner = Scanner {
        text,
        tokens: tokens.collect(),
        at: 0,
        found: Scan::default(),
        blocks: 0,
    };
    while scanner.at < scanner.tokens.len() {
        scanner.statement();
    }
    scanner.found
}

impl Scanner<'_> {
    fn raw(&self, at: usize) -> &str {
        let token = self.tokens.get(at);
        token.map_or("", |token| &self.text[token.range.clone()])
    }

    /// The keyword at this place, in lower case. Empty for anything else.
    fn word(&self, at: usize) -> String {
        match self.tokens.get(at) {
            Some(token) if token.kind == TokenKind::Word => self.raw(at).to_ascii_lowercase(),
            _ => String::new(),
        }
    }

    fn line(&self, at: usize) -> usize {
        let start = self.tokens.get(at).map_or(0, |token| token.range.start);
        1 + self.text[..start].matches('\n').count()
    }

    /// Goes behind the next semicolon.
    fn skip(&mut self) {
        while let Some(token) = self.tokens.get(self.at) {
            self.at += 1;
            if token.kind == TokenKind::Semicolon {
                return;
            }
        }
    }

    /// Goes behind the next of these words that isn't part of an expression.
    /// A semicolon ends the search, as the code can't be right then.
    fn skip_to(&mut self, wanted: &str) {
        let (mut parentheses, mut cases) = (0_usize, 0_usize);
        while let Some(token) = self.tokens.get(self.at) {
            let (kind, word) = (token.kind, self.word(self.at));
            let raw = self.raw(self.at);
            match raw {
                "(" | "[" => parentheses += 1,
                ")" | "]" => parentheses = parentheses.saturating_sub(1),
                _ => {}
            }
            self.at += 1;
            if kind == TokenKind::Semicolon {
                return;
            }
            if parentheses > 0 {
                continue;
            }
            match word.as_str() {
                word if cases == 0 && word == wanted => return,
                "case" => cases += 1,
                "end" => cases = cases.saturating_sub(1),
                _ => {}
            }
        }
    }

    fn stops_here(&mut self) {
        let line = self.line(self.at);
        self.found.lines.insert(line);
        self.found.first.get_or_insert(First {
            line,
            is_nested: self.blocks > 1,
        });
    }

    fn declarations(&mut self) {
        while self.at < self.tokens.len() {
            match self.word(self.at).as_str() {
                "begin" => return,
                "declare" => self.at += 1,
                _ => {
                    self.name();
                    self.skip();
                }
            }
        }
    }

    fn name(&mut self) {
        let name = match self.tokens.get(self.at).map(|token| token.kind) {
            Some(TokenKind::Word) => self.raw(self.at).to_lowercase(),
            Some(TokenKind::QuotedIdentifier) => {
                let raw = self.raw(self.at);
                raw.trim_matches('"').replace("\"\"", "\"")
            }
            _ => return,
        };
        // Other names for something else, and queries, have no value.
        let kind = self.word(self.at + 1);
        let is_cursor = kind == "cursor"
            || (kind == "no" || kind == "scroll") && !self.word(self.at + 2).is_empty();
        if kind != "alias" && !is_cursor {
            self.found.declared.push(name);
        }
    }

    /// Takes the start of one statement: all of a simple one, or the head of
    /// one that has others inside.
    fn statement(&mut self) {
        if self.raw(self.at) == "<" && self.raw(self.at + 1) == "<" {
            while self.at < self.tokens.len() && self.raw(self.at) != ">" {
                self.at += 1;
            }
            self.at += 2;
            return;
        }
        match self.word(self.at).as_str() {
            "declare" => self.declarations(),
            "begin" => {
                self.blocks += 1;
                self.at += 1;
            }
            "exception" | "else" => self.at += 1,
            // Of an exception, or another branch of a CASE.
            "when" | "elsif" | "elseif" => {
                self.at += 1;
                self.skip_to("then");
            }
            "end" => self.skip(),
            "null" if self.raw(self.at + 1) == ";" => self.skip(),
            "if" => {
                self.stops_here();
                self.at += 1;
                self.skip_to("then");
            }
            "case" => {
                self.stops_here();
                self.at += 1;
                self.skip_to("when");
                self.skip_to("then");
            }
            "loop" => {
                self.stops_here();
                self.at += 1;
            }
            "while" | "for" | "foreach" => {
                self.stops_here();
                self.at += 1;
                self.skip_to("loop");
            }
            _ if self.raw(self.at) == ";" || self.raw(self.at).starts_with('#') => {
                // Settings such as `#variable_conflict` end with their line.
                let line = self.line(self.at);
                self.at += 1;
                while self.at < self.tokens.len() && self.line(self.at) == line {
                    if matches!(self.word(self.at).as_str(), "declare" | "begin") {
                        break;
                    }
                    self.at += 1;
                }
            }
            _ => {
                self.stops_here();
                self.skip();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<usize> {
        scan(text).lines.into_iter().collect()
    }

    #[test]
    fn finds_where_statements_start() {
        let text = "
#variable_conflict use_column
declare
  a int := case when 1 = 1 then 2 else 3 end;
  \"B c\" text;
  r record;
  x alias for $1;
  c cursor for select 1;
begin
  a := 1; -- not here; or here
  if a = case when b then 1 else 2 end then
    perform f(a,
      2);
  elsif a > 2 then
    null;
  else
    raise notice 'if; then';
  end if;
  <<outer>>
  for r in select * from t where case when a then b end loop
    continue outer when a = 1;
  end loop outer;
  case a
    when 1, 2 then
      return;
    else
      a := 2;
  end case;
  begin
    execute $q$ select 1; select 2 $q$;
  exception when division_by_zero or others then
    a := 3;
  end;
  while a < 3 loop a := a + 1; end loop;
  loop
    exit;
  end loop;
end";
        let found = scan(text);
        assert_eq!(
            lines(text),
            [10, 11, 12, 17, 20, 21, 23, 25, 27, 30, 32, 34, 35, 36]
        );
        assert_eq!(found.declared, ["a", "B c", "r"]);
        let first = First {
            line: 10,
            is_nested: false,
        };
        assert_eq!(found.first, Some(first));
    }

    #[test]
    fn knows_a_nested_start() {
        let first = scan("begin\nnull;\nbegin\nreturn;\nend; end").first;
        assert_eq!(
            first.map(|first| (first.line, first.is_nested)),
            Some((4, true))
        );
        assert_eq!(scan("begin null; end").first, None);
        assert_eq!(scan("").first, None);
    }

    #[test]
    fn survives_broken_code() {
        for text in [
            "begin if",
            "declare",
            "begin case when",
            "<<",
            "begin for x in 1",
            "#",
        ] {
            scan(text);
        }
    }
}
