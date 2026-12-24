use std::collections::HashMap;

use super::{
    Aggregate, Axis, Bucket, Chart, ChartData, ChartKind, ChartSpec, MAX_SERIES, OTHER, Series,
    Unit, Values, scale,
};

/// Bars that still have room for a name.
const MAX_BARS: usize = 40;
const MAX_SLICES: usize = 8;
/// A line can't show more than a point for each dot of the screen.
const MAX_POINTS: usize = 2_000;
const MAX_DOTS: usize = 5_000;
/// With more colors, dots in a crowd can't be told apart.
const MAX_DOT_SERIES: usize = 3;

#[derive(Clone, Copy, Default)]
struct Group {
    count: f64,
    sum: f64,
    smallest: f64,
    largest: f64,
}

impl Group {
    fn add(&mut self, value: f64) {
        if self.count == 0. {
            (self.smallest, self.largest) = (value, value);
        }
        self.count += 1.;
        self.sum += value;
        self.smallest = self.smallest.min(value);
        self.largest = self.largest.max(value);
    }

    fn merge(&mut self, other: &Self) {
        match self.count {
            0. => *self = *other,
            _ => {
                self.count += other.count;
                self.sum += other.sum;
                self.smallest = self.smallest.min(other.smallest);
                self.largest = self.largest.max(other.largest);
            }
        }
    }

    fn value(&self, aggregate: Aggregate) -> Option<f64> {
        (self.count > 0.).then(|| match aggregate {
            Aggregate::Sum => self.sum,
            Aggregate::Average => self.sum / self.count,
            Aggregate::Smallest => self.smallest,
            Aggregate::Largest => self.largest,
            Aggregate::Count => self.count,
        })
    }
}

/// `1234` as `1,234`.
fn count(number: usize) -> String {
    Unit::Plain.exact(number as f64)
}

/// Finds what to draw. Whatever it has to leave out or put together is said
/// in the chart's notes. For many rows, not on the interface's thread.
pub fn prepare(data: &ChartData, spec: &ChartSpec) -> Chart {
    let name = |ix: usize| data.columns.get(ix).map(|column| column.name.clone());
    let y: Vec<usize> = spec
        .y
        .iter()
        .copied()
        .filter(|ix| matches!(data.columns.get(*ix), Some(column) if matches!(column.values, Values::Number(_))))
        .collect();
    let aggregate = match y.is_empty() {
        true => Aggregate::Count,
        false => spec.aggregate,
    };
    let mut chart = Chart {
        kind: spec.kind,
        stacked: spec.stacked && matches!(spec.kind, ChartKind::Bar | ChartKind::Area),
        x_name: spec.x.and_then(name).unwrap_or_else(|| "Row".into()),
        y_name: match y.as_slice() {
            [] => "Rows".into(),
            [one] => name(*one).unwrap_or_default(),
            _ => String::new(),
        },
        ..Chart::default()
    };
    if data.has_more {
        chart.notes.push(format!(
            "Only the first {} rows are loaded.",
            count(data.rows)
        ));
    }
    let series = Lines::new(data, spec, &y);
    match spec.kind {
        ChartKind::Scatter if !y.is_empty() => dots(data, spec, &y, &series, &mut chart),
        _ => grouped(data, spec, &y, &series, aggregate, &mut chart),
    }
    chart
}

/// Which series a value belongs to.
struct Lines<'a> {
    names: Vec<String>,
    /// The group of each row.
    group: Option<Groups<'a>>,
    per_group: usize,
}

enum Groups<'a> {
    Names(&'a [Option<u32>], usize),
    /// Numbers and times, each different one a group.
    Other(Vec<Option<u32>>, usize),
}

impl Groups<'_> {
    fn of(&self, row: usize) -> usize {
        let (group, missing) = match self {
            Self::Names(rows, count) => (rows[row], *count),
            Self::Other(rows, count) => (rows[row], *count),
        };
        group.map_or(missing, |group| group as usize)
    }
}

