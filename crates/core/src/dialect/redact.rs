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
    // Whether the statement says how somebody logs in, or sets a password.
    let mut is_login = false;
    let mut sets_password = false;
    let mut follows_equals = false;
    for token in tokens(sql, rules) {
        let text = &sql[token.range.clone()];
        match token.kind {
            TokenKind::Comment => continue,
            TokenKind::String => {
                let is = |ix: usize, word: &str| previous[ix].eq_ignore_ascii_case(word);
                let secret = is(1, "password")
                    || (is(0, "password") && is(1, "("))
                    || (is_login
                        && ["by", "as", "using", "replace"]
                            .iter()
                            .any(|word| is(1, word)))
                    || (sets_password && follows_equals);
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
        if token.kind == TokenKind::Semicolon {
            (is_login, sets_password) = (false, false);
        }
        is_login |= text.eq_ignore_ascii_case("identified");
        sets_password |=
            previous[1].eq_ignore_ascii_case("set") && text.eq_ignore_ascii_case("password");
        // `password = '…'` counts as well.
        follows_equals = text == "=";
        if !follows_equals {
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
                "set password for a@b = 'x'; set a = 'x'",
                "set password for a@b = '***'; set a = 'x'",
            ),
            (
                "set password = password('x')",
                "set password = password('***')",
            ),
            (
                "alter user a identified with p as 'x' comment 'y'",
                "alter user a identified with p as '***' comment 'y'",
            ),
            (
                "alter user a identified by 'x' replace 'y'; select 1 as 'y'",
                "alter user a identified by '***' replace '***'; select 1 as 'y'",
            ),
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
