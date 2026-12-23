//! The names Postgres picks by itself, to know when they needn't be written.

use crate::catalog::Index;

/// The longest name, in bytes.
const MAX: usize = 63;

/// `table_column_label`, with the longer of the first two cut until it fits.
pub fn automatic(first: &str, second: &str, label: &str) -> String {
    let extra = label.len() + 1 + usize::from(!second.is_empty());
    let (mut a, mut b) = (first.len(), second.len());
    while a + b + extra > MAX {
        match a > b {
            true => a -= 1,
            false => b -= 1,
        }
    }
    let (first, second) = (cut(first, a), cut(second, b));
    match second.is_empty() {
        true => format!("{first}_{label}"),
        false => format!("{first}_{second}_{label}"),
    }
}

fn cut(text: &str, mut end: usize) -> &str {
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What an index is called that nobody named.
pub fn index(table: &str, index: &Index, exclusion: bool) -> String {
    if index.primary {
        return automatic(table, "", "pkey");
    }
    let label = match (exclusion, index.constraint) {
        (true, _) => "excl",
        (_, true) => "key",
        (_, false) => "idx",
    };
    let mut names: Vec<String> = Vec::new();
    let keys = index
        .columns
        .iter()
        .map(|name| name.as_deref().unwrap_or("expr"));
    for name in keys.chain(index.included.iter().map(String::as_str)) {
        let mut unique = name.to_owned();
        let mut number = 1;
        while names.contains(&unique) {
            unique = format!("{name}{number}");
            number += 1;
        }
        names.push(unique);
    }
    automatic(table, &names.join("_"), label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_are_cut_like_the_server_does() {
        assert_eq!(automatic("orders", "id", "seq"), "orders_id_seq");
        assert_eq!(automatic("orders", "", "pkey"), "orders_pkey");
        let name = automatic(&"t".repeat(63), "column", "seq");
        assert_eq!(name, format!("{}_column_seq", "t".repeat(52)));
        // A letter of two bytes isn't cut in half.
        let name = automatic(&format!("x{}", "é".repeat(31)), "id", "seq");
        assert_eq!(name, format!("x{}_id_seq", "é".repeat(27)));
    }

    #[test]
    fn index_names() {
        let mut other = Index {
            columns: vec![Some("a".into()), None, None],
            included: vec!["a".into()],
            ..Index::default()
        };
        assert_eq!(index("t", &other, false), "t_a_expr_expr1_a1_idx");
        other.constraint = true;
        other.columns.truncate(1);
        other.included.clear();
        assert_eq!(index("t", &other, false), "t_a_key");
        other.primary = true;
        assert_eq!(index("t", &other, false), "t_pkey");
    }
}
