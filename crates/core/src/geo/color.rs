use std::collections::HashMap;

/// Different values that get a color of their own.
pub const MAX_VALUES: usize = 7;
/// Steps of a range of numbers.
pub const MAX_STEPS: usize = 6;

/// Which color each shape has.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Colors {
    /// One for each shape: an index into `labels`.
    pub of: Vec<u8>,
    pub labels: Vec<String>,
    /// The colors go from little to much, instead of being just different.
    pub is_scale: bool,
    /// The last label is for all that have none of their own.
    pub has_rest: bool,
}

/// Colors for the values of a column. Many different numbers become steps with
/// about as many shapes in each.
pub fn colors<'a>(values: impl Iterator<Item = Option<&'a str>>, is_number: bool) -> Colors {
    let values: Vec<_> = values.collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for value in values.iter().flatten() {
        *counts.entry(value).or_default() += 1;
    }
    if is_number && counts.len() > MAX_VALUES {
        return steps(&values);
    }
    let mut common: Vec<_> = counts.into_iter().collect();
    common.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    common.truncate(MAX_VALUES);
    let mut names: Vec<&str> = common.into_iter().map(|(value, _)| value).collect();
    match is_number {
        true => names.sort_by(|a, b| number(a).total_cmp(&number(b))),
        false => names.sort_unstable(),
    }
    let places: HashMap<&str, u8> = names.iter().copied().zip(0..).collect();
    let rest = names.len() as u8;
    let place = |value: &Option<&str>| value.and_then(|value| places.get(value).copied());
    let of: Vec<u8> = values
        .iter()
        .map(|value| place(value).unwrap_or(rest))
        .collect();
    let mut labels: Vec<_> = names.into_iter().map(str::to_owned).collect();
    let has_rest = of.contains(&rest);
    if has_rest {
        let has_others = values
            .iter()
            .any(|value| value.is_some() && place(value).is_none());
        labels.push(if has_others { "others" } else { "NULL" }.into());
    }
    Colors {
        of,
        labels,
        is_scale: false,
        has_rest,
    }
}

fn number(text: &str) -> f64 {
    text.parse().unwrap_or(f64::NAN)
}

fn steps(values: &[Option<&str>]) -> Colors {
    let parsed: Vec<f64> = values
        .iter()
        .map(|value| value.map_or(f64::NAN, number))
        .collect();
    let mut sorted: Vec<f64> = parsed.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    // Where each step starts, without empty ones.
    let mut starts: Vec<f64> = (0..MAX_STEPS)
        .filter_map(|step| sorted.get(step * sorted.len() / MAX_STEPS).copied())
        .collect();
    starts.dedup();
    let rest = starts.len() as u8;
    let of: Vec<u8> = parsed
        .iter()
        .map(|value| match value.is_finite() {
            true => (starts.partition_point(|start| start <= value).max(1) - 1) as u8,
            false => rest,
        })
        .collect();
    let mut labels: Vec<_> = starts
        .iter()
        .enumerate()
        .map(|(ix, start)| match starts.get(ix + 1) {
            Some(end) => format!("{} to {}", short(*start), short(*end)),
            None => format!("{} and more", short(*start)),
        })
        .collect();
    let has_rest = of.contains(&rest);
    if has_rest {
        labels.push("no number".into());
    }
    Colors {
        of,
        labels,
        is_scale: true,
        has_rest,
    }
}

fn short(value: f64) -> String {
    match value.abs() {
        size if size >= 100. || value.fract() == 0. => format!("{value:.0}"),
        size if size >= 1. => format!("{value:.2}"),
        _ => format!("{value:.4}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_steps() {
        let kinds = [Some("b"), Some("a"), None, Some("b")];
        let found = colors(kinds.into_iter(), false);
        assert_eq!(found.labels, ["a", "b", "NULL"]);
        assert_eq!(found.of, [1, 0, 2, 1]);
        let many: Vec<_> = (0..20).map(|ix| format!("v{}", ix % 10)).collect();
        let found = colors(many.iter().map(|v| Some(v.as_str())), false);
        assert_eq!(found.labels.len(), MAX_VALUES + 1);
        assert_eq!(found.labels.last().unwrap(), "others");
        let mut numbers: Vec<_> = (0..600).map(|ix| ix.to_string()).collect();
        numbers.push("NaN".into());
        let found = colors(numbers.iter().map(|v| Some(v.as_str())), true);
        assert!(found.is_scale && found.has_rest);
        assert_eq!(found.labels[0], "0 to 100");
        assert_eq!((found.of[0], found.of[599], found.of[600]), (0, 5, 6));
        // Nearly all the same: fewer steps, none of them empty.
        let same = (0..100).map(|ix| {
            Some(if ix < 91 {
                "1"
            } else {
                ["2", "3", "4", "5", "6", "7", "8", "9", "10"][ix - 91]
            })
        });
        let found = colors(same, true);
        assert!(found.labels.len() < MAX_STEPS);
        assert_eq!(colors(std::iter::empty(), true).labels.len(), 0);
    }
}
