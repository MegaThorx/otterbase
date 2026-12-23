//! Text in rows and columns, as CSV files have it and spreadsheets copy it.

/// Adds a field, quoted if it has to be. `force` quotes it anyway.
pub fn write_field(out: &mut String, field: &str, delimiter: char, force: bool) {
    let special = |c| c == delimiter || matches!(c, '"' | '\n' | '\r');
    if !force && !field.contains(special) && !field.starts_with(' ') && !field.ends_with(' ') {
        return out.push_str(field);
    }
    out.push('"');
    out.push_str(&field.replace('"', "\"\""));
    out.push('"');
}

/// A field that was read, and whether it had quotes. Without quotes, an empty
/// one usually stands for NULL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    pub quoted: bool,
}

/// Reads every row. A line break at the end doesn't start another one.
/// Quotes in the middle of a field are part of it, so nothing is ever refused.
pub fn parse(text: &str, delimiter: char) -> Vec<Vec<Field>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() || !row.is_empty() {
        let mut field = Field {
            text: String::new(),
            quoted: chars.next_if_eq(&'"').is_some(),
        };
        if field.quoted {
            while let Some(c) = chars.next() {
                if c != '"' {
                    field.text.push(c);
                } else if chars.next_if_eq(&'"').is_some() {
                    field.text.push('"');
                } else {
                    break;
                }
            }
        }
        while let Some(c) = chars.next_if(|c| *c != delimiter && !matches!(c, '\n' | '\r')) {
            field.text.push(c);
        }
        row.push(field);
        if chars.next_if_eq(&delimiter).is_some() {
            if chars.peek().is_none() {
                row.push(Field {
                    text: String::new(),
                    quoted: false,
                });
                rows.push(std::mem::take(&mut row));
            }
            continue;
        }
        chars.next_if_eq(&'\r');
        chars.next_if_eq(&'\n');
        rows.push(std::mem::take(&mut row));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str, delimiter: char) -> Vec<Vec<String>> {
        let rows = parse(text, delimiter).into_iter();
        rows.map(|row| row.into_iter().map(|field| field.text).collect())
            .collect()
    }

    #[test]
    fn reads_what_spreadsheets_copy() {
        assert_eq!(texts("a\tb\nc\td\n", '\t'), [["a", "b"], ["c", "d"]]);
        assert_eq!(texts("a\tb\r\nc\td\r\n", '\t'), [["a", "b"], ["c", "d"]]);
        assert_eq!(
            texts("\"x\ny\"\t\"say \"\"hi\"\"\"", '\t'),
            [["x\ny", "say \"hi\""]]
        );
        assert_eq!(texts("one", '\t'), [["one"]]);
        assert_eq!(texts("\t\n", '\t'), [["", ""]]);
        assert_eq!(texts("a\t", '\t'), [["a", ""]]);
        assert_eq!(texts("a\n\nb", '\t'), [["a"], [""], ["b"]]);
        assert_eq!(texts("5\" pipe\tb", '\t'), [["5\" pipe", "b"]]);
        assert!(texts("", '\t').is_empty());
    }

    #[test]
    fn knows_which_fields_had_quotes() {
        let rows = parse("\"\",", ',');
        assert!(rows[0][0].quoted && !rows[0][1].quoted);
    }

    #[test]
    fn reads_back_what_it_writes() {
        let row = ["a", "", " b ", "c,d", "\"", "e\r\nf", "🦦"];
        let mut line = String::new();
        for (ix, field) in row.iter().enumerate() {
            if ix > 0 {
                line.push(',');
            }
            write_field(&mut line, field, ',', false);
        }
        assert_eq!(texts(&line, ','), [row]);
    }
}