impl<'a> Lines<'a> {
    fn new(data: &'a ChartData, spec: &ChartSpec, y: &[usize]) -> Self {
        let value_names: Vec<String> = match y {
            [] => vec!["Rows".into()],
            y => y.iter().map(|ix| data.columns[*ix].name.clone()).collect(),
        };
        let per_group = value_names.len();
        let column = spec.group.and_then(|ix| data.columns.get(ix));
        let Some(column) = column else {
            return Self {
                names: value_names,
                group: None,
                per_group,
            };
        };
        let (group, mut names) = match &column.values {
            Values::Names { names, rows } => (Groups::Names(rows, names.len()), names.clone()),
            Values::Number(values) | Values::Time(values) => {
                let is_time = matches!(column.values, Values::Time(_));
                let mut known: HashMap<u64, u32> = HashMap::new();
                let mut names = Vec::new();
                let rows: Vec<_> = values
                    .iter()
                    .map(|value| {
                        let value = (*value)?;
                        Some(*known.entry(value.to_bits()).or_insert_with(|| {
                            names.push(match is_time {
                                true => scale::time_name(value),
                                false => Unit::Plain.exact(value),
                            });
                            names.len() as u32 - 1
                        }))
                    })
                    .collect();
                (Groups::Other(rows, names.len()), names)
            }
        };
        names.push("NULL".into());
        let names = names.iter().flat_map(|group| {
            value_names.iter().map(move |value| match per_group {
                1 => group.clone(),
                _ => format!("{group} · {value}"),
            })
        });
        Self {
            names: names.collect(),
            group: Some(group),
            per_group,
        }
    }

    fn of(&self, row: usize, value: usize) -> usize {
        let group = self.group.as_ref().map_or(0, |group| group.of(row));
        group * self.per_group + value
    }
}

/// The value of each row, or one for counting it.
fn value(data: &ChartData, y: &[usize], place: usize, row: usize) -> Option<f64> {
    match y.get(place) {
        None => Some(1.),
        Some(column) => match &data.columns[*column].values {
            Values::Number(values) => values[row],
            _ => None,
        },
    }
}

fn dots(data: &ChartData, spec: &ChartSpec, y: &[usize], lines: &Lines<'_>, chart: &mut Chart) {
    let x = spec.x.and_then(|ix| data.columns.get(ix));
    let place = |row: usize| match x.map(|column| &column.values) {
        None => Some(row as f64 + 1.),
        Some(Values::Number(values) | Values::Time(values)) => values[row],
        Some(Values::Names { rows, .. }) => rows[row].map(f64::from),
    };
    chart.axis = match x.map(|column| &column.values) {
        Some(Values::Time(_)) => Axis::Time,
        Some(Values::Names { names, .. }) => Axis::Names(names.clone()),
        _ => Axis::Number,
    };
    // The same distance between them, so that a random order isn't needed to
    // get a fair picture of it.
    let all = data.rows * y.len();
    let step = all.div_ceil(MAX_DOTS).max(1);
    let mut series: Vec<Series> = lines.names.iter().map(|name| named(name)).collect();
    let mut left_out = 0;
    for row in (0..data.rows).step_by(step) {
        for ix in 0..y.len() {
            match (place(row), value(data, y, ix, row)) {
                (Some(x), Some(y)) => series[lines.of(row, ix)].points.push((x, Some(y))),
                _ => left_out += 1,
            }
        }
    }
    if step > 1 {
        chart.notes.push(format!(
            "Every {} of {} rows is shown.",
            ordinal(step),
            count(data.rows)
        ));
    }
    if left_out > 0 {
        chart
            .notes
            .push(format!("{} without a value left out.", points(left_out)));
    }
    series.retain(|series| !series.points.is_empty());
    let all = series.len();
    if all > MAX_DOT_SERIES {
        let mut sizes: Vec<_> = (0..all).collect();
        sizes.sort_by_key(|ix| std::cmp::Reverse(series[*ix].points.len()));
        let kept = &sizes[..MAX_DOT_SERIES - 1];
        let mut other = named("Other");
        other.color = OTHER;
        let mut rest = Vec::new();
        for (ix, series) in series.into_iter().enumerate() {
            match kept.contains(&ix) {
                true => rest.push(series),
                false => other.points.extend(series.points),
            }
        }
        // Below the ones with a color.
        series = vec![other];
        series.extend(rest);
        chart.notes.push(format!(
            "The {} largest of {} groups have a color.",
            MAX_DOT_SERIES - 1,
            count(all)
        ));
    }
    chart.series = colored(series);
}

fn points(number: usize) -> String {
    match number {
        1 => "1 point".into(),
        number => format!("{} points", count(number)),
    }
}

