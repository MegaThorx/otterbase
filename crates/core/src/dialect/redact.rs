use std::borrow::Cow;

use super::lexer::{LexRules, TokenKind, tokens};

const HIDDEN: &str = "***";

/// The SQL without the passwords in it, fit for logs and history.
///
/// Covers `password '…'` and `identified by '…'`, and passwords inside string
/// literals that hold a connection string or a URL.
pub fn redact<'a>(sql: &'a str, rules: &LexRules) -> Cow<'a, str> {
    let mut out = String::new();
    let mut copied = 0;
    let mut previous = [""; 2];
    for token in tokens(sql, rules) {
        let text = &sql[token.range.clone()];
        match token.kind {
            TokenKind::Comment => continue,
            TokenKind::String => {
                let is = |ix: usize, word: &str| previous[ix].eq_ignore_ascii_case(word);
                let secret = is(1, "password") || (is(0, "identified") && is(1, "by"));
                let clean = match secret {
                    true => Some(format!("'{HIDDEN}'")),
                    false => redact_text(text),
                };
                if let Some(clean) = clean {
                    out.push_str(&sql[copied..token.range.start]);
                    out.push_str(&clean);
                    copied = token.range.end;
                }
            }
            _ => {}
        }
        // `password = '…'` counts as well.
        if text != "=" {
            previous = [previous[1], text];
        }
    }
    if copied == 0 {
        return Cow::Borrowed(sql);
    }
    out.push_str(&sql[copied..]);
    Cow::Owned(out)
}

/// Hides `password=…` and `//user:…@` inside a longer text.
fn redact_text(text: &str) -> Option<String> {
    const KEY: &str = "password";
    let lower = text.to_ascii_lowercase();
    let mut secrets = Vec::new();
    for (at, _) in lower.match_indices(KEY) {
        let rest = &text[at + KEY.len()..];
        let value = rest.trim_start();
        let Some(value) = value.strip_prefix('=').map(str::trim_start) else {
            continue;
        };
        let start = text.len() - value.len();
        // Quotes inside the literal are doubled; the value then ends at the
        // next pair instead of at white space.
        let quoted = value.strip_prefix("''");
        let end = match quoted {
            Some(inner) => inner.find("''").map_or(value.len(), |end| end + 4),
            None => value
                .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '&' | '$'))
                .unwrap_or(value.len()),
        };
        secrets.push(start..start + end);
    }
    for (at, separator) in text.match_indices("://") {
        let start = at + separator.len();
        let rest = &text[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '\'' | '"'))
            .unwrap_or(rest.len());
        let Some(host) = rest[..end].rfind('@') else {
            continue;
        };
        if let Some(colon) = rest[..host].find(':') {
            secrets.push(start + colon + 1..start + host);
        }
    }
    if secrets.is_empty() {
        return None;
    }
    secrets.sort_by_key(|range| range.start);
    let mut out = String::new();
    let mut copied = 0;
    for secret in secrets {
        if secret.start >= copied {
            out.push_str(&text[copied..secret.start]);
            out.push_str(HIDDEN);
            copied = secret.end;
        }
    }
    out.push_str(&text[copied..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::RULES;

    #[test]
    fn hides_passwords_and_nothing_else() {
        for (sql, clean) in [
            ("select 'password'", "select 'password'"),
            (
                "alter role a password 'x''y' login",
                "alter role a password '***' login",
            ),
            ("alter role a PASSWORD $$x$$", "alter role a PASSWORD '***'"),
            (
                "alter role a password /* c */ E'\\'x'",
                "alter role a password /* c */ '***'",
            ),
            (
                "create user a identified by 'x'",
                "create user a identified by '***'",
            ),
            (
                "options (user 'u', password 'x')",
                "options (user 'u', password '***')",
            ),
            ("set password = 'x'", "set password = '***'"),
            (
                "connection 'host=h password=x user=u'",
                "connection 'host=h password=*** user=u'",
            ),
            (
                "connection 'password = ''x y'' user=u'",
                "connection 'password = *** user=u'",
            ),
            (
                "dblink('postgres://u:x@h/d')",
                "dblink('postgres://u:***@h/d')",
            ),
            ("select 'http://h:80/a@b'", "select 'http://h:80/a@b'"),
        ] {
            assert_eq!(redact(sql, &RULES), clean);
        }
    }

    #[test]
    fn secrets_with_odd_characters() {
        assert_eq!(
            redact("select 'a://u:p@w:x@h'", &RULES),
            "select 'a://u:***@h'"
        );
        assert_eq!(
            redact("select 'é password=é🦦 é'", &RULES),
            "select 'é password=*** é'"
        );
    }
}
