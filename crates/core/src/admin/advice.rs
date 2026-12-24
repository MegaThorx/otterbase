//! What tips about plans have in common, whatever server they are for.

/// Below this many rows, reading a whole table is fine.
pub const MANY_ROWS: f64 = 10_000.;
/// An index pays if no more than this share of the rows is wanted.
pub const FEW: f64 = 0.1;

pub fn count(number: f64) -> String {
    let digits = format!("{:.0}", number.max(0.));
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

pub fn percent(share: f64) -> String {
    match share * 100. {
        ..0.1 => "less than 0.1%".to_owned(),
        share @ ..10. => format!("{share:.1}%"),
        share => format!("{share:.0}%"),
    }
}

/// Something an index can be built on, and how it is compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// A column, or `lower(column)`.
    pub name: String,
    pub is_range: bool,
}

/// Columns that have to be equal come first, then a single range: an index
/// can't make use of more.
pub fn in_order(keys: Vec<Key>) -> Option<Vec<String>> {
    let mut columns: Vec<String> = Vec::new();
    let equal = keys.iter().filter(|key| !key.is_range).take(3);
    let range = keys.iter().find(|key| key.is_range);
    for key in equal.chain(range) {
        if !columns.contains(&key.name) {
            columns.push(key.name.clone());
        }
    }
    (!columns.is_empty()).then_some(columns)
}

/// Without parentheses around all of it.
pub fn unwrap<'a, 'b>(mut words: &'b [&'a str]) -> &'b [&'a str] {
    while let ["(", inner @ .., ")"] = words {
        let mut depth = 0_i32;
        let closes_early = inner.iter().any(|word| {
            depth += match *word {
                "(" => 1,
                ")" => -1,
                _ => 0,
            };
            depth < 0
        });
        if closes_early {
            break;
        }
        words = inner;
    }
    words
}

pub fn conjuncts<'a, 'b>(words: &'b [&'a str]) -> Option<Vec<&'b [&'a str]>> {
    let words = unwrap(words);
    let (mut depth, mut start, mut parts) = (0, 0, Vec::new());
    for (ix, word) in words.iter().enumerate() {
        match *word {
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            _ if depth > 0 => {}
            word if word.eq_ignore_ascii_case("or") => return None,
            word if word.eq_ignore_ascii_case("and") => {
                parts.push(&words[start..ix]);
                start = ix + 1;
            }
            _ => {}
        }
    }
    parts.push(&words[start..]);
    Some(parts)
}