fn ordinal(number: usize) -> String {
    let end = match (number % 10, number % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{end}", count(number))
}

fn named(name: &str) -> Series {
    Series {
        name: name.to_owned(),
        ..Series::default()
    }
}

/// Gives each a color of its own, except for “Other”.
fn colored(mut series: Vec<Series>) -> Vec<Series> {
    let own = series.iter_mut().filter(|series| series.color != OTHER);
    for (ix, series) in own.enumerate() {
        series.color = ix;
    }
    series
}

/// Where a row stands on the axis.
enum Places {
    Rows,
    Names(Vec<Option<u32>>),
    /// The sorted values, and the place of each row among them.
    Values(Vec<f64>, Vec<Option<u32>>),
}

fn grouped(
    data: &ChartData,
    spec: &ChartSpec,
    y: &[usize],
    lines: &Lines<'_>,
    aggregate: Aggregate,
    chart: &mut Chart,
) {
    let wants_names = matches!(spec.kind, ChartKind::Bar | ChartKind::Pie);
    let x = spec.x.and_then(|ix| data.columns.get(ix));
    let values = x.map(|column| &column.values);
    let is_time = matches!(values, Some(Values::Time(_)));
    let mut bucket = if is_time { spec.bucket } else { Bucket::Auto };
    let places = match values {
        None => Places::Rows,
        Some(Values::Names { rows, .. }) => Places::Names(rows.clone()),
        Some(Values::Number(all)) => sorted(all, |value| value),
        Some(Values::Time(all)) => {
            if bucket == Bucket::Auto && wants_names {
                bucket = fitting(all);
                if bucket != Bucket::Auto {
                    chart.notes.push(format!(
                        "Put together {}, as there are too many moments for bars.",
                        bucket.name().to_lowercase()
                    ));
                }
            }
            sorted(all, |value| scale::floor(value, bucket))
        }
    };
    let place = |row: usize| match &places {
        Places::Rows => Some(row),
        Places::Names(rows) | Places::Values(_, rows) => rows[row].map(|place| place as usize),
    };
    let length = match (&places, values) {
        (Places::Rows, _) => data.rows,
        (Places::Values(all, _), _) => all.len(),
        (_, Some(Values::Names { names, .. })) => names.len(),
        _ => 0,
    };

    let mut groups: Vec<HashMap<usize, Group>> = vec![HashMap::new(); lines.names.len()];
    let mut left_out = 0;
    let mut is_shared = false;
    for row in 0..data.rows {
        let Some(place) = place(row) else {
            left_out += 1;
            continue;
        };
        for ix in 0..y.len().max(1) {
            if let Some(value) = value(data, y, ix, row) {
                let group = groups[lines.of(row, ix)].entry(place).or_default();
                group.add(value);
                is_shared |= group.count > 1.;
            }
        }
    }
    if left_out > 0 {
        chart.notes.push(format!(
            "{} without {} left out.",
            match left_out {
                1 => "1 row".to_owned(),
                number => format!("{} rows", count(number)),
            },
            chart.x_name
        ));
    }
    if is_shared && !y.is_empty() {
        let name = match aggregate {
            Aggregate::Sum => "their sum",
            Aggregate::Average => "their average",
            Aggregate::Smallest => "the smallest value",
            Aggregate::Largest => "the largest value",
            Aggregate::Count => "their number",
        };
        let place = match bucket {
            Bucket::Auto => "Where several rows meet",
            _ => "For each stretch of time",
        };
        chart.notes.push(format!("{place}, {name} is shown."));
    } else if aggregate == Aggregate::Count && !y.is_empty() {
        chart.notes.push("Rows with a value are counted.".into());
    }

    let mut series: Vec<(String, usize, HashMap<usize, Group>)> = Vec::new();
    for (name, groups) in lines.names.iter().zip(groups) {
        if !groups.is_empty() {
            series.push((name.clone(), series.len(), groups));
        }
    }
    // Averages of averages would be wrong, but here the rows are still known.
    if series.len() > MAX_SERIES {
        let all = series.len();
        let size = |groups: &HashMap<usize, Group>| -> f64 {
            groups.values().map(|group| group.sum.abs()).sum()
        };
        let mut order: Vec<_> = (0..all).collect();
        order.sort_by(|a, b| size(&series[*b].2).total_cmp(&size(&series[*a].2)));
        let kept = &order[..MAX_SERIES - 1];
        let mut other: HashMap<usize, Group> = HashMap::new();
        let mut rest = Vec::new();
        for (ix, (name, _, groups)) in series.into_iter().enumerate() {
            if kept.contains(&ix) {
                rest.push((name, rest.len(), groups));
                continue;
            }
            for (place, group) in groups {
                other.entry(place).or_default().merge(&group);
            }
        }
        rest.push(("Other".into(), OTHER, other));
        series = rest;
        chart.notes.push(format!(
            "The {} largest of {} groups are shown. “Other” is the rest.",
            MAX_SERIES - 1,
            count(all)
        ));
    }

    let place_name = |place: usize| match (&places, values) {
        (Places::Values(all, _), _) if is_time => scale::bucket_name(all[place], bucket),
        (Places::Values(all, _), _) => Unit::Plain.exact(all[place]),
        (Places::Names(_), Some(Values::Names { names, .. })) => names[place].clone(),
        _ => count(place + 1),
    };
    let is_named = wants_names || matches!(places, Places::Names(_));
    if !is_named {
        chart.axis = if is_time { Axis::Time } else { Axis::Number };
        let at = |place: usize| match &places {
            Places::Values(all, _) => all[place],
            _ => place as f64 + 1.,
        };
        let mut thinned = false;
        if chart.stacked && length > MAX_POINTS {
            chart.stacked = false;
            chart
                .notes
                .push("Not stacked, as there are too many places.".into());
        }
        for (name, color, groups) in series {
            let mut points: Vec<_> = match chart.stacked {
                // They need a value of each series at the same places.
                true => (0..length)
                    .map(|place| {
                        let value = groups.get(&place).and_then(|group| group.value(aggregate));
                        (at(place), Some(value.unwrap_or_default()))
                    })
                    .collect(),
                false => groups
                    .iter()
                    .map(|(place, group)| (at(*place), group.value(aggregate)))
                    .collect(),
            };
            points.sort_by(|a, b| a.0.total_cmp(&b.0));
            if points.len() > MAX_POINTS {
                points = thin(&points);
                thinned = true;
            }
            chart.series.push(Series {
                name,
                color,
                points,
            });
        }
        if thinned {
            chart.notes.push(format!(
                "{} moments or numbers are too many to draw. The highest and lowest values of \
                 each stretch are shown.",
                count(length)
            ));
        }
        return;
    }

    let is_pie = spec.kind == ChartKind::Pie;
    if is_pie && series.len() > 1 {
        chart
            .notes
            .push(format!("A pie shows one series, here “{}”.", series[0].0));
        series.truncate(1);
    }
    // The order of the rows, or the axis, stays. It only decides which go.
    let limit = match spec.kind {
        ChartKind::Pie => MAX_SLICES,
        ChartKind::Bar => MAX_BARS,
        _ => MAX_POINTS,
    };
    let mut used: Vec<(usize, f64)> = Vec::new();
    for place in 0..length {
        let values = series
            .iter()
            .filter_map(|(_, _, groups)| groups.get(&place));
        let values: Vec<_> = values.filter_map(|group| group.value(aggregate)).collect();
        if !values.is_empty() {
            used.push((place, values.iter().map(|value| value.abs()).sum()));
        }
    }
    if is_pie {
        let all = used.len();
        let is_positive = |place: usize| {
            let value = series
                .first()
                .and_then(|(_, _, groups)| groups.get(&place)?.value(aggregate));
            value.is_some_and(|value| value > 0.)
        };
        used.retain(|(place, _)| is_positive(*place));
        if used.len() < all {
            chart
                .notes
                .push("Slices need values above zero. The others are left out.".into());
        }
        used.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
    let all = used.len();
    let mut rest = Vec::new();
    if all > limit {
        let mut by_size = used.clone();
        by_size.sort_by(|a, b| b.1.total_cmp(&a.1));
        let gone: Vec<_> = by_size[limit - 1..]
            .iter()
            .map(|(place, _)| *place)
            .collect();
        used.retain(|(place, _)| !gone.contains(place));
        rest = gone;
        chart.notes.push(format!(
            "The {} largest of {} are shown. “Other” is the rest.",
            limit - 1,
            count(all)
        ));
    }
    let mut names: Vec<_> = used.iter().map(|(place, _)| place_name(*place)).collect();
    if !rest.is_empty() {
        names.push("Other".into());
    }
    for (name, color, groups) in series {
        let points = used.iter().enumerate().map(|(ix, (place, _))| {
            let group = groups.get(place);
            (ix as f64, group.and_then(|group| group.value(aggregate)))
        });
        let mut points: Vec<_> = points.collect();
        if !rest.is_empty() {
            let mut other = Group::default();
            for group in rest.iter().filter_map(|place| groups.get(place)) {
                other.merge(group);
            }
            points.push((used.len() as f64, other.value(aggregate)));
        }
        chart.series.push(Series {
            name,
            color,
            points,
        });
    }
    chart.axis = Axis::Names(names);
}

fn sorted(values: &[Option<f64>], place: impl Fn(f64) -> f64) -> Places {
    let mut all: Vec<f64> = values.iter().flatten().map(|value| place(*value)).collect();
    all.sort_by(f64::total_cmp);
    all.dedup();
    let rows = values.iter().map(|value| {
        let value = place((*value)?);
        let found = all.binary_search_by(|other| other.total_cmp(&value));
        found.ok().map(|place| place as u32)
    });
    let rows = rows.collect();
    Places::Values(all, rows)
}

/// The finest stretch of time that leaves few enough bars.
fn fitting(values: &[Option<f64>]) -> Bucket {
    let different = |bucket| {
        let places = values.iter().flatten().map(|at| scale::floor(*at, bucket));
        let mut places: Vec<_> = places.collect();
        places.sort_by(f64::total_cmp);
        places.dedup();
        places.len()
    };
    let mut buckets = Bucket::ALL.into_iter();
    let found = buckets.find(|bucket| different(*bucket) <= MAX_BARS);
    found.unwrap_or(Bucket::Year)
}

/// Keeps the lowest and highest point of each stretch, so that no peak gets
/// lost.
fn thin(points: &[(f64, Option<f64>)]) -> Vec<(f64, Option<f64>)> {
    let mut thinned = Vec::with_capacity(MAX_POINTS);
    for chunk in points.chunks(points.len().div_ceil(MAX_POINTS / 2)) {
        let value = |ix: &usize| chunk[*ix].1.unwrap_or_default();
        let known = || (0..chunk.len()).filter(|ix| chunk[*ix].1.is_some());
        let low = known().min_by(|a, b| value(a).total_cmp(&value(b)));
        let high = known().max_by(|a, b| value(a).total_cmp(&value(b)));
        let (Some(low), Some(high)) = (low, high) else {
            continue;
        };
        thinned.push(chunk[low.min(high)]);
        if low != high {
            thinned.push(chunk[low.max(high)]);
        }
    }
    thinned
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart::ChartColumn;

    fn numbers(name: &str, values: impl IntoIterator<Item = f64>) -> ChartColumn {
        ChartColumn {
            name: name.into(),
            values: Values::Number(values.into_iter().map(Some).collect()),
        }
    }

    fn names(name: &str, values: &[&str]) -> ChartColumn {
        let mut names: Vec<String> = Vec::new();
        let rows = values.iter().map(|value| {
            let known = names.iter().position(|name| name == value);
            Some(known.unwrap_or_else(|| {
                names.push((*value).to_owned());
                names.len() - 1
            }) as u32)
        });
        let rows = rows.collect();
        ChartColumn {
            name: name.into(),
            values: Values::Names { names, rows },
        }
    }

    fn data(columns: Vec<ChartColumn>) -> ChartData {
        let rows = match &columns[0].values {
            Values::Number(all) | Values::Time(all) => all.len(),
            Values::Names { rows, .. } => rows.len(),
        };
        ChartData {
            columns,
            rows,
            has_more: false,
        }
    }

    fn spec(kind: ChartKind) -> ChartSpec {
        ChartSpec {
            kind,
            x: Some(0),
            y: vec![1],
            ..ChartSpec::default()
        }
    }

    fn values(series: &Series) -> Vec<f64> {
        series
            .points
            .iter()
            .map(|(_, value)| value.unwrap_or(f64::NAN))
            .collect()
    }

    #[test]
    fn groups_rows_at_one_place() {
        let data = data(vec![
            names("city", &["a", "b", "a"]),
            numbers("n", [1., 2., 5.]),
        ]);
        let chart = prepare(&data, &spec(ChartKind::Bar));
        assert_eq!(chart.axis, Axis::Names(vec!["a".into(), "b".into()]));
        assert_eq!(values(&chart.series[0]), [6., 2.]);
        assert_eq!(
            chart.notes,
            ["Where several rows meet, their sum is shown."]
        );
        let average = ChartSpec {
            aggregate: Aggregate::Average,
            ..spec(ChartKind::Bar)
        };
        assert_eq!(values(&prepare(&data, &average).series[0]), [3., 2.]);
        let counted = ChartSpec {
            y: Vec::new(),
            ..spec(ChartKind::Bar)
        };
        assert_eq!(values(&prepare(&data, &counted).series[0]), [2., 1.]);
    }

    #[test]
    fn a_series_for_each_group() {
        let data = data(vec![
            numbers("x", [2., 1., 1.]),
            numbers("n", [1., 2., 5.]),
            names("g", &["p", "q", "p"]),
        ]);
        let grouped = ChartSpec {
            group: Some(2),
            ..spec(ChartKind::Line)
        };
        let chart = prepare(&data, &grouped);
        assert_eq!(chart.series.len(), 2);
        assert_eq!(chart.series[0].name, "p");
        assert_eq!(chart.series[0].points, [(1., Some(5.)), (2., Some(1.))]);
        assert_eq!((chart.series[0].color, chart.series[1].color), (0, 1));
        assert!(chart.notes.is_empty());
    }

    #[test]
    fn too_many_names_become_other() {
        let text: Vec<String> = (0..100).map(|ix| format!("n{ix}")).collect();
        let text: Vec<&str> = text.iter().map(String::as_str).collect();
        let data = data(vec![
            names("x", &text),
            numbers("n", (0..100).map(f64::from)),
        ]);
        let chart = prepare(&data, &spec(ChartKind::Pie));
        let total: f64 = values(&chart.series[0]).iter().sum();
        assert_eq!((total, chart.series[0].points.len()), (4950., 8));
        assert!(chart.notes[0].contains("Slices need values above zero"));
        assert_eq!(
            chart.notes[1],
            "The 7 largest of 99 are shown. “Other” is the rest."
        );
        let grouped = ChartSpec {
            x: None,
            group: Some(0),
            ..spec(ChartKind::Line)
        };
        let chart = prepare(&data, &grouped);
        assert_eq!(chart.series.len(), MAX_SERIES);
        assert_eq!(chart.series[7].color, OTHER);
    }

    #[test]
    fn thins_out_without_losing_peaks() {
        let count = 100_000;
        let mut all: Vec<f64> = (0..count).map(|ix| f64::from(ix % 7)).collect();
        all[54_321] = 1e6;
        let data = data(vec![
            numbers("x", (0..count).map(f64::from)),
            numbers("n", all),
        ]);
        let chart = prepare(&data, &spec(ChartKind::Line));
        assert!(chart.series[0].points.len() <= MAX_POINTS);
        assert!(chart.series[0].points.contains(&(54_321., Some(1e6))));
        assert!(chart.notes[0].starts_with("100,000 moments or numbers"));
        let dots = prepare(&data, &spec(ChartKind::Scatter));
        assert_eq!(dots.series[0].points.len(), MAX_DOTS);
        assert_eq!(dots.notes, ["Every 20th of 100,000 rows is shown."]);
    }

    #[test]
    fn time_in_stretches() {
        let days = (0..400).map(|day| Some(f64::from(day) * 86400.));
        let at = ChartColumn {
            name: "at".into(),
            values: Values::Time(days.collect()),
        };
        let data = data(vec![at, numbers("n", (0..400).map(|_| 1.))]);
        let chart = prepare(&data, &spec(ChartKind::Bar));
        let Axis::Names(names) = &chart.axis else {
            panic!("bars have names");
        };
        assert_eq!((names.len(), names[0].as_str()), (14, "Jan 1970"));
        assert_eq!(chart.series[0].points[1], (1., Some(28.)));
        assert!(chart.notes[0].starts_with("Put together by month"));
        let line = prepare(&data, &spec(ChartKind::Line));
        assert_eq!((line.axis, line.series[0].points.len()), (Axis::Time, 400));
    }

    #[test]
    fn missing_and_strange_columns_are_no_problem() {
        let data = data(vec![names("x", &["a"]), names("y", &["b"])]);
        for kind in ChartKind::ALL {
            let odd = ChartSpec {
                x: Some(9),
                y: vec![1, 7],
                group: Some(8),
                ..spec(kind)
            };
            let chart = prepare(&data, &odd);
            assert_eq!(values(&chart.series[0]), [1.], "{kind:?}");
            prepare(&ChartData::default(), &odd);
        }
    }
}
